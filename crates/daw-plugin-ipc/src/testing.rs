//! Helpers for tests in this workspace that need the real host binary and
//! the test CLAP plugin (`crates/daw-test-plugin`). Not for the app.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn target_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR") {
        return PathBuf::from(dir);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")
}

fn profile_dir() -> PathBuf {
    // Test binaries live in target/<profile>/deps.
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent()?.parent().map(Path::to_path_buf))
        .filter(|p| p.join("deps").is_dir())
        .unwrap_or_else(|| target_dir().join("debug"))
}

fn cargo_build(package: &str) {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args(["build", "-p", package])
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."));
    if profile_dir().file_name().is_some_and(|n| n == "release") {
        cmd.arg("--release");
    }
    let status = cmd.status().expect("run cargo");
    assert!(status.success(), "cargo build -p {package} failed");
}

/// The host binary, built if it isn't there yet.
pub fn host_binary() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let path = profile_dir().join(crate::HOST_BINARY);
        if !path.is_file() {
            cargo_build("daw-plugin-host");
        }
        assert!(path.is_file(), "no host binary at {}", path.display());
        path
    })
    .clone()
}

/// The test plugin as a `.clap` file in a fresh folder of its own (so a
/// scan of that folder finds exactly it).
pub fn test_plugin() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let name = if cfg!(target_os = "macos") {
            "libdaw_test_plugin.dylib"
        } else if cfg!(windows) {
            "daw_test_plugin.dll"
        } else {
            "libdaw_test_plugin.so"
        };
        // A dev-dependency on daw-test-plugin leaves it in deps/.
        let candidates = [
            profile_dir().join("deps").join(name),
            profile_dir().join(name),
        ];
        let built = match candidates.iter().find(|p| p.is_file()) {
            Some(p) => p.clone(),
            None => {
                cargo_build("daw-test-plugin");
                candidates[1].clone()
            }
        };
        let dir = std::env::temp_dir().join(format!("cdaw-test-plugins-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let dest = dir.join("CollabDawTest.clap");
        std::fs::copy(&built, &dest).expect("copy test plugin");
        dest
    })
    .clone()
}

pub const TEST_GAIN: &str = "app.collabdaw.test.gain";
pub const TEST_SYNTH: &str = "app.collabdaw.test.synth";
