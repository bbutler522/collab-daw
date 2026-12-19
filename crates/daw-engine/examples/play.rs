//! Plays an audio file through the default output device.
//!
//!     cargo run -p daw-engine --example play -- path/to/file.wav

use daw_engine::{output, Engine};
use daw_model::{Clip, ClipSource, Project, Track, TrackKind};
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: play <audio file>")?;
    let (mut engine, out) = output::start_default_output()?;
    println!("Output: {} at {} Hz", out.device_name, out.sample_rate);

    let prepared = Engine::prepare_asset(path.as_ref(), engine.sample_rate())?;
    let id = prepared.asset.sha256.clone();
    let secs = prepared.asset.duration_secs();

    let mut project = Project::new("play");
    let ticks = project.tempo().seconds_to_tick(secs).ceil() as i64;
    project.assets.insert(id.clone(), prepared.asset);
    let mut track = Track {
        name: "Audio".into(),
        kind: TrackKind::Audio,
        color: "#38bdf8".into(),
        order: 0.0,
        volume_db: 0.0,
        pan: 0.0,
        mute: false,
        solo: false,
        clips: Default::default(),
        output: None,
        sends: Default::default(),
        inserts: Default::default(),
        instrument: None,
        freeze: None,
        automation: Default::default(),
    };
    track.clips.insert(
        "clip".into(),
        Clip {
            start_tick: 0,
            length_ticks: ticks,
            offset_ticks: 0,
            gain_db: 0.0,
            source: ClipSource::Audio {
                asset_id: id.clone(),
            },
            stretch: None,
        },
    );
    project.tracks.insert("track".into(), track);

    engine.insert_asset(id, prepared.audio);
    engine.set_project(&project)?;
    engine.play()?;
    println!("Playing {secs:.1} s...");
    std::thread::sleep(Duration::from_secs_f64(secs + 0.2));
    Ok(())
}
