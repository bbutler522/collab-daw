//! Hosted plugins in the engine: inserts, instruments, parameters coming
//! back from the plugin, crashes, frozen renders. Uses the real host binary
//! and the test CLAP plugin (`crates/daw-test-plugin`).

use daw_engine::freeze::render_track;
use daw_engine::plugins::{PluginEvent, SlotStatus};
use daw_engine::{AudioData, Engine, Renderer};
use daw_model::{
    instrument_slot, Asset, Clip, ClipSource, Freeze, Insert, Instrument, Note, PluginRef, Project,
    Track, TrackKind, PLUGIN_KIND,
};
use daw_plugin_ipc::scan::scan_file;
use daw_plugin_ipc::testing::{host_binary, test_plugin, TEST_GAIN, TEST_SYNTH};
use daw_plugin_ipc::PluginFormat;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const RATE: u32 = 48_000;

fn registry() -> Vec<daw_plugin_ipc::PluginInfo> {
    scan_file(
        &host_binary(),
        PluginFormat::Clap,
        &test_plugin(),
        Duration::from_secs(10),
    )
    .unwrap()
}

fn plugin_ref(id: &str) -> PluginRef {
    PluginRef {
        format: "clap".into(),
        id: id.into(),
        name: id.into(),
        vendor: "Collab DAW".into(),
    }
}

fn track(kind: TrackKind) -> Track {
    Track {
        name: "T".into(),
        kind,
        color: "#fff".into(),
        order: 1.0,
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
    }
}

fn plugin_insert(id: &str, params: &[(&str, f64)]) -> Insert {
    Insert {
        order: 1.0,
        kind: PLUGIN_KIND.into(),
        bypass: false,
        params: params.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        plugin: Some(plugin_ref(id)),
        state_key: None,
    }
}

/// An audio track playing a steady 0.5 for 4 s, through `inserts`.
fn dc_project(inserts: Vec<(&str, Insert)>) -> Project {
    let mut p = Project::new("p");
    p.assets.insert(
        "dc".into(),
        Asset {
            name: "dc".into(),
            sha256: "dc".into(),
            duration_samples: u64::from(RATE) * 4,
            sample_rate: RATE,
            channels: 1,
            storage_key: "assets/dc".into(),
            peaks_key: None,
        },
    );
    let mut t = track(TrackKind::Audio);
    t.clips.insert(
        "c".into(),
        Clip {
            start_tick: 0,
            length_ticks: 960 * 8,
            offset_ticks: 0,
            gain_db: 0.0,
            source: ClipSource::Audio {
                asset_id: "dc".into(),
            },
            stretch: None,
        },
    );
    for (id, ins) in inserts {
        t.inserts.insert(id.into(), ins);
    }
    p.tracks.insert("t".into(), t);
    p
}

/// An instrument track holding A4 from beat 1 to beat 3.
fn synth_project(params: &[(&str, f64)]) -> Project {
    let mut p = Project::new("p");
    let mut t = track(TrackKind::Instrument);
    t.instrument = Some(Instrument {
        kind: PLUGIN_KIND.into(),
        params: params.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        plugin: Some(plugin_ref(TEST_SYNTH)),
        state_key: None,
    });
    let notes = BTreeMap::from([(
        "n".to_string(),
        Note {
            pitch: 69.0,
            start_tick: 960,
            length_ticks: 1920,
            velocity: 127.0,
        },
    )]);
    t.clips.insert(
        "m".into(),
        Clip {
            start_tick: 0,
            length_ticks: 960 * 4,
            offset_ticks: 0,
            gain_db: 0.0,
            source: ClipSource::Midi { notes },
            stretch: None,
        },
    );
    p.tracks.insert("k".into(), t);
    p
}

fn engine() -> (Engine, Renderer) {
    let (mut engine, r) = Engine::new(RATE);
    engine.plugins_mut().set_host(Some(host_binary()));
    engine.plugins_mut().set_registry(registry());
    engine.insert_asset(
        "dc".into(),
        Arc::new(AudioData::new(RATE, vec![vec![0.5; RATE as usize * 4]])),
    );
    (engine, r)
}

/// Renders `frames` (stereo, interleaved) and returns the left channel.
fn render(r: &mut Renderer, frames: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; frames * 2];
    for chunk in out.chunks_mut(1024 * 2) {
        r.process(chunk, 2);
    }
    out.as_chunks::<2>().0.iter().map(|f| f[0]).collect()
}

fn wait_ready(engine: &mut Engine, r: &mut Renderer, slot: &str) -> Vec<PluginEvent> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    loop {
        render(r, 256);
        events.extend(engine.poll_plugins());
        match engine.plugins().status(slot) {
            Some(SlotStatus::Ready { .. }) => break,
            Some(SlotStatus::Failed { error }) => panic!("{slot} failed: {error}"),
            _ => assert!(Instant::now() < deadline, "{slot} never loaded"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // One more poll applies the document's parameters.
    events.extend(engine.poll_plugins());
    render(r, 256);
    events
}

/// Renders until `check` passes on a block, or panics after a while.
fn render_until(
    engine: &mut Engine,
    r: &mut Renderer,
    what: &str,
    check: impl Fn(&[f32]) -> bool,
) -> Vec<PluginEvent> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut events = Vec::new();
    loop {
        let block = render(r, 1024);
        events.extend(engine.poll_plugins());
        if check(&block) {
            return events;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: last block {:?}",
            &block[..4]
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn plugin_insert_processes_track_audio_with_document_params() {
    let (mut engine, mut r) = engine();
    let p = dc_project(vec![("g", plugin_insert(TEST_GAIN, &[("0", -6.0206)]))]);
    engine.set_project(&p).unwrap();
    // Loading: audio passes through meanwhile.
    engine.play().unwrap();
    let block = render(&mut r, 512);
    assert!((block[100] - 0.5).abs() < 1e-6);
    wait_ready(&mut engine, &mut r, "g");
    render_until(&mut engine, &mut r, "-6 dB applied", |b| {
        (b[500] - 0.25).abs() < 1e-3
    });

    // A collaborator turns it down further: the document drives the plugin.
    let p2 = dc_project(vec![("g", plugin_insert(TEST_GAIN, &[("0", -12.0412)]))]);
    engine.set_project(&p2).unwrap();
    render_until(&mut engine, &mut r, "-12 dB applied", |b| {
        (b[500] - 0.125).abs() < 1e-3
    });

    // Bypass skips it.
    let mut p3 = p2.clone();
    p3.tracks
        .get_mut("t")
        .unwrap()
        .inserts
        .get_mut("g")
        .unwrap()
        .bypass = true;
    engine.set_project(&p3).unwrap();
    render_until(&mut engine, &mut r, "bypassed", |b| {
        (b[500] - 0.5).abs() < 1e-6
    });

    // Removing the insert stops its process.
    engine.set_project(&dc_project(vec![])).unwrap();
    assert!(engine.plugins().status("g").is_none());
}

#[test]
fn plugin_instrument_plays_midi_clips_and_reports_its_own_changes() {
    let (mut engine, mut r) = engine();
    let p = synth_project(&[("0", 0.5)]);
    let slot = instrument_slot("k");
    engine.set_project(&p).unwrap();
    wait_ready(&mut engine, &mut r, &slot);
    engine.seek_frames(0).unwrap();
    engine.play().unwrap();
    // Beat 1 at 120 BPM is 0.5 s: silence before it, A4 after.
    let before = render(&mut r, 20_000);
    assert!(
        before.iter().all(|s| s.abs() < 1e-6),
        "silent before the note"
    );
    let during = render(&mut r, 20_000);
    let peak = during.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.4, "A4 sounds: {peak}");
    // The note ends at beat 3 (1.5 s): silent after.
    render(&mut r, 34_000);
    let after = render(&mut r, 4_000);
    assert!(
        after.iter().all(|s| s.abs() < 1e-6),
        "note-off reached the plugin"
    );

    // Stopping releases held notes; live MIDI plays the target track.
    engine.pause().unwrap();
    engine.set_midi_target(Some("k".into())).unwrap();
    engine
        .midi(daw_engine::MidiEvent {
            pitch: 60,
            velocity: 100,
        })
        .unwrap();
    let live = render(&mut r, 2048);
    assert!(
        live.iter().any(|s| s.abs() > 0.1),
        "live note plays while stopped"
    );
}

#[test]
fn parameter_changes_from_the_plugin_come_back_as_events() {
    let (mut engine, mut r) = engine();
    let slot = instrument_slot("k");
    engine.set_project(&synth_project(&[("0", 0.5)])).unwrap();
    wait_ready(&mut engine, &mut r, &slot);
    // Let the document's values reach the plugin first, so they can't land
    // after its own change below.
    for _ in 0..10 {
        render(&mut r, 1024);
        engine.poll_plugins();
        std::thread::sleep(Duration::from_millis(10));
    }
    engine.set_midi_target(Some("k".into())).unwrap();
    engine
        .midi(daw_engine::MidiEvent {
            pitch: 127,
            velocity: 100,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        render(&mut r, 1024);
        let events = engine.poll_plugins();
        if events.iter().any(|e| {
            matches!(e, PluginEvent::Param { slot: s, id: 0, value } if *s == slot && *value == 0.25)
        }) {
            break;
        }
        assert!(Instant::now() < deadline, "no Param event");
        std::thread::sleep(Duration::from_millis(5));
    }
    // The document still says 0.5 (the UI hasn't written 0.25 yet): a
    // re-sync must not drag the knob back while the plugin owns it.
    engine.set_project(&synth_project(&[("0", 0.5)])).unwrap();
    let params = engine.plugins_mut().params(&slot).unwrap();
    assert_eq!(params[0].value, 0.25);
}

#[test]
fn a_crashed_plugin_passes_audio_and_can_be_reloaded() {
    let (mut engine, mut r) = engine();
    let p = dc_project(vec![("g", plugin_insert(TEST_GAIN, &[("0", -6.0206)]))]);
    engine.set_project(&p).unwrap();
    engine.play().unwrap();
    wait_ready(&mut engine, &mut r, "g");
    render_until(&mut engine, &mut r, "-6 dB", |b| {
        (b[500] - 0.25).abs() < 1e-3
    });

    let crash = dc_project(vec![(
        "g",
        plugin_insert(TEST_GAIN, &[("0", -6.0206), ("1", 1.0)]),
    )]);
    engine.set_project(&crash).unwrap();
    engine.seek_frames(0).unwrap();
    let events = render_until(&mut engine, &mut r, "dry after the crash", |b| {
        (b[500] - 0.5).abs() < 1e-6
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut crashed = events.iter().any(|e| {
        matches!(
            e,
            PluginEvent::Status {
                status: SlotStatus::Crashed,
                ..
            }
        )
    });
    while !crashed {
        render(&mut r, 256);
        crashed = engine.poll_plugins().iter().any(|e| {
            matches!(
                e,
                PluginEvent::Status {
                    status: SlotStatus::Crashed,
                    ..
                }
            )
        });
        assert!(Instant::now() < deadline, "no Crashed status");
    }
    // Fix the document, reload: back to -6 dB.
    engine.set_project(&p).unwrap();
    engine.reload_plugin("g");
    wait_ready(&mut engine, &mut r, "g");
    // Waiting rendered audio; on a slow machine the playhead can be past
    // the 4 s clip by now.
    engine.seek_frames(0).unwrap();
    render_until(&mut engine, &mut r, "-6 dB after reload", |b| {
        (b[500] - 0.25).abs() < 1e-3
    });
}

#[test]
fn frozen_render_stands_in_for_a_missing_plugin() {
    // Render the synth track on a machine that has the plugin...
    let p = synth_project(&[("0", 0.5)]);
    let frozen = render_track(
        &p,
        "k",
        &Default::default(),
        RATE,
        &host_binary(),
        registry(),
        Box::new(|_| None),
    )
    .unwrap();
    assert_eq!(frozen.through_insert, None, "instrument only");
    let [l, _] = &frozen.channels;
    assert!(
        l[..23_000].iter().all(|s| s.abs() < 1e-6),
        "silent before beat 1"
    );
    let peak = l[25_000..70_000].iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.4, "the note is in the render: {peak}");
    assert!(
        l.len() >= 72_000 + 3 * RATE as usize,
        "covers the last note plus a tail"
    );

    // ...then play the project where the synth isn't installed.
    let (mut engine, mut r) = Engine::new(RATE);
    engine.plugins_mut().set_host(Some(host_binary()));
    engine.plugins_mut().set_registry(Vec::new());
    engine.insert_asset(
        "frz".into(),
        Arc::new(AudioData::new(RATE, frozen.channels.to_vec())),
    );
    let mut with_freeze = p.clone();
    with_freeze.tracks.get_mut("k").unwrap().freeze = Some(Freeze {
        asset_id: "frz".into(),
        through_insert: None,
        hash: "h".into(),
    });
    engine.set_project(&with_freeze).unwrap();
    render(&mut r, 256);
    assert_eq!(
        engine.plugins().status(&instrument_slot("k")),
        Some(&SlotStatus::Missing)
    );
    assert_eq!(engine.frozen_tracks(), ["k"]);
    engine.seek_frames(0).unwrap();
    engine.play().unwrap();
    let out = render(&mut r, 48_000);
    assert!(out[..23_000].iter().all(|s| s.abs() < 1e-6));
    let peak = out[25_000..].iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.4, "the frozen render plays: {peak}");
    // Same samples as the render.
    assert!((out[30_000] - l[30_000]).abs() < 1e-5);

    // Without a freeze, a missing instrument is just silent.
    engine.set_project(&p).unwrap();
    engine.seek_frames(0).unwrap();
    let out = render(&mut r, 48_000);
    assert!(out.iter().all(|s| s.abs() < 1e-6));
    assert!(engine.frozen_tracks().is_empty());
}

#[test]
fn freezing_an_effect_chain_covers_inserts_up_to_the_last_plugin() {
    let mut p = dc_project(vec![("g", plugin_insert(TEST_GAIN, &[("0", -6.0206)]))]);
    let mut eq = plugin_insert("unused", &[]);
    eq.kind = "eq".into();
    eq.plugin = None;
    eq.order = 2.0;
    p.tracks
        .get_mut("t")
        .unwrap()
        .inserts
        .insert("eq".into(), eq);
    let assets = [(
        "dc".to_string(),
        Arc::new(AudioData::new(RATE, vec![vec![0.5; RATE as usize * 4]])),
    )]
    .into_iter()
    .collect();
    let frozen = render_track(
        &p,
        "t",
        &assets,
        RATE,
        &host_binary(),
        registry(),
        Box::new(|_| None),
    )
    .unwrap();
    assert_eq!(frozen.through_insert.as_deref(), Some("g"));
    // The gain is in the render (the first block may beat the parameter).
    assert!(
        (frozen.channels[0][10_000] - 0.25).abs() < 1e-3,
        "{}",
        frozen.channels[0][10_000]
    );
    // The built-in EQ after it isn't: it stays live.
    let sub = daw_engine::freeze::freeze_project(&p, "t", Some("g")).unwrap();
    assert_eq!(sub.tracks["t"].inserts.len(), 1);
}

#[test]
fn export_renders_through_plugins_and_reports_missing_ones() {
    use daw_engine::export::{self, OfflinePlugins, RenderRange};
    use std::sync::atomic::AtomicBool;
    // A gain plugin at -6 dB on the track, and one on the master that
    // isn't installed.
    let mut p = dc_project(vec![("g", plugin_insert(TEST_GAIN, &[("0", -6.0206)]))]);
    p.master
        .inserts
        .insert("gone".into(), plugin_insert("not.installed", &[]));
    let assets = [(
        "dc".to_string(),
        Arc::new(AudioData::new(RATE, vec![vec![0.5; RATE as usize * 4]])),
    )]
    .into_iter()
    .collect();
    let offline = OfflinePlugins {
        host: Some(host_binary()),
        registry: registry(),
        resolve_state: Arc::new(|_| None),
    };
    let cancel = AtomicBool::new(false);
    let manager = offline.load(&p, RATE, &cancel).unwrap();
    let warnings = export::warnings(&p, &assets, &manager);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("not.installed on the master"),
        "{warnings:?}"
    );
    let range = RenderRange {
        start_tick: 0,
        end_tick: Some(960 * 2),
        tail: false,
    };
    let [l, r] = export::render(&p, &assets, RATE, &manager, range, &cancel, &mut |_| {}).unwrap();
    assert_eq!(l.len(), RATE as usize);
    // The plugin halves it (balance pan leaves the centre at unity).
    let expect = 0.25 * daw_engine::arrangement::pan_gains(0.0).0;
    assert!(
        (l[20_000] - expect).abs() < 1e-3,
        "{} vs {expect}",
        l[20_000]
    );
    assert!((r[20_000] - expect).abs() < 1e-3);
    let mut manager = manager;
    manager.shutdown();
}

#[test]
fn plugin_parameters_follow_automation() {
    let (mut engine, mut r) = engine();
    // The document says 0 dB; the lane holds it at -6 dB from the start.
    let mut p = dc_project(vec![("g", plugin_insert(TEST_GAIN, &[("0", 0.0)]))]);
    p.tracks.get_mut("t").unwrap().automation.insert(
        "a".into(),
        daw_model::AutomationPoint {
            lane: "insert/g/0".into(),
            tick: 0,
            value: -6.0206,
        },
    );
    engine.set_project(&p).unwrap();
    engine.play().unwrap();
    wait_ready(&mut engine, &mut r, "g");
    render_until(&mut engine, &mut r, "automated to -6 dB", |b| {
        (b[500] - 0.25).abs() < 1e-3
    });

    // Moving the lane moves the plugin, block by block.
    p.tracks.get_mut("t").unwrap().automation.insert(
        "a".into(),
        daw_model::AutomationPoint {
            lane: "insert/g/0".into(),
            tick: 0,
            value: -12.0412,
        },
    );
    engine.set_project(&p).unwrap();
    render_until(&mut engine, &mut r, "automated to -12 dB", |b| {
        (b[500] - 0.125).abs() < 1e-3
    });
}
