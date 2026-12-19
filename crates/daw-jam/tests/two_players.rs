//! Two players in one process, connected over real WebRTC (host
//! candidates on this machine's network interface), each with an engine
//! driven in real time. Checks that what one plays is heard by the other
//! exactly when it should be, in both modes, and that "play together"
//! starts both transports at the same moment.

use daw_engine::input::{input_ring, InputFeed};
use daw_engine::jam_io::clock_micros;
use daw_engine::Engine;
use daw_jam::{JamConfig, JamMode, JamSession, PeerInfo, TransportCmd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const RATE: u32 = 48_000;
const BLOCK: usize = 256;
/// The input plays a 50 ms burst every 1.3 s (not a multiple of the bar,
/// so a burst heard a bar late can't be mistaken for the next one).
const BURST_EVERY: u64 = 62_400;
const BURST_LEN: u64 = 2_400;

/// Renders an engine in real time; keeps the left channel of the output.
struct Player {
    engine: Arc<Mutex<Engine>>,
    /// Jam clock time of device frame 0.
    t0: i64,
    output: Arc<Mutex<Vec<f32>>>,
    stop: Arc<AtomicBool>,
    threads: Vec<thread::JoinHandle<()>>,
}

impl Player {
    fn new(with_input: bool) -> Self {
        let (engine, mut renderer) = Engine::new(RATE);
        let stop = Arc::new(AtomicBool::new(false));
        let output = Arc::new(Mutex::new(Vec::new()));
        let t0 = clock_micros();
        let mut threads = Vec::new();
        {
            let (stop, output) = (Arc::clone(&stop), Arc::clone(&output));
            threads.push(thread::spawn(move || {
                let mut buf = vec![0.0f32; BLOCK * 2];
                let mut rendered = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let due = ((clock_micros() - t0) as u64) * u64::from(RATE) / 1_000_000;
                    // Like a device: a block is rendered as it starts
                    // playing (zero output latency).
                    while rendered <= due {
                        renderer.process(&mut buf, 2);
                        output
                            .lock()
                            .unwrap()
                            .extend(buf.iter().step_by(2).copied());
                        rendered += BLOCK as u64;
                    }
                    thread::sleep(Duration::from_micros(500));
                }
            }));
        }
        if with_input {
            let (tx, rx) = input_ring(1, RATE);
            let mut feed = InputFeed::new(tx, Arc::clone(engine.input()), 1);
            let stop = Arc::clone(&stop);
            threads.push(thread::spawn(move || {
                let _keep = rx;
                let mut buf = vec![0.0f32; BLOCK];
                let mut pushed = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let due = ((clock_micros() - t0) as u64) * u64::from(RATE) / 1_000_000;
                    while pushed + BLOCK as u64 <= due {
                        for (i, s) in buf.iter_mut().enumerate() {
                            let f = pushed + i as u64;
                            let in_burst = f % BURST_EVERY < BURST_LEN && f >= BURST_EVERY;
                            // A 1 kHz tone: what a codec is made for.
                            *s = if in_burst {
                                let phase = (f % BURST_EVERY) as f32 / RATE as f32;
                                0.5 * (std::f32::consts::TAU * 1000.0 * phase).sin()
                            } else {
                                0.0
                            };
                        }
                        feed.push(&buf, 0);
                        pushed += BLOCK as u64;
                    }
                    thread::sleep(Duration::from_micros(500));
                }
            }));
        }
        Self {
            engine: Arc::new(Mutex::new(engine)),
            t0,
            output,
            stop,
            threads,
        }
    }

    fn time_of(&self, frame: u64) -> i64 {
        self.t0 + (frame * 1_000_000 / u64::from(RATE)) as i64
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn config(mode: JamMode, send_input: bool) -> JamConfig {
    JamConfig {
        ice_servers: vec![],
        can_play: true,
        send_input,
        mode,
        gain: 1.0,
        bar_seconds: 0.5,
    }
}

fn info(id: &str) -> PeerInfo {
    PeerInfo {
        id: id.into(),
        name: id.into(),
        can_play: true,
    }
}

type Log = Arc<Mutex<Vec<TransportCmd>>>;

fn session(p: &Player, cfg: JamConfig) -> (JamSession, Log) {
    let log: Log = Arc::default();
    let l = Arc::clone(&log);
    let s = JamSession::start(
        p.engine.lock().unwrap().jam_io(),
        cfg,
        Arc::new(move |cmd| l.lock().unwrap().push(cmd)),
    )
    .unwrap();
    (s, log)
}

fn connect(a: &JamSession, b: &JamSession) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let offer = a.offer(info("bob")).await.unwrap();
        let answer = b.answer(info("ana"), offer).await.unwrap();
        a.accept("bob".into(), answer).await.unwrap();
    });
    // Connected, with clock sync and a few packets measured.
    for _ in 0..100 {
        let ok = |s: &JamSession| {
            s.stats()
                .peers
                .iter()
                .any(|p| p.state == "connected" && p.rtt_ms.is_some())
        };
        if ok(a) && ok(b) {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("not connected: {:?} / {:?}", a.stats(), b.stats());
}

/// Device frames where a burst starts in the output.
fn onsets(samples: &[f32]) -> Vec<u64> {
    let mut out = Vec::new();
    let mut quiet = 0usize;
    for (i, s) in samples.iter().enumerate() {
        if s.abs() > 0.25 {
            if quiet > 4800 {
                out.push(i as u64);
            }
            quiet = 0;
        } else {
            quiet += 1;
        }
    }
    out
}

/// Waits for a few bursts, then checks the last ones: each is heard
/// `delay` after it was played, within `tolerance_us`. Returns the delay.
fn check_heard(ana: &Player, bob: &Player, bob_jam: &JamSession, tolerance_us: i64) -> i64 {
    thread::sleep(Duration::from_millis(4000));
    let delay_ms = bob_jam.stats().peers[0].delay_ms.expect("delay measured");
    let delay = (delay_ms * 1000.0) as i64;
    let heard = onsets(&bob.output.lock().unwrap());
    assert!(heard.len() >= 2, "bob heard {heard:?}");
    for &frame in &heard[heard.len() - 2..] {
        let at = bob.time_of(frame);
        // The burst Ana played that this must be: the nearest one.
        let k = ((at - delay - ana.t0) as f64 / (BURST_EVERY as f64 / f64::from(RATE) * 1e6))
            .round() as u64;
        let played = ana.time_of(k * BURST_EVERY);
        let error = at - played - delay;
        assert!(
            error.abs() <= tolerance_us,
            "burst {k} heard {} µs after it was played, expected {delay}",
            at - played
        );
    }
    // Silence isn't sent and "receiving" means a packet in the last
    // 0.5 s, so between bursts (1.3 s apart) it is false. Look within
    // one burst period instead of at whatever moment the sleep ended.
    let mut stats = bob_jam.stats().peers[0].clone();
    for _ in 0..BURST_EVERY * 1000 / u64::from(RATE) / 20 {
        if stats.receiving {
            break;
        }
        thread::sleep(Duration::from_millis(20));
        stats = bob_jam.stats().peers[0].clone();
    }
    assert!(stats.receiving);
    assert!(stats.can_play);
    delay
}

#[test]
fn tight_mode_hears_the_other_player_a_few_ms_late() {
    let ana = Player::new(true);
    let bob = Player::new(false);
    let (ana_jam, _) = session(&ana, config(JamMode::Tight, true));
    let (bob_jam, _) = session(&bob, config(JamMode::Tight, false));
    connect(&ana_jam, &bob_jam);
    // The delay may have grown since a burst was heard (it shrinks only
    // by 15 ms or more), so this can't be as exact as bar mode.
    let delay = check_heard(&ana, &bob, &bob_jam, 15_000);
    // Network on one machine is fast: the margin plus a packet or so.
    assert!(delay < 40_000, "delay {delay} µs");
    // Ana hears nothing: Bob plays nothing.
    assert!(onsets(&ana.output.lock().unwrap()).is_empty());
}

#[test]
fn bar_mode_hears_the_other_player_exactly_one_bar_late() {
    let ana = Player::new(true);
    let bob = Player::new(false);
    let (ana_jam, _) = session(&ana, config(JamMode::Bar, true));
    let (bob_jam, _) = session(&bob, config(JamMode::Bar, false));
    connect(&ana_jam, &bob_jam);
    let delay = check_heard(&ana, &bob, &bob_jam, 1_000);
    assert_eq!(delay, 500_000, "one 0.5 s bar");
    assert_eq!(bob_jam.stats().peers[0].bars, Some(1));
}

#[test]
fn play_together_starts_both_transports_at_the_same_moment() {
    let ana = Player::new(false);
    let bob = Player::new(false);
    let (ana_jam, ana_log) = session(&ana, config(JamMode::Tight, false));
    let (bob_jam, bob_log) = session(&bob, config(JamMode::Tight, false));
    connect(&ana_jam, &bob_jam);
    thread::sleep(Duration::from_millis(500));
    ana_jam.play(2.0);
    thread::sleep(Duration::from_millis(500));
    let a = ana_log.lock().unwrap().clone();
    let b = bob_log.lock().unwrap().clone();
    let (
        [TransportCmd::PlayAt {
            device_frame: fa,
            position: pa,
        }],
        [TransportCmd::PlayAt {
            device_frame: fb,
            position: pb,
        }],
    ) = (&a[..], &b[..])
    else {
        panic!("{a:?} {b:?}");
    };
    assert_eq!((*pa, *pb), (96_000, 96_000));
    let (ta, tb) = (ana.time_of(*fa), bob.time_of(*fb));
    assert!((ta - tb).abs() < 2_000, "starts {} µs apart", ta - tb);
    assert!(
        ta > clock_micros() - 500_000,
        "scheduled in the future when sent"
    );

    // Stop reaches both.
    bob_jam.stop();
    thread::sleep(Duration::from_millis(300));
    assert_eq!(ana_log.lock().unwrap().last(), Some(&TransportCmd::Stop));
    assert_eq!(bob_log.lock().unwrap().last(), Some(&TransportCmd::Stop));
}

#[test]
fn audio_from_a_listener_is_ignored() {
    let ana = Player::new(true);
    let bob = Player::new(false);
    // Ana's client wrongly sends although she's a viewer; Bob was told by
    // the server she can't play.
    let (ana_jam, _) = session(&ana, config(JamMode::Tight, true));
    let (bob_jam, _) = session(&bob, config(JamMode::Tight, false));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let offer = ana_jam.offer(info("bob")).await.unwrap();
        let listener = PeerInfo {
            can_play: false,
            ..info("ana")
        };
        let answer = bob_jam.answer(listener, offer).await.unwrap();
        ana_jam.accept("bob".into(), answer).await.unwrap();
    });
    thread::sleep(Duration::from_millis(3500));
    assert_eq!(bob_jam.stats().peers[0].state, "connected");
    assert!(onsets(&bob.output.lock().unwrap()).is_empty());
}
