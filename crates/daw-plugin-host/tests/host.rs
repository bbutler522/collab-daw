//! Runs the real host binary against the test CLAP plugin.

use daw_plugin_ipc::protocol::{Event, Reply, Request};
use daw_plugin_ipc::scan::scan_file;
use daw_plugin_ipc::testing::{test_plugin, TEST_GAIN, TEST_SYNTH};
use daw_plugin_ipc::{HostEvent, HostProcess, PluginFormat, RtOutcome, ShmEvent, Transport};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const RATE: f64 = 48_000.0;

fn host() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_collab-daw-plugin-host"))
}

fn start(id: &str) -> (HostProcess, mpsc::Receiver<HostEvent>) {
    let (tx, rx) = mpsc::channel();
    let h = HostProcess::spawn(&host(), move |e| {
        let _ = tx.send(e);
    })
    .unwrap();
    let reply = h
        .call(
            Request::Load {
                format: PluginFormat::Clap,
                path: test_plugin(),
                id: id.into(),
                sample_rate: RATE,
                max_block: 2048,
                offline: false,
            },
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(matches!(reply, Reply::Loaded(_)), "{reply:?}");
    (h, rx)
}

fn params(h: &HostProcess) -> Vec<daw_plugin_ipc::ParamInfo> {
    match h.call(Request::Params, Duration::from_secs(5)).unwrap() {
        Reply::Params { params } => params,
        other => panic!("{other:?}"),
    }
}

/// Processes blocks until one comes back (the first may be late while the
/// host process warms up).
fn process(h: &HostProcess, l: &mut [f32], r: &mut [f32], events: &[ShmEvent]) {
    let rt = h.rt(false);
    let t = Transport {
        tempo: 120.0,
        time_sig: [4, 4],
        ..Default::default()
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let (l0, r0) = (l.to_vec(), r.to_vec());
    loop {
        l.copy_from_slice(&l0);
        r.copy_from_slice(&r0);
        match rt.process(l, r, events, &t) {
            RtOutcome::Processed => return,
            RtOutcome::Late if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5))
            }
            other => panic!("{other:?} with counters {:?}", rt.counters()),
        }
    }
}

#[test]
fn scans_both_plugins_in_the_file() {
    let plugins = scan_file(
        &host(),
        PluginFormat::Clap,
        &test_plugin(),
        Duration::from_secs(10),
    )
    .unwrap();
    let ids: Vec<_> = plugins
        .iter()
        .map(|p| (p.id.as_str(), p.instrument))
        .collect();
    assert_eq!(ids, [(TEST_GAIN, false), (TEST_SYNTH, true)]);
    assert_eq!(plugins[0].name, "Test Gain");
    assert_eq!(plugins[0].vendor, "Collab DAW");
}

#[test]
fn scanning_a_bad_file_fails_cleanly() {
    let bad = std::env::temp_dir().join(format!("cdaw-bad-{}.clap", std::process::id()));
    std::fs::write(&bad, b"not a plugin").unwrap();
    let err = scan_file(&host(), PluginFormat::Clap, &bad, Duration::from_secs(10)).unwrap_err();
    assert!(err.contains("load"), "{err}");
    std::fs::remove_file(bad).unwrap();
}

#[test]
fn processes_audio_and_applies_parameters() {
    let (h, _events) = start(TEST_GAIN);
    let p = params(&h);
    assert_eq!(p.len(), 3);
    assert_eq!(
        (p[0].name.as_str(), p[0].min, p[0].max, p[0].value),
        ("Gain", -60.0, 12.0, 0.0)
    );
    assert!(p[1].stepped);

    let mut l = vec![0.5f32; 256];
    let mut r = vec![-0.5f32; 256];
    process(&h, &mut l, &mut r, &[]);
    assert_eq!((l[100], r[100]), (0.5, -0.5), "0 dB passes audio unchanged");

    h.send(Request::SetParams {
        values: vec![(0, -6.0206)],
    })
    .unwrap();
    // Applied at the next block (or flush).
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut l = vec![0.5f32; 256];
        let mut r = vec![0.5f32; 256];
        process(&h, &mut l, &mut r, &[]);
        if (l[0] - 0.25).abs() < 1e-3 {
            break;
        }
        assert!(Instant::now() < deadline, "gain never applied: {}", l[0]);
    }
    assert!((params(&h)[0].value + 6.0206).abs() < 1e-6);
}

#[test]
fn state_round_trips_between_instances() {
    let dir = std::env::temp_dir();
    let file = dir.join(format!("cdaw-state-{}.bin", std::process::id()));
    {
        let (h, _e) = start(TEST_GAIN);
        h.send(Request::SetParams {
            values: vec![(0, -12.0)],
        })
        .unwrap();
        // A flush (no audio running) applies it; wait until it shows.
        let deadline = Instant::now() + Duration::from_secs(5);
        while params(&h)[0].value != -12.0 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        h.call(
            Request::SaveState { path: file.clone() },
            Duration::from_secs(5),
        )
        .unwrap();
    }
    let (h, _e) = start(TEST_GAIN);
    assert_eq!(params(&h)[0].value, 0.0);
    h.call(
        Request::LoadState { path: file.clone() },
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(params(&h)[0].value, -12.0);
    std::fs::remove_file(file).unwrap();
}

#[test]
fn instrument_plays_notes_and_reports_editor_changes() {
    let (h, events) = start(TEST_SYNTH);
    let mut l = vec![0.0f32; 512];
    let mut r = vec![0.0f32; 512];
    process(&h, &mut l, &mut r, &[ShmEvent::note_on(0, 69, 127)]);
    let peak = l.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.4, "a held A4 at level 0.5 should sound: {peak}");

    let mut l = vec![0.0f32; 512];
    let mut r = vec![0.0f32; 512];
    process(&h, &mut l, &mut r, &[ShmEvent::all_notes_off(0)]);
    assert!(l.iter().all(|s| *s == 0.0), "all notes off silences it");

    // Note 127 makes the synth move its own Level knob to 0.25.
    process(&h, &mut l, &mut r, &[ShmEvent::note_on(0, 127, 100)]);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match events.recv_timeout(Duration::from_millis(100)) {
            Ok(HostEvent::Plugin(Event::ParamChanged { id: 0, value })) => {
                assert_eq!(value, 0.25);
                break;
            }
            _ => assert!(Instant::now() < deadline, "no ParamChanged from the plugin"),
        }
    }
}

#[test]
fn a_crashing_plugin_only_takes_its_own_process() {
    let (h, events) = start(TEST_GAIN);
    h.send(Request::SetParams {
        values: vec![(1, 1.0)],
    })
    .unwrap();
    let rt = h.rt(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut l = vec![0.25f32; 128];
        let mut r = vec![0.25f32; 128];
        let outcome = rt.process(&mut l, &mut r, &[], &Transport::default());
        if outcome == RtOutcome::Dead {
            assert_eq!(l[0], 0.25, "a dead plugin leaves the buffers alone");
            break;
        }
        assert!(Instant::now() < deadline, "the host should have died");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!h.is_alive());
    let got_exit = events.iter().any(|e| e == HostEvent::Exited);
    assert!(got_exit);
    assert!(matches!(
        h.call(Request::Params, Duration::from_secs(1)),
        Err(daw_plugin_ipc::HostError::Exited)
    ));
}

#[test]
fn a_slow_plugin_misses_its_deadline_without_blocking() {
    let (h, _e) = start(TEST_GAIN);
    let mut l = vec![0.5f32; 128];
    let mut r = vec![0.5f32; 128];
    process(&h, &mut l, &mut r, &[]);
    h.send(Request::SetParams {
        values: vec![(2, 50.0)],
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let rt = h.rt(false);
    let mut late = 0;
    for _ in 0..5 {
        let mut l = vec![0.5f32; 128];
        let mut r = vec![0.5f32; 128];
        let t = Instant::now();
        let outcome = rt.process(&mut l, &mut r, &[], &Transport::default());
        // 128 frames at 48 kHz is 2.7 ms; we give up at 75% of that.
        assert!(t.elapsed() < Duration::from_millis(20), "{:?}", t.elapsed());
        if outcome == RtOutcome::Late {
            late += 1;
            assert_eq!(l[0], 0.5, "late blocks leave the input in place");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(late >= 4, "{late}");
    assert!(h.take_late_blocks() >= 4);
    // Offline rendering waits for it instead.
    let off = h.rt(true);
    h.send(Request::SetParams {
        values: vec![(2, 0.0)],
    })
    .unwrap();
    let mut l = vec![0.5f32; 128];
    let mut r = vec![0.5f32; 128];
    assert_eq!(
        off.process(&mut l, &mut r, &[], &Transport::default()),
        RtOutcome::Processed
    );
}

/// Needs a window system: runs where `DISPLAY` (or Wayland) is set, e.g.
/// under `xvfb-run`, and on Mac and Windows desktops.
fn has_display() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
        || std::env::var_os("DISPLAY").is_some()
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[test]
fn editor_opens_in_a_window_and_reports_edits() {
    if !has_display() {
        eprintln!("skipped: no display");
        return;
    }
    let (h, rx) = start(TEST_GAIN);
    let reply = h
        .call(
            Request::OpenEditor {
                title: "Test Gain".into(),
            },
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(matches!(reply, Reply::Editor { opened: true }), "{reply:?}");
    // The fixture "uses" its editor when attached: a gesture moving Gain to
    // -6 dB, and a state change.
    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut gain, mut dirty, mut gestures) = (None, false, 0);
    while (gain.is_none() || !dirty || gestures < 2) && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(HostEvent::Plugin(Event::ParamChanged { id: 0, value })) => gain = Some(value),
            Ok(HostEvent::Plugin(Event::StateDirty)) => dirty = true,
            Ok(HostEvent::Plugin(Event::ParamGesture { id: 0, .. })) => gestures += 1,
            _ => {}
        }
    }
    assert_eq!(gain, Some(-6.0));
    assert!(dirty, "state marked dirty");
    assert_eq!(gestures, 2, "begin and end");
    h.call(Request::CloseEditor, Duration::from_secs(5))
        .unwrap();
    // Opens again after closing.
    let reply = h
        .call(
            Request::OpenEditor {
                title: "Test Gain".into(),
            },
            Duration::from_secs(10),
        )
        .unwrap();
    assert!(matches!(reply, Reply::Editor { opened: true }), "{reply:?}");
    h.shutdown(Duration::from_secs(5));
}

/// Measures the app-to-host round trip at real-time block sizes. Run it on
/// the machines you care about:
/// `cargo test --release -p daw-plugin-host --test host round_trip -- --ignored --nocapture`
#[test]
#[ignore]
fn round_trip_latency() {
    let (h, _rx) = start(TEST_GAIN);
    let rt = h.rt(false);
    let t = Transport::default();
    for frames in [64usize, 128, 256, 512] {
        let (mut l, mut r) = (vec![0.1f32; frames], vec![0.1f32; frames]);
        let block = Duration::from_secs_f64(frames as f64 / RATE);
        let mut times = Vec::new();
        let mut late = 0;
        for _ in 0..2000 {
            let start = Instant::now();
            if rt.process(&mut l, &mut r, &[], &t) != RtOutcome::Processed {
                late += 1;
            }
            let took = start.elapsed();
            times.push(took);
            // Pace like an audio callback.
            if let Some(rest) = block.checked_sub(took) {
                std::thread::sleep(rest);
            }
        }
        times.sort();
        let pct = |p: f64| times[((times.len() - 1) as f64 * p) as usize];
        println!(
            "{frames:>4} frames ({:.2} ms): median {:?}, p99 {:?}, max {:?}, late {late}/2000",
            block.as_secs_f64() * 1000.0,
            pct(0.5),
            pct(0.99),
            times[times.len() - 1],
        );
    }
}
