//! Live jamming commands. The UI does the signaling (through the sync
//! server); these run the WebRTC side in `daw-jam` and wire its shared
//! transport to the engine.

use crate::state::AppState;
use daw_jam::{JamConfig, JamMode, JamSession, JamStats, PeerInfo, TransportCmd};
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Manager, State};

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// The jam this app is in, if any.
#[derive(Default)]
pub struct Jam(Mutex<Option<Arc<JamSession>>>);

impl Jam {
    fn get(&self) -> Option<Arc<JamSession>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn session(&self) -> CmdResult<Arc<JamSession>> {
        self.get().ok_or_else(|| "not in a jam".to_string())
    }

    fn replace(&self, next: Option<Arc<JamSession>>) -> Option<Arc<JamSession>> {
        std::mem::replace(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()), next)
    }
}

/// One bar at the playhead's tempo and meter.
fn bar_seconds(state: &AppState) -> f64 {
    let engine = state.engine();
    engine
        .count_in(1)
        .map(|c| c.frames as f64 / f64::from(engine.sample_rate()))
        .unwrap_or(2.0)
}

#[tauri::command]
pub async fn jam_start(
    app: AppHandle,
    jam: State<'_, Jam>,
    mut config: JamConfig,
) -> CmdResult<()> {
    let state = app.state::<AppState>();
    config.bar_seconds = bar_seconds(&state);
    let io = state.engine().jam_io();
    let handle = app.clone();
    let session = JamSession::start(
        io,
        config,
        Arc::new(move |cmd| {
            let state = handle.state::<AppState>();
            let mut engine = state.engine();
            let result = match cmd {
                TransportCmd::PlayAt {
                    device_frame,
                    position,
                } => engine.play_at(device_frame, position),
                TransportCmd::Stop => engine.pause(),
            };
            if let Err(e) = result {
                log::warn!("jam transport: {e}");
            }
        }),
    )
    .map_err(err)?;
    if let Some(old) = jam.replace(Some(Arc::new(session))) {
        old.close().await;
    }
    Ok(())
}

#[tauri::command]
pub async fn jam_stop(jam: State<'_, Jam>) -> CmdResult<()> {
    if let Some(old) = jam.replace(None) {
        old.close().await;
    }
    Ok(())
}

/// Starts a connection to a player already in the jam; returns the offer.
#[tauri::command]
pub async fn jam_offer(jam: State<'_, Jam>, peer: PeerInfo) -> CmdResult<String> {
    jam.session()?.offer(peer).await.map_err(err)
}

/// Answers a newcomer's offer.
#[tauri::command]
pub async fn jam_answer(jam: State<'_, Jam>, peer: PeerInfo, offer: String) -> CmdResult<String> {
    jam.session()?.answer(peer, offer).await.map_err(err)
}

#[tauri::command]
pub async fn jam_accept(jam: State<'_, Jam>, peer_id: String, answer: String) -> CmdResult<()> {
    jam.session()?.accept(peer_id, answer).await.map_err(err)
}

#[tauri::command]
pub fn jam_remove(jam: State<'_, Jam>, peer_id: String) -> CmdResult<()> {
    jam.session()?.remove(&peer_id);
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JamSettings {
    mode: Option<JamMode>,
    send_input: Option<bool>,
    gain: Option<f32>,
    can_play: Option<bool>,
}

#[tauri::command]
pub fn jam_settings(jam: State<'_, Jam>, settings: JamSettings) -> CmdResult<()> {
    let s = jam.session()?;
    if let Some(m) = settings.mode {
        s.set_mode(m);
    }
    if let Some(v) = settings.send_input {
        s.set_send_input(v);
    }
    if let Some(g) = settings.gain {
        s.set_gain(g);
    }
    if let Some(c) = settings.can_play {
        s.set_can_play(c);
    }
    Ok(())
}

/// Starts everyone's transport together from `seconds`.
#[tauri::command]
pub fn jam_play(state: State<'_, AppState>, jam: State<'_, Jam>, seconds: f64) -> CmdResult<()> {
    let s = jam.session()?;
    s.set_bar_seconds(bar_seconds(&state));
    s.play(seconds);
    Ok(())
}

#[tauri::command]
pub fn jam_pause(jam: State<'_, Jam>) -> CmdResult<()> {
    jam.session()?.stop();
    Ok(())
}

#[tauri::command]
pub fn jam_stats(state: State<'_, AppState>, jam: State<'_, Jam>) -> Option<JamStats> {
    let s = jam.get()?;
    // The tempo may have changed; bar mode follows it.
    s.set_bar_seconds(bar_seconds(&state));
    Some(s.stats())
}
