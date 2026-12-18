//! VST3 hosting against Steinberg's SDK example plugins.
//!
//! Needs a host built with the VST3 SDK and the examples built from it
//! (see docs/plugins.md). Point `CDAW_TEST_VST3_DIR` at the folder holding
//! `adelay.vst3` and `mda-vst3.vst3` (the SDK's `VST3/Release` build
//! folder); without it these tests pass without doing anything.

use daw_plugin_ipc::protocol::{Reply, Request};
use daw_plugin_ipc::scan::scan_file;
use daw_plugin_ipc::{HostProcess, PluginFormat, PluginInfo, RtOutcome, ShmEvent, Transport};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn host() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_collab-daw-plugin-host"))
}

fn plugin_dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("CDAW_TEST_VST3_DIR")?);
    dir.is_dir().then_some(dir)
}

fn scan(name: &str) -> Option<Vec<PluginInfo>> {
    let path = plugin_dir()?.join(name);
    Some(scan_file(&host(), PluginFormat::Vst3, &path, Duration::from_secs(20)).unwrap())
}

fn load(info: &PluginInfo) -> HostProcess {
    let h = HostProcess::spawn(&host(), |_| {}).unwrap();
    let reply = h
        .call(
            Request::Load {
                format: PluginFormat::Vst3,
                path: info.path.clone(),
                id: info.id.clone(),
                sample_rate: 48_000.0,
                max_block: 2048,
                offline: false,
            },
            Duration::from_secs(20),
        )
        .unwrap();
    assert!(matches!(reply, Reply::Loaded(_)), "{reply:?}");
    h
}

fn run(h: &HostProcess, l: &mut [f32], r: &mut [f32], events: &[ShmEvent]) {
    let rt = h.rt(true);
    let t = Transport {
        tempo: 120.0,
        time_sig: [4, 4],
        playing: true,
        ..Default::default()
    };
    assert_eq!(rt.process(l, r, events, &t), RtOutcome::Processed);
}

#[test]
fn delay_scans_loads_processes_and_keeps_state() {
    let Some(plugins) = scan("adelay.vst3") else {
        return;
    };
    assert_eq!(plugins.len(), 1, "{plugins:?}");
    let info = &plugins[0];
    assert_eq!(info.id.len(), 32);
    assert!(!info.instrument);
    let h = load(info);
    let params = match h.call(Request::Params, Duration::from_secs(5)).unwrap() {
        Reply::Params { params } => params,
        other => panic!("{other:?}"),
    };
    assert!(!params.is_empty());
    // An impulse comes out later (the default delay is up to a second).
    let mut first_echo = None;
    for block in 0..40 {
        let mut l = vec![0.0f32; 2048];
        let mut r = vec![0.0f32; 2048];
        if block == 0 {
            l[0] = 1.0;
            r[0] = 1.0;
        }
        run(&h, &mut l, &mut r, &[]);
        if let Some(i) = l.iter().position(|s| s.abs() > 0.01) {
            first_echo = Some(block * 2048 + i);
            break;
        }
    }
    assert!(first_echo.is_some_and(|f| f > 0), "{first_echo:?}");

    let file = std::env::temp_dir().join(format!("cdaw-vst3-state-{}.bin", std::process::id()));
    let id = params
        .iter()
        .find(|p| p.name == "Delay")
        .expect("Delay parameter")
        .id;
    h.send(Request::SetParams {
        values: vec![(id, 0.75)],
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut l = vec![0.0f32; 64];
        let mut r = vec![0.0f32; 64];
        run(&h, &mut l, &mut r, &[]);
        let v = match h.call(Request::Params, Duration::from_secs(5)).unwrap() {
            Reply::Params { params } => params.iter().find(|p| p.id == id).unwrap().value,
            _ => unreachable!(),
        };
        if (v - 0.75).abs() < 1e-6 {
            // One more block so the processor has it too.
            let mut l = vec![0.0f32; 64];
            let mut r = vec![0.0f32; 64];
            run(&h, &mut l, &mut r, &[]);
            break;
        }
        assert!(Instant::now() < deadline, "param never applied ({v})");
    }
    h.call(
        Request::SaveState { path: file.clone() },
        Duration::from_secs(5),
    )
    .unwrap();
    let h2 = load(info);
    h2.call(
        Request::LoadState { path: file.clone() },
        Duration::from_secs(5),
    )
    .unwrap();
    let v = match h2.call(Request::Params, Duration::from_secs(5)).unwrap() {
        Reply::Params { params } => params.iter().find(|p| p.id == id).unwrap().value,
        _ => unreachable!(),
    };
    assert!((v - 0.75).abs() < 1e-6, "state carried the parameter: {v}");
    std::fs::remove_file(file).unwrap();
}

#[test]
fn mda_synth_plays_notes() {
    let Some(plugins) = scan("mda-vst3.vst3") else {
        return;
    };
    let synth = plugins
        .iter()
        .find(|p| p.instrument && p.name.contains("JX10"))
        .unwrap_or_else(|| {
            plugins
                .iter()
                .find(|p| p.instrument)
                .expect("an instrument")
        });
    let h = load(synth);
    let mut peak = 0.0f32;
    for block in 0..20 {
        let mut l = vec![0.0f32; 1024];
        let mut r = vec![0.0f32; 1024];
        let events = if block == 0 {
            vec![ShmEvent::note_on(0, 60, 110)]
        } else {
            vec![]
        };
        run(&h, &mut l, &mut r, &events);
        peak = l.iter().fold(peak, |m, s| m.max(s.abs()));
    }
    assert!(peak > 0.01, "{} made no sound: {peak}", synth.name);
}
