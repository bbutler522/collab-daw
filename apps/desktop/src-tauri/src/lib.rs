//! Tauri shell: wires the web UI to the audio engine.

mod commands;
mod state;

use state::AppState;
use std::time::Duration;
use tauri::{Emitter, Manager};

/// How often the playhead and meters are pushed to the UI.
const TRANSPORT_EVENT_INTERVAL: Duration = Duration::from_millis(33);

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let state = AppState::start();
            app.manage(state);

            // Publish transport state ~30 times a second.
            let handle = app.handle().clone();
            std::thread::Builder::new()
                .name("transport-events".into())
                .spawn(move || loop {
                    std::thread::sleep(TRANSPORT_EVENT_INTERVAL);
                    let transport = handle.state::<AppState>().transport();
                    if handle.emit("transport", transport).is_err() {
                        break;
                    }
                })?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::audio_info,
            commands::load_audio,
            commands::update_project,
            commands::play,
            commands::pause,
            commands::seek,
            commands::read_project_file,
            commands::write_project_file,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Collab DAW");
}
