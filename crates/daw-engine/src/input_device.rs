//! Audio input devices through cpal, plus the built-in test tone.

use crate::input::{
    input_ring, InputFeed, InputShared, TestToneInput, TEST_TONE_ID, TEST_TONE_NAME,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use rtrb::Consumer;
use serde::Serialize;
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("no audio input device found")]
    NoDevice,
    #[error("the input device was not found (unplugged?)")]
    NotFound,
    #[error("{0} can't record at {1} Hz, the output's rate; pick another input or change the output's rate in your system settings")]
    RateUnsupported(String, u32),
    #[error("audio input error: {0}")]
    Device(String),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputDeviceInfo {
    pub id: String,
    pub name: String,
    /// Most channels the device offers.
    pub channels: u16,
    pub is_default: bool,
}

fn device_name(device: &cpal::Device) -> String {
    device
        .description()
        .map(|d| d.name().to_owned())
        .or_else(|_| device.id().map(|id| id.to_string()))
        .unwrap_or_else(|_| "Unknown input".into())
}

/// Input devices on the default host, then the built-in test tone.
pub fn list_input_devices() -> Vec<InputDeviceInfo> {
    let host = cpal::default_host();
    let default_id = host.default_input_device().and_then(|d| d.id().ok());
    let mut list: Vec<InputDeviceInfo> = host
        .input_devices()
        .map(|devices| {
            devices
                .filter_map(|d| {
                    let id = d.id().ok()?;
                    let channels = d
                        .supported_input_configs()
                        .ok()?
                        .map(|c| c.channels())
                        .max()?;
                    Some(InputDeviceInfo {
                        name: device_name(&d),
                        is_default: Some(&id) == default_id.as_ref(),
                        id: id.to_string(),
                        channels,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    list.push(InputDeviceInfo {
        id: TEST_TONE_ID.into(),
        name: TEST_TONE_NAME.into(),
        channels: 1,
        is_default: false,
    });
    list
}

/// Keeps an input running. Dropping it stops the input.
pub struct InputHandle {
    _kind: InputKind,
    pub name: String,
    pub channels: u16,
}

#[allow(dead_code)]
enum InputKind {
    Device {
        stop: mpsc::Sender<()>,
        thread: Option<thread::JoinHandle<()>>,
    },
    TestTone(TestToneInput),
}

impl Drop for InputKind {
    fn drop(&mut self) {
        if let InputKind::Device { stop, thread } = self {
            let (tx, _) = mpsc::channel();
            drop(std::mem::replace(stop, tx));
            if let Some(t) = thread.take() {
                let _ = t.join();
            }
        }
    }
}

/// Opens input `id` (`None` for the system default) at `sample_rate`, which
/// must match the output so recorded frames line up with played frames.
/// Returns the handle and the ring the recorder should drain.
pub fn open_input(
    id: Option<&str>,
    sample_rate: u32,
    shared: Arc<InputShared>,
) -> Result<(InputHandle, Consumer<f32>), InputError> {
    if id == Some(TEST_TONE_ID) {
        let (tx, rx) = input_ring(1, sample_rate);
        let tone = TestToneInput::start(InputFeed::new(tx, shared, 1), sample_rate);
        return Ok((
            InputHandle {
                _kind: InputKind::TestTone(tone),
                name: TEST_TONE_NAME.into(),
                channels: 1,
            },
            rx,
        ));
    }

    let id = id.map(str::to_owned);
    let (ready_tx, ready_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    // cpal streams are not Send everywhere: the stream lives on its own
    // thread, like the output.
    let thread = thread::Builder::new()
        .name("audio-input".into())
        .spawn(
            move || match open_stream(id.as_deref(), sample_rate, shared) {
                Ok((stream, rx, name, channels)) => {
                    let _ = ready_tx.send(Ok((rx, name, channels)));
                    let _ = stop_rx.recv();
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            },
        )
        .map_err(|e| InputError::Device(e.to_string()))?;
    let (rx, name, channels) = ready_rx
        .recv()
        .map_err(|_| InputError::Device("input thread exited".into()))??;
    Ok((
        InputHandle {
            _kind: InputKind::Device {
                stop: stop_tx,
                thread: Some(thread),
            },
            name,
            channels,
        },
        rx,
    ))
}

type Opened = (cpal::Stream, Consumer<f32>, String, u16);

fn open_stream(
    id: Option<&str>,
    sample_rate: u32,
    shared: Arc<InputShared>,
) -> Result<Opened, InputError> {
    let host = cpal::default_host();
    let device = match id {
        Some(id) => {
            let id: cpal::DeviceId = id.parse().map_err(|_| InputError::NotFound)?;
            host.device_by_id(&id).ok_or(InputError::NotFound)?
        }
        None => host.default_input_device().ok_or(InputError::NoDevice)?,
    };
    let name = device_name(&device);

    // The device's default if it runs at our rate, else any configuration
    // that does, preferring float samples and more channels.
    let config = match device.default_input_config() {
        Ok(c) if c.sample_rate() == sample_rate => c,
        _ => {
            let rank = |f: cpal::SampleFormat| match f {
                cpal::SampleFormat::F32 => 3,
                cpal::SampleFormat::I32 => 2,
                cpal::SampleFormat::I16 => 1,
                _ => 0,
            };
            device
                .supported_input_configs()
                .map_err(|e| InputError::Device(e.to_string()))?
                .filter(|c| {
                    c.min_sample_rate() <= sample_rate && sample_rate <= c.max_sample_rate()
                })
                .max_by_key(|c| (rank(c.sample_format()), c.channels()))
                .map(|c| c.with_sample_rate(sample_rate))
                .ok_or_else(|| InputError::RateUnsupported(name.clone(), sample_rate))?
        }
    };
    let format = config.sample_format();
    let stream_config: cpal::StreamConfig = config.into();
    let channels = stream_config.channels;
    let (tx, rx) = input_ring(usize::from(channels), sample_rate);
    let feed = InputFeed::new(tx, shared, usize::from(channels));

    let stream = match format {
        cpal::SampleFormat::F32 => build::<f32>(&device, &stream_config, feed),
        cpal::SampleFormat::I16 => build::<i16>(&device, &stream_config, feed),
        cpal::SampleFormat::I32 => build::<i32>(&device, &stream_config, feed),
        cpal::SampleFormat::U16 => build::<u16>(&device, &stream_config, feed),
        cpal::SampleFormat::F64 => build::<f64>(&device, &stream_config, feed),
        other => Err(InputError::Device(format!(
            "unsupported sample format {other}"
        ))),
    }?;
    stream
        .play()
        .map_err(|e| InputError::Device(e.to_string()))?;
    Ok((stream, rx, name, channels))
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut feed: InputFeed,
) -> Result<cpal::Stream, InputError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let rate = f64::from(config.sample_rate);
    // Sized for very large device buffers so the callback never allocates.
    let mut buf = vec![0.0f32; 16_384 * channels];
    device
        .build_input_stream(
            *config,
            move |data: &[T], info: &cpal::InputCallbackInfo| {
                let ts = info.timestamp();
                let latency = ts.callback.duration_since(ts.capture).as_secs_f64() * rate;
                for chunk in data.chunks(buf.len()) {
                    let tmp = &mut buf[..chunk.len()];
                    for (o, s) in tmp.iter_mut().zip(chunk) {
                        *o = s.to_sample::<f32>();
                    }
                    feed.push(tmp, latency as u32);
                }
            },
            |err| log::error!("audio input error: {err}"),
            None,
        )
        .map_err(|e| InputError::Device(e.to_string()))
}
