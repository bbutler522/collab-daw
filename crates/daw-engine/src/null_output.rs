//! A clock-driven stand-in for an audio device.
//!
//! Used when no output device is available (CI, headless machines, a laptop
//! with audio disabled) so the app and transport still work, just silently.

use crate::{Engine, Renderer};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub struct NullOutput {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for NullOutput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn start_null_output(sample_rate: u32) -> (Engine, NullOutput) {
    let (engine, renderer) = Engine::new(sample_rate);
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = Arc::clone(&stop);
        thread::Builder::new()
            .name("null-output".into())
            .spawn(move || run(renderer, sample_rate, &stop))
            .expect("spawn null output thread")
    };
    (
        engine,
        NullOutput {
            stop,
            thread: Some(thread),
        },
    )
}

fn run(mut renderer: Renderer, sample_rate: u32, stop: &AtomicBool) {
    const BLOCK: usize = 512;
    let mut buf = vec![0.0f32; BLOCK * 2];
    let started = Instant::now();
    let mut rendered: u64 = 0;
    while !stop.load(Ordering::Relaxed) {
        let due = (started.elapsed().as_secs_f64() * f64::from(sample_rate)) as u64;
        while rendered + BLOCK as u64 <= due {
            renderer.process(&mut buf, 2);
            rendered += BLOCK as u64;
        }
        thread::sleep(Duration::from_millis(5));
    }
}
