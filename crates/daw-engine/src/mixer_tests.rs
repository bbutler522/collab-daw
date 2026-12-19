//! End-to-end tests of the mix graph: buses, sends, inserts, the master,
//! MIDI clips and live MIDI, run through the real renderer.

use crate::arrangement::tests::{project_with_clip, ramp_assets};
use crate::arrangement::{Arrangement, RtKind};
use crate::{Engine, MidiEvent, Renderer};
use daw_model::{Clip, ClipSource, Insert, Instrument, Note, Project, Track, TrackKind, TrackSend};
use std::collections::{BTreeMap, HashMap};

fn bus(name: &str, order: f64) -> Track {
    Track {
        name: name.into(),
        kind: TrackKind::Bus,
        color: "#fff".into(),
        order,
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

fn instrument_track(notes: &[(f32, i64, i64)]) -> Track {
    let notes = notes
        .iter()
        .enumerate()
        .map(|(i, &(pitch, start_tick, length_ticks))| {
            (
                format!("n{i}"),
                Note {
                    pitch,
                    start_tick,
                    length_ticks,
                    velocity: 100.0,
                },
            )
        })
        .collect();
    let mut t = bus("Keys", 5.0);
    t.kind = TrackKind::Instrument;
    t.instrument = Some(Instrument {
        kind: "synth".into(),
        params: BTreeMap::new(),
        plugin: None,
        state_key: None,
    });
    t.clips.insert(
        "m".into(),
        Clip {
            start_tick: 0,
            length_ticks: 3840,
            offset_ticks: 0,
            gain_db: 0.0,
            source: ClipSource::Midi { notes },
            stretch: None,
        },
    );
    t
}

fn engine_with(project: &Project, rate: u32) -> (Engine, Renderer) {
    let (mut engine, renderer) = Engine::new(rate);
    for (id, audio) in ramp_assets(1000, 1000) {
        engine.insert_asset(id, audio);
    }
    engine.set_project(project).unwrap();
    (engine, renderer)
}

fn render(r: &mut Renderer, frames: usize) -> Vec<f32> {
    let mut out = vec![0.0; frames * 2];
    r.process(&mut out, 2);
    out
}

#[test]
fn tracks_route_through_buses_and_sends() {
    let mut p = project_with_clip(0, 1920, 0);
    let mut b = bus("Drums bus", 2.0);
    b.volume_db = -6.0206; // halves
    p.tracks.insert("b".into(), b);
    p.tracks.insert("fx".into(), bus("FX", 3.0));
    let t = p.tracks.get_mut("t").unwrap();
    t.output = Some("b".into());
    t.sends.insert(
        "s".into(),
        TrackSend {
            target: "fx".into(),
            level_db: 0.0,
            pre_fader: false,
        },
    );
    let (mut engine, mut r) = engine_with(&p, 1000);
    engine.seek_frames(100).unwrap();
    engine.play().unwrap();
    let out = render(&mut r, 1);
    // Source frame 100: 50 through the halved bus + 100 through the send.
    assert!((out[0] - 150.0).abs() < 0.01, "{}", out[0]);

    // A pre-fader send ignores the track fader.
    let t = p.tracks.get_mut("t").unwrap();
    t.volume_db = -200.0;
    t.sends.get_mut("s").unwrap().pre_fader = true;
    engine.set_project(&p).unwrap();
    let out = render(&mut r, 1);
    assert!((out[0] - 101.0).abs() < 0.01, "{}", out[0]);
}

#[test]
fn bus_cycles_are_broken_not_looped() {
    let mut p = project_with_clip(0, 1920, 0);
    let mut a = bus("A", 2.0);
    a.output = Some("b".into());
    let mut b = bus("B", 3.0);
    b.output = Some("a".into());
    p.tracks.insert("a".into(), a);
    p.tracks.insert("b".into(), b);
    p.tracks.get_mut("t").unwrap().output = Some("a".into());
    let arr = Arrangement::compile(
        &p,
        &ramp_assets(1000, 1000),
        1000,
        None,
        &crate::plugins::NoPlugins,
    );
    // A runs first and feeds B; B's output back to A is dropped (to master).
    let kinds: Vec<_> = arr
        .tracks
        .iter()
        .map(|t| (t.id.as_str(), t.kind, t.output))
        .collect();
    assert_eq!(
        kinds,
        [
            ("t", RtKind::Audio, Some(0)),
            ("a", RtKind::Bus(0), Some(1)),
            ("b", RtKind::Bus(1), None),
        ]
    );
    let (mut engine, mut r) = engine_with(&p, 1000);
    engine.seek_frames(100).unwrap();
    engine.play().unwrap();
    assert!((render(&mut r, 1)[0] - 100.0).abs() < 0.01);
}

#[test]
fn soloing_a_track_keeps_its_bus_and_mutes_the_rest() {
    let mut p = project_with_clip(0, 1920, 0);
    p.tracks.insert("b".into(), bus("Bus", 2.0));
    let t = p.tracks.get_mut("t").unwrap();
    t.output = Some("b".into());
    t.solo = true;
    let mut other = p.tracks["t"].clone();
    other.solo = false;
    other.output = None;
    p.tracks.insert("u".into(), other);
    let (mut engine, mut r) = engine_with(&p, 1000);
    engine.seek_frames(100).unwrap();
    engine.play().unwrap();
    assert!((render(&mut r, 1)[0] - 100.0).abs() < 0.01);
}

#[test]
fn master_volume_and_insert_apply_to_the_mix() {
    let mut p = project_with_clip(0, 1920, 0);
    p.master.volume_db = -6.0206;
    let (mut engine, mut r) = engine_with(&p, 1000);
    engine.seek_frames(100).unwrap();
    engine.play().unwrap();
    assert!((render(&mut r, 1)[0] - 50.0).abs() < 0.01);

    // A fully wet delay on the master: the dry clip disappears.
    p.master.inserts.insert(
        "d".into(),
        Insert {
            order: 1.0,
            kind: "delay".into(),
            bypass: false,
            params: BTreeMap::from([("mix".into(), 1.0), ("time".into(), 500.0)]),
            plugin: None,
            state_key: None,
        },
    );
    engine.set_project(&p).unwrap();
    let out = render(&mut r, 10);
    assert!(out.iter().all(|s| s.abs() < 1e-6));
    let meters = engine.meters();
    assert_eq!(meters.last().unwrap().0, "master");
}

#[test]
fn effect_tails_survive_edits_while_playing() {
    let mut p = project_with_clip(0, 240, 0); // a 125 ms burst
    let reverb = Insert {
        order: 1.0,
        kind: "reverb".into(),
        bypass: false,
        params: BTreeMap::from([("mix".into(), 1.0), ("size".into(), 0.9)]),
        plugin: None,
        state_key: None,
    };
    p.tracks
        .get_mut("t")
        .unwrap()
        .inserts
        .insert("rv".into(), reverb);
    let (mut engine, mut r) = engine_with(&p, 1000);
    engine.play().unwrap();
    render(&mut r, 400);
    // An unrelated edit (a fader) arrives mid-tail.
    p.tracks.get_mut("t").unwrap().volume_db = -0.1;
    engine.set_project(&p).unwrap();
    let after = render(&mut r, 50);
    assert!(
        after.iter().any(|s| s.abs() > 0.01),
        "the reverb tail keeps ringing"
    );

    // Bypassing it stops processing.
    p.tracks
        .get_mut("t")
        .unwrap()
        .inserts
        .get_mut("rv")
        .unwrap()
        .bypass = true;
    engine.set_project(&p).unwrap();
    assert!(render(&mut r, 50).iter().all(|&s| s == 0.0));
}

#[test]
fn midi_clips_play_through_the_synth() {
    // 120 BPM at 48 kHz: a quarter note is 24000 frames.
    let mut p = Project::new("midi");
    p.tracks
        .insert("k".into(), instrument_track(&[(69.0, 960, 960)]));
    let (mut engine, mut r) = engine_with(&p, 48_000);
    engine.play().unwrap();
    let before = render(&mut r, 24_000);
    assert!(before.iter().all(|&s| s == 0.0), "silent before the note");
    let during = render(&mut r, 24_000);
    assert!(during[2000..].iter().any(|s| s.abs() > 0.05), "note sounds");
    render(&mut r, 48_000);
    let after = render(&mut r, 1000);
    assert!(after.iter().all(|s| s.abs() < 1e-3), "and ends");

    // Notes outside the trimmed clip don't play.
    let t = p.tracks.get_mut("k").unwrap();
    let clip = t.clips.get_mut("m").unwrap();
    clip.start_tick = 1920;
    clip.offset_ticks = 1920;
    clip.length_ticks = 1920;
    engine.set_project(&p).unwrap();
    engine.seek_frames(0).unwrap();
    assert!(render(&mut r, 96_000).iter().all(|&s| s == 0.0));
}

#[test]
fn live_midi_plays_while_stopped_and_is_recorded() {
    let mut p = Project::new("live");
    p.tracks.insert("k".into(), instrument_track(&[]));
    let (mut engine, mut r) = engine_with(&p, 48_000);
    engine
        .midi(MidiEvent {
            pitch: 60,
            velocity: 100,
        })
        .unwrap();
    assert!(
        render(&mut r, 4800).iter().all(|&s| s == 0.0),
        "no target yet"
    );
    engine.set_midi_target(Some("k".into())).unwrap();
    engine
        .midi(MidiEvent {
            pitch: 60,
            velocity: 100,
        })
        .unwrap();
    assert!(render(&mut r, 4800)[1000..].iter().any(|s| s.abs() > 0.05));

    let before = engine.record(None).unwrap();
    render(&mut r, 480);
    engine
        .midi(MidiEvent {
            pitch: 60,
            velocity: 0,
        })
        .unwrap();
    render(&mut r, 480);
    engine.collect_midi();
    r.process(&mut [0.0; 2], 2);
    let midi = engine.take_recorded_midi();
    assert_eq!(midi.len(), 1);
    assert_eq!(midi[0].frame, 480);
    assert_eq!(midi[0].event.velocity, 0);
    let _ = before;
}

#[test]
fn jam_taps_the_live_track_and_mixes_remote_audio_by_device_frame() {
    let mut p = Project::new("jam");
    p.tracks.insert("k".into(), instrument_track(&[]));
    let (mut engine, mut r) = engine_with(&p, 48_000);
    let jam = engine.jam_io();
    engine.set_midi_target(Some("k".into())).unwrap();
    render(&mut r, 480);
    assert_eq!(jam.live.written(), 0, "nothing tapped until jamming");

    jam.set_active(true);
    engine
        .midi(MidiEvent {
            pitch: 60,
            velocity: 100,
        })
        .unwrap();
    // Remote audio due at device frame 1000 (480 frames rendered so far).
    assert_eq!(jam.playout.add(1000, &[0.25; 10], &[0.5; 10]), 0);
    jam.set_gain(2.0);
    let out = render(&mut r, 960);
    assert_eq!(jam.live.written(), 1440, "tap indexed by device frame");
    let (mut l, mut rr) = (vec![0.0; 960], vec![0.0; 960]);
    assert!(jam.live.read(480, &mut l, &mut rr));
    assert!(l.iter().any(|s| s.abs() > 0.05), "the live synth is sent");
    // The output is the synth plus the remote audio at frame 1000 (520
    // frames into this render), doubled by the jam gain.
    let i = 520;
    assert!((out[i * 2] - (l[i] + 0.5)).abs() < 1e-6);
    assert!((out[i * 2 + 1] - (rr[i] + 1.0)).abs() < 1e-6);
    let (fr, _) = jam.output_clock.read().unwrap();
    assert!(fr >= 480);
}

#[test]
fn play_at_starts_the_transport_on_the_exact_device_frame() {
    let p = project_with_clip(0, 1920 * 4, 0);
    let (mut engine, mut r) = engine_with(&p, 1000);
    for (id, audio) in ramp_assets(1000, 4000) {
        engine.insert_asset(id, audio);
    }
    render(&mut r, 100);
    engine.play_at(130, 50).unwrap();
    let out = render(&mut r, 50);
    // Frames 100..130 stopped, then the clip from position 50.
    assert!(out[..60].iter().all(|&s| s == 0.0));
    assert_eq!(out[60], 50.0);
    assert_eq!(out[62], 51.0);
    assert!(engine.transport().playing);
    assert_eq!(engine.transport().frame, 70);

    // A start that's already past begins as far in as it should be.
    engine.pause().unwrap();
    engine.play_at(100, 1000).unwrap();
    render(&mut r, 10);
    assert_eq!(engine.transport().frame, 1000 + 50 + 10);
}

fn point(lane: &str, tick: i64, value: f64) -> daw_model::AutomationPoint {
    daw_model::AutomationPoint {
        lane: lane.into(),
        tick,
        value,
    }
}

/// Renders one frame at `frame` (one-frame blocks, so ramps are exact).
fn frame_at(engine: &mut Engine, r: &mut Renderer, frame: u64) -> (f32, f32) {
    engine.seek_frames(frame).unwrap();
    let out = render(r, 1);
    (out[0], out[1])
}

#[test]
fn volume_and_pan_follow_their_automation() {
    // 120 BPM at 1 kHz: 960 ticks = 500 frames. The source is a ramp.
    let mut p = project_with_clip(0, 1920, 0);
    let t = p.tracks.get_mut("t").unwrap();
    t.volume_db = -40.0; // ignored while the lane has points
    t.automation.insert("a".into(), point("volume", 0, 0.0));
    t.automation
        .insert("b".into(), point("volume", 960, -6.0206));
    let (mut engine, mut r) = engine_with(&p, 1000);
    engine.play().unwrap();
    let (l, rr) = frame_at(&mut engine, &mut r, 250);
    let expect = 250.0 * 10f32.powf(-3.0103 / 20.0);
    assert!(
        (l - expect).abs() < 0.05 && (rr - expect).abs() < 0.05,
        "{l} {expect}"
    );
    // Holds after the last point.
    let (l, _) = frame_at(&mut engine, &mut r, 800);
    assert!((l - 400.0).abs() < 0.05, "{l}");

    // The bottom of the range is silence; pan follows its own lane.
    let t = p.tracks.get_mut("t").unwrap();
    t.automation
        .insert("c".into(), point("volume", 1200, -60.0));
    t.automation.insert("p".into(), point("pan", 0, 1.0));
    engine.set_project(&p).unwrap();
    let (l, rr) = frame_at(&mut engine, &mut r, 400);
    assert_eq!(l, 0.0, "panned right");
    assert!(rr > 0.0);
    let (_, rr) = frame_at(&mut engine, &mut r, 700);
    assert_eq!(rr, 0.0, "faded to silence");
}

#[test]
fn ramps_within_a_block_instead_of_stepping() {
    let mut p = project_with_clip(0, 1920, 0);
    let t = p.tracks.get_mut("t").unwrap();
    t.automation.insert("a".into(), point("volume", 0, -60.0));
    t.automation.insert("b".into(), point("volume", 1920, 0.0));
    let (mut engine, mut r) = engine_with(&p, 1000);
    engine.seek_frames(0).unwrap();
    engine.play().unwrap();
    let out = render(&mut r, 1000);
    // Gain only ever rises (source rises too), with no jumps at block edges.
    // (Away from the 2-frame declicks at the clip edges.)
    let gains: Vec<f32> = (5..990).map(|i| out[i * 2] / i as f32).collect();
    assert!(gains.windows(2).all(|w| w[1] >= w[0] - 1e-6));
}

#[test]
fn send_and_master_levels_follow_automation() {
    let mut p = project_with_clip(0, 1920, 0);
    p.tracks.insert("fx".into(), bus("FX", 3.0));
    let t = p.tracks.get_mut("t").unwrap();
    t.volume_db = -200.0;
    t.sends.insert(
        "s".into(),
        TrackSend {
            target: "fx".into(),
            level_db: -200.0, // off, but the lane brings it in
            pre_fader: false,
        },
    );
    t.automation.insert("s1".into(), point("send/s", 0, 0.0));
    t.automation
        .insert("s2".into(), point("send/s", 960, -60.0));
    p.master
        .automation
        .insert("m".into(), point("volume", 0, -6.0206));
    let (mut engine, mut r) = engine_with(&p, 1000);
    engine.play().unwrap();
    let (l, _) = frame_at(&mut engine, &mut r, 100);
    assert_eq!(l, 0.0, "post-fader send of a silent track");
    p.tracks
        .get_mut("t")
        .unwrap()
        .sends
        .get_mut("s")
        .unwrap()
        .pre_fader = true;
    engine.set_project(&p).unwrap();
    // Pre-fader: the send (automated) times the master (automated to -6 dB).
    let (l, _) = frame_at(&mut engine, &mut r, 100);
    let send_db = -60.0 * 100.0 / 500.0;
    let expect = 100.0 * 10f32.powf(send_db / 20.0) * 0.5;
    assert!((l - expect).abs() < 0.05, "{l} {expect}");
    let (l, _) = frame_at(&mut engine, &mut r, 600);
    assert_eq!(l, 0.0, "send automated down to silence");
}

#[test]
fn built_in_effect_and_synth_parameters_follow_automation() {
    let mut p = project_with_clip(0, 1920, 0);
    let t = p.tracks.get_mut("t").unwrap();
    t.inserts.insert(
        "eq".into(),
        Insert {
            order: 1.0,
            kind: "eq".into(),
            bypass: false,
            params: BTreeMap::new(),
            plugin: None,
            state_key: None,
        },
    );
    // The EQ's low shelf at +18 dB (clamped from 30) lifts a slow ramp.
    t.automation
        .insert("e1".into(), point("insert/eq/lowGain", 0, 30.0));
    t.automation
        .insert("bad".into(), point("insert/eq/noSuchParam", 0, 1.0));
    let arr = Arrangement::compile(
        &p,
        &ramp_assets(1000, 1000),
        1000,
        None,
        &crate::plugins::NoPlugins,
    );
    let autos = &arr.tracks[0].inserts[0].autos;
    assert_eq!(autos.len(), 1, "unknown parameters are ignored");
    assert_eq!(autos[0].lane.points, vec![(0, 18.0)]);

    let mut k = instrument_track(&[(69.0, 0, 960)]);
    k.automation
        .insert("i".into(), point("instrument/cutoff", 0, 500.0));
    let mut p = Project::new("p");
    p.tracks.insert("k".into(), k);
    let arr = Arrangement::compile(&p, &HashMap::new(), 1000, None, &crate::plugins::NoPlugins);
    assert_eq!(arr.tracks[0].instrument_autos.len(), 1);
}

/// A 440 Hz sine asset at 48 kHz, `secs` long, as asset "a".
fn sine_engine(p: &Project, secs: f64) -> (Engine, Renderer) {
    let rate = 48_000;
    let n = (secs * f64::from(rate)) as usize;
    let sine = (0..n)
        .map(|i| (std::f64::consts::TAU * 440.0 * i as f64 / f64::from(rate)).sin() as f32 * 0.5)
        .collect();
    let (mut engine, renderer) = Engine::new(rate);
    engine.insert_asset(
        "a".into(),
        std::sync::Arc::new(crate::AudioData::new(rate, vec![sine])),
    );
    engine.set_project(p).unwrap();
    (engine, renderer)
}

fn rising_zero_crossings(x: &[f32]) -> f64 {
    // Interleaved stereo: look at the left channel only.
    let n = x.iter().step_by(2).copied().collect::<Vec<f32>>();
    let c = n.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    c as f64 / (n.len() as f64 / 48_000.0)
}

#[test]
fn stretched_clips_follow_the_tempo_and_keep_their_pitch() {
    // A 2 s source recorded at 60 BPM is 2 beats. At 120 BPM the clip's
    // 2 beats last 1 s, so the source plays twice as fast, same pitch.
    let mut p = project_with_clip(0, 1920, 0);
    p.assets.get_mut("a").unwrap().sample_rate = 48_000;
    p.tracks
        .get_mut("t")
        .unwrap()
        .clips
        .get_mut("c")
        .unwrap()
        .stretch = Some(daw_model::Stretch { bpm: 60.0 });
    let (mut engine, mut r) = sine_engine(&p, 2.0);
    engine.play().unwrap();
    let mut out = Vec::new();
    for _ in 0..30 {
        out.extend(render(&mut r, 2000));
    }
    let frames = out.len() / 2;
    let body = &out[2 * 9_600..2 * 38_400];
    let hz = rising_zero_crossings(body);
    assert!((hz - 440.0).abs() < 10.0, "pitch {hz}");
    let rms = (body.iter().map(|x| x * x).sum::<f32>() / body.len() as f32).sqrt();
    assert!(rms > 0.25, "level {rms}");
    // The clip ends after 1 s (48,000 frames), not 2.
    let tail = &out[2 * 49_000..2 * frames.min(56_000)];
    assert!(tail.iter().all(|x| x.abs() < 1e-3), "silent after the clip");
}

#[test]
fn unstretched_clips_keep_their_speed() {
    let mut p = project_with_clip(0, 1920, 0);
    p.assets.get_mut("a").unwrap().sample_rate = 48_000;
    let (mut engine, mut r) = sine_engine(&p, 2.0);
    engine.play().unwrap();
    let out = render(&mut r, 2000);
    let hz = rising_zero_crossings(&out[200..]);
    assert!((hz - 440.0).abs() < 30.0, "pitch {hz}");
    // Seeking inside a stretched clip lines the stretch up again.
    p.tracks
        .get_mut("t")
        .unwrap()
        .clips
        .get_mut("c")
        .unwrap()
        .stretch = Some(daw_model::Stretch { bpm: 120.0 });
    engine.set_project(&p).unwrap();
    engine.seek_frames(24_000).unwrap();
    let mut out = Vec::new();
    for _ in 0..4 {
        out.extend(render(&mut r, 2000));
    }
    let hz = rising_zero_crossings(&out[2 * 1000..]);
    assert!((hz - 440.0).abs() < 10.0, "pitch after seek {hz}");
}
