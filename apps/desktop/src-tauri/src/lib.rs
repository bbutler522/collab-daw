//! Tauri shell: wires the web UI to the audio engine.

mod commands;
mod export;
mod jam;
mod plugins;
mod state;
mod updater;

use state::AppState;
use std::time::Duration;
use tauri::{Emitter, Manager};

/// How often the playhead and meters are pushed to the UI.
const TRANSPORT_EVENT_INTERVAL: Duration = Duration::from_millis(33);

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(updater::init())
        .setup(|app| {
            // Content-addressed audio cache: imported files are copied here
            // and collaborators' files are downloaded here.
            let data_dir = app.path().app_local_data_dir()?;
            let takes_dir = data_dir.join("takes");
            commands::clean_takes_dir(&takes_dir);
            let state = AppState::start(
                daw_assets::AssetCache::new(data_dir.join("assets")),
                takes_dir,
                plugins::Plugins::new(&data_dir),
            );
            plugins::configure_engine(&state, data_dir.join("plugin-state"));
            app.manage(state);
            app.manage(jam::Jam::default());
            app.manage(export::Exports::default());

            // Pick up plugins installed since the last run.
            let scan = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = plugins::rescan(scan, false).await {
                    log::warn!("plugin scan: {e}");
                }
            });

            // Publish transport state ~30 times a second.
            let handle = app.handle().clone();
            std::thread::Builder::new()
                .name("transport-events".into())
                .spawn(move || {
                    let mut plugin_summary = plugins::PluginSummary::default();
                    loop {
                        std::thread::sleep(TRANSPORT_EVENT_INTERVAL);
                        let transport = handle.state::<AppState>().transport();
                        if handle.emit("transport", transport).is_err() {
                            break;
                        }
                        // Plugin loads, crashes and knob turns in editors.
                        plugins::pump(&handle, &mut plugin_summary);
                    }
                })?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::audio_info,
            commands::import_audio,
            commands::load_cached_audio,
            commands::fetch_asset,
            commands::upload_asset,
            commands::load_peaks,
            commands::list_input_devices,
            commands::set_input_device,
            commands::set_metronome,
            commands::set_looping,
            commands::start_recording,
            commands::stop_recording,
            commands::list_midi_inputs,
            commands::set_midi_input,
            commands::midi_note,
            commands::set_midi_target,
            commands::update_project,
            commands::play,
            commands::pause,
            commands::seek,
            commands::read_project_file,
            commands::write_project_file,
            plugins::plugin_list,
            plugins::plugin_rescan,
            plugins::plugin_slots,
            plugins::plugin_params,
            plugins::plugin_open_editor,
            plugins::plugin_close_editor,
            plugins::plugin_reload,
            plugins::plugin_save_state,
            plugins::freeze_track,
            export::export_audio,
            export::export_cancel,
            export::bounce_mix,
            jam::jam_start,
            jam::jam_stop,
            jam::jam_offer,
            jam::jam_answer,
            jam::jam_accept,
            jam::jam_remove,
            jam::jam_settings,
            jam::jam_play,
            jam::jam_pause,
            jam::jam_stats,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Collab DAW");
}
