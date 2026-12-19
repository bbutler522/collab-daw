//! Auto-update, for release builds made with the `updater` feature.
//!
//! The release workflow turns the feature on only when the updater signing
//! key is configured (see docs/releasing.md), because the updater plugin
//! refuses to start without a public key in the config. Without the feature
//! this is a plugin that does nothing, so `lib.rs` needs no `cfg`.
//!
//! On launch it asks the update endpoint once whether there is a newer
//! version. If there is, it asks the person, then downloads, installs and
//! restarts. Debug builds never check.

use tauri::plugin::{Builder, TauriPlugin};
use tauri::Runtime;

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("collab-daw-updater")
        .setup(|_app, _api| {
            #[cfg(all(feature = "updater", not(debug_assertions)))]
            enabled::start(_app)?;
            Ok(())
        })
        .build()
}

#[cfg(all(feature = "updater", not(debug_assertions)))]
mod enabled {
    use tauri::{AppHandle, Runtime};
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    use tauri_plugin_updater::UpdaterExt;

    pub fn start<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
        app.plugin(tauri_plugin_updater::Builder::new().build())?;
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = check(&app).await {
                log::warn!("update check: {e}");
            }
        });
        Ok(())
    }

    async fn check<R: Runtime>(app: &AppHandle<R>) -> Result<(), Box<dyn std::error::Error>> {
        let Some(update) = app.updater()?.check().await? else {
            return Ok(());
        };
        let mut text = format!(
            "Collab DAW {} is available (you have {}).",
            update.version, update.current_version
        );
        if let Some(notes) = update.body.as_deref().filter(|n| !n.trim().is_empty()) {
            text.push_str("\n\n");
            text.push_str(notes.trim());
        }
        text.push_str("\n\nInstall it now? Collab DAW will restart.");

        let (tx, mut rx) = tauri::async_runtime::channel(1);
        app.dialog()
            .message(text)
            .title("Update available")
            .kind(MessageDialogKind::Info)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Install and restart".into(),
                "Later".into(),
            ))
            .show(move |yes| {
                let _ = tx.blocking_send(yes);
            });
        if rx.recv().await != Some(true) {
            return Ok(());
        }

        update.download_and_install(|_, _| {}, || {}).await?;
        app.restart();
    }
}
