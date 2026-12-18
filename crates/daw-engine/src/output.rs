//! Audio device output through cpal (CoreAudio, WASAPI, ALSA).

use crate::{Engine, Renderer};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use std::sync::mpsc;
use std::thread;

#[derive(Debug, thiserror::Error)]
pub enum OutputError {
    #[error("no audio output device found")]
    NoDevice,
    #[error("audio device error: {0}")]
    Device(String),
}

/// Keeps the output stream alive. Dropping it stops audio.
pub struct OutputHandle {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
}

impl Drop for OutputHandle {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Opens the default output device and starts an engine on it.
///
/// cpal streams are not `Send` on every platform, so the stream lives on its
/// own thread for its whole life; this function waits until it's running.
pub fn start_default_output() -> Result<(Engine, OutputHandle), OutputError> {
    let (ready_tx, ready_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();

    let thread = thread::Builder::new()
        .name("audio-output".into())
        .spawn(move || {
            let started = open_stream();
            match started {
                Ok((stream, engine, name, rate, channels)) => {
                    let _ = ready_tx.send(Ok((engine, name, rate, channels)));
                    // Park until the handle is dropped (sender closes).
                    let _ = stop_rx.recv();
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })
        .map_err(|e| OutputError::Device(e.to_string()))?;

    let (engine, device_name, sample_rate, channels) = ready_rx
        .recv()
        .map_err(|_| OutputError::Device("audio thread exited".into()))??;
    Ok((
        engine,
        OutputHandle {
            stop: Some(stop_tx),
            thread: Some(thread),
            device_name,
            sample_rate,
            channels,
        },
    ))
}

type Opened = (cpal::Stream, Engine, String, u32, u16);

fn open_stream() -> Result<Opened, OutputError> {
    let host = cpal::default_host();
    let device = host.default_output_device().ok_or(OutputError::NoDevice)?;
    let name = device
        .id()
        .map(|id| id.to_string())
        .unwrap_or_else(|_| "default".into());
    let supported = device
        .default_output_config()
        .map_err(|e| OutputError::Device(e.to_string()))?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let rate = config.sample_rate;
    let channels = config.channels;

    let (engine, renderer) = Engine::new(rate);
    let stream = match format {
        cpal::SampleFormat::F32 => build::<f32>(&device, &config, renderer),
        cpal::SampleFormat::I16 => build::<i16>(&device, &config, renderer),
        cpal::SampleFormat::I32 => build::<i32>(&device, &config, renderer),
        cpal::SampleFormat::U16 => build::<u16>(&device, &config, renderer),
        cpal::SampleFormat::F64 => build::<f64>(&device, &config, renderer),
        other => Err(OutputError::Device(format!(
            "unsupported sample format {other}"
        ))),
    }?;
    stream
        .play()
        .map_err(|e| OutputError::Device(e.to_string()))?;
    Ok((stream, engine, name, rate, channels))
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut renderer: Renderer,
) -> Result<cpal::Stream, OutputError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let rate = f64::from(config.sample_rate);
    // Sized for very large device buffers so the callback never allocates.
    let mut buf = vec![0.0f32; 16_384 * channels];
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                // How long until what we write now is heard; recording uses
                // it for latency compensation.
                let ts = info.timestamp();
                let latency = ts.playback.duration_since(ts.callback).as_secs_f64() * rate;
                renderer.report_output_latency(latency as u32);
                for chunk in data.chunks_mut(buf.len()) {
                    let tmp = &mut buf[..chunk.len()];
                    renderer.process(tmp, channels);
                    for (o, s) in chunk.iter_mut().zip(tmp.iter()) {
                        *o = T::from_sample(*s);
                    }
                }
            },
            |err| log::error!("audio stream error: {err}"),
            None,
        )
        .map_err(|e| OutputError::Device(e.to_string()))
}
