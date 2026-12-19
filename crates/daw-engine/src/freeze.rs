//! Frozen renders: a track bounced through its plugins, so collaborators
//! who lack one of them still hear it.
//!
//! [`render_track`] runs the track on its own (no fader, pan, sends or
//! master) through fresh offline instances of its plugins, loaded with the
//! document's state and parameters, faster than real time and without
//! disturbing what's playing. The result covers the track's source and its
//! inserts up to the last plugin; inserts after that, the fader and sends
//! stay live on every machine (see `daw_model::Freeze`).

use crate::arrangement::Arrangement;
use crate::engine::Engine;
use crate::plugins::{PluginManager, StateResolver};
use crate::AudioData;
use daw_model::automation::LaneTarget;
use daw_model::{instrument_slot, Id, Project, PLUGIN_KIND};
use daw_plugin_ipc::PluginInfo;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Extra time rendered after the last note or clip, for tails.
pub const TAIL_SECONDS: f64 = 3.0;
const LOAD_WAIT: Duration = Duration::from_secs(90);

#[derive(Debug)]
pub struct FrozenAudio {
    /// Left and right, from the song's start.
    pub channels: [Vec<f32>; 2],
    pub sample_rate: u32,
    /// The last insert the render includes (`None`: instrument only).
    pub through_insert: Option<Id>,
}

/// The last plugin insert on a track, in processing order.
pub fn last_plugin_insert(project: &Project, track_id: &str) -> Option<Id> {
    let track = project.tracks.get(track_id)?;
    track
        .ordered_inserts()
        .into_iter()
        .rev()
        .find(|(_, i)| i.kind == PLUGIN_KIND && i.plugin.is_some())
        .map(|(id, _)| id.clone())
}

/// The project reduced to what a freeze of `track_id` hears: that track
/// alone at unity gain, centred, into a bare master, with inserts only up
/// to `through`.
pub fn freeze_project(project: &Project, track_id: &str, through: Option<&str>) -> Option<Project> {
    let mut track = project.tracks.get(track_id)?.clone();
    track.mute = false;
    track.solo = false;
    track.volume_db = 0.0;
    track.pan = 0.0;
    track.output = None;
    track.sends.clear();
    track.freeze = None;
    // The fader, pan and sends stay live, and so does their automation.
    track.automation.retain(|_, p| {
        matches!(
            LaneTarget::parse(&p.lane),
            Some(LaneTarget::Insert { .. } | LaneTarget::Instrument(_))
        )
    });
    let order: Vec<Id> = track
        .ordered_inserts()
        .into_iter()
        .map(|(id, _)| id.clone())
        .collect();
    let keep: Vec<Id> = match through {
        Some(t) => order
            .iter()
            .take_while(|id| id.as_str() != t)
            .cloned()
            .chain([t.to_string()])
            .collect(),
        None => Vec::new(),
    };
    track.inserts.retain(|id, _| keep.contains(id));
    let mut p = project.clone();
    p.tracks = [(track_id.to_string(), track)].into_iter().collect();
    p.master.volume_db = 0.0;
    p.master.inserts.clear();
    p.master.automation.clear();
    Some(p)
}

/// Renders a track through its plugins. `host` is the plugin host binary;
/// `registry` the plugins on this machine; `resolve_state` finds state
/// files. Blocks until done (run it off the UI thread).
pub fn render_track(
    project: &Project,
    track_id: &str,
    assets: &HashMap<String, Arc<AudioData>>,
    sample_rate: u32,
    host: &Path,
    registry: impl IntoIterator<Item = PluginInfo>,
    resolve_state: StateResolver,
) -> Result<FrozenAudio, String> {
    let track = project
        .tracks
        .get(track_id)
        .ok_or_else(|| "that track is gone".to_string())?;
    let through = last_plugin_insert(project, track_id);
    let has_instrument = track
        .instrument
        .as_ref()
        .is_some_and(|i| i.kind == PLUGIN_KIND && i.plugin.is_some());
    if through.is_none() && !has_instrument {
        return Err("this track has no plugins to freeze".into());
    }
    let sub = freeze_project(project, track_id, through.as_deref()).expect("track exists");

    let mut plugins = PluginManager::new(sample_rate);
    plugins.set_host(Some(host.to_path_buf()));
    plugins.set_offline(true);
    plugins.set_state_resolver(resolve_state);
    plugins.set_registry(registry);
    plugins.sync(&sub);
    let start = Instant::now();
    while !plugins.settled() {
        if start.elapsed() > LOAD_WAIT {
            return Err("plugins took too long to load".into());
        }
        let _ = plugins.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    // Applies state and parameters to the freshly loaded plugins.
    let _ = plugins.poll();
    let mut slots = Vec::new();
    if has_instrument {
        slots.push(instrument_slot(track_id));
    }
    slots.extend(
        sub.tracks[track_id]
            .inserts
            .iter()
            .filter(|(_, i)| i.kind == PLUGIN_KIND)
            .map(|(id, _)| id.clone()),
    );
    for slot in &slots {
        match plugins.status(slot) {
            Some(s) if s.is_ready() => {}
            other => {
                let name = sub
                    .plugin_slots()
                    .into_iter()
                    .find(|s| &s.slot == slot)
                    .map(|s| s.plugin.name.clone())
                    .unwrap_or_default();
                return Err(format!("{name} isn't available here ({other:?})"));
            }
        }
    }

    let arrangement = Arrangement::compile(&sub, assets, sample_rate, None, &plugins);
    let total = arrangement.end_frame + (TAIL_SECONDS * f64::from(sample_rate)) as u64;
    let (mut engine, mut renderer) = Engine::new(sample_rate);
    engine.install(arrangement).map_err(|e| e.to_string())?;
    engine.play().map_err(|e| e.to_string())?;

    let mut left = Vec::with_capacity(total as usize);
    let mut right = Vec::with_capacity(total as usize);
    let block = crate::renderer::MAX_BLOCK;
    let mut buf = vec![0.0f32; block * 2];
    while (left.len() as u64) < total {
        let n = ((total - left.len() as u64) as usize).min(block);
        renderer.process(&mut buf[..n * 2], 2);
        for f in buf[..n * 2].as_chunks::<2>().0 {
            left.push(f[0]);
            right.push(f[1]);
        }
        engine.collect_garbage();
    }
    drop(renderer);
    plugins.shutdown();
    Ok(FrozenAudio {
        channels: [left, right],
        sample_rate,
        through_insert: through,
    })
}
