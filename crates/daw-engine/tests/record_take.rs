//! Records the metronome through a simulated loopback cable, with output
//! and input latency, through the whole pipeline: input ring, recorder
//! thread, audio-thread marks, take planning and FLAC. After latency
//! compensation every recorded click must land exactly on its beat.

use daw_engine::input::{input_ring, InputFeed};
use daw_engine::recorder::Recorder;
use daw_engine::recording::{encode_take_flac, plan_take};
use daw_engine::Engine;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const RATE: u32 = 48_000;
const BLOCK: usize = 256;
const OUT_LATENCY: u32 = 700;
const IN_LATENCY: u32 = 300;

#[test]
fn loopback_take_lands_on_the_beat_after_latency_compensation() {
    let (mut engine, mut renderer) = Engine::new(RATE);
    engine
        .set_project(&daw_model::Project::new("loopback"))
        .unwrap();
    engine.set_metronome(true, 1.0).unwrap();

    let shared = Arc::clone(engine.input());
    let recorder = Recorder::spawn();
    let (tx, rx) = input_ring(1, RATE);
    recorder.set_source(rx, 1, RATE, 0);
    let mut feed = InputFeed::new(tx, Arc::clone(&shared), 1);

    // The "device": renders a block, and what it plays comes back in on
    // the input OUT_LATENCY + IN_LATENCY frames later.
    let stop = Arc::new(AtomicBool::new(false));
    let device = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut cable: VecDeque<f32> =
                std::iter::repeat_n(0.0, (OUT_LATENCY + IN_LATENCY) as usize).collect();
            let mut out = vec![0.0f32; BLOCK];
            let mut input = vec![0.0f32; BLOCK];
            while !stop.load(Ordering::Relaxed) {
                renderer.report_output_latency(OUT_LATENCY);
                renderer.process(&mut out, 1);
                cable.extend(out.iter().copied());
                for s in input.iter_mut() {
                    *s = cable.pop_front().unwrap();
                }
                feed.push(&input, IN_LATENCY);
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };

    let dir = std::env::temp_dir().join(format!("daw-loopback-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Start from a position that isn't on a tick, so grid alignment is
    // exercised too: 0.25 s + 10 frames.
    engine.seek_frames(12_010).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let from = shared.captured_frames.load(Ordering::Acquire);
    recorder.start(from, dir.join("take.raw")).unwrap();
    let before = engine.record(engine.count_in(1)).unwrap();
    while engine.transport().frame < 12_010 + 2 * RATE as u64 {
        std::thread::sleep(Duration::from_millis(5));
    }
    let marks = engine.finish_recording(before, true).unwrap().unwrap();
    let latency = i64::from(engine.measured_latency_frames());
    assert_eq!(latency, i64::from(OUT_LATENCY + IN_LATENCY));
    let until =
        marks.start_input_frame as i64 + latency + (marks.stop_frame - marks.start_frame) as i64;
    let raw = recorder.stop(until as u64, Duration::from_secs(2)).unwrap();
    stop.store(true, Ordering::Relaxed);
    device.join().unwrap();

    let tempo = engine.tempo();
    let plan = plan_take(marks, latency, raw.first_input_frame, &tempo, RATE).unwrap();
    // 12 010 frames is tick 480.4 at 120 BPM, 48 kHz (25 frames per tick).
    assert_eq!(plan.start_tick, 481);
    let flac = dir.join("take.flac");
    encode_take_flac(&raw, &plan, &[0], &flac).unwrap();
    let audio = daw_engine::decode::decode_file(&flac).unwrap();
    let samples = &audio.channels[0];

    // The file starts at tick 481 = frame 12 025. Beats are every 24 000
    // frames from 0, so the first click in the take is at 24 000 - 12 025.
    let clip_start = 12_025usize;
    let onsets: Vec<usize> = (1..plan.frames as usize)
        .filter(|&i| samples[i].abs() > 0.01 && samples[i - 1..i].iter().all(|s| s.abs() <= 0.01))
        .filter(|&i| {
            samples[i.saturating_sub(200)..i]
                .iter()
                .all(|s| s.abs() <= 0.01)
        })
        .map(|i| i + clip_start)
        .collect();
    assert!(onsets.len() >= 3, "clicks at {onsets:?}");
    for onset in &onsets {
        // The click's attack starts at zero, so its first audible sample is
        // a frame or two after the beat.
        let beat = (onset + 12_000) / 24_000 * 24_000;
        assert!(
            (beat..=beat + 3).contains(onset),
            "click at timeline frame {onset}, beat at {beat} (all: {onsets:?})"
        );
    }
}
