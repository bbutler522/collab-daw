//! `collab-daw-plugin-host`: runs one third-party plugin for Collab DAW.
//!
//! ```text
//! collab-daw-plugin-host scan <clap|vst3> <path>      describe a plugin file
//! collab-daw-plugin-host serve <shm-path> <signal>    host one instance
//! ```
//!
//! The app starts one `serve` process per plugin instance, so a plugin that
//! crashes takes only its own process down. See `daw-plugin-ipc` for the
//! protocol.

mod clap;
mod plugin;
mod serve;
mod vst3;

use daw_plugin_ipc::PluginFormat;
use std::path::{Path, PathBuf};

fn parse_format(s: &str) -> Option<PluginFormat> {
    match s {
        "clap" => Some(PluginFormat::Clap),
        "vst3" => Some(PluginFormat::Vst3),
        _ => None,
    }
}

fn scan(format: PluginFormat, path: &Path) -> i32 {
    let result = match format {
        PluginFormat::Clap => clap::scan(path),
        PluginFormat::Vst3 => vst3::scan(path),
    };
    match result {
        Ok(plugins) => {
            // The app reads the last line that starts with '['.
            println!(
                "\n{}",
                serde_json::to_string(&plugins).expect("serializable")
            );
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn usage() -> i32 {
    eprintln!(
        "usage:\n  collab-daw-plugin-host scan <clap|vst3> <path>\n  collab-daw-plugin-host serve <shm-path> <signal-name>"
    );
    2
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["scan", format, path] => match parse_format(format) {
            Some(f) => scan(f, Path::new(path)),
            None => usage(),
        },
        ["serve", shm, signal] => serve::serve(PathBuf::from(shm), signal),
        ["--version"] => {
            println!("collab-daw-plugin-host {}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => usage(),
    };
    std::process::exit(code);
}
