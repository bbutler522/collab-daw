//! Finding plugins on this machine.
//!
//! Plugin files are found in each format's standard folders, then each file
//! is described by the host binary in its own short-lived process
//! (`collab-daw-plugin-host scan <format> <path>`), so a plugin that crashes
//! or hangs while loading only fails its own entry. Results are cached by
//! path and modification time; a rescan only opens new or changed files.

use crate::protocol::{PluginFormat, PluginInfo};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// How long one file may take to describe itself.
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(30);

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn env_dirs(var: &str) -> Vec<PathBuf> {
    std::env::var_os(var)
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default()
}

/// The standard folders for a format on this platform, plus any listed in
/// `CLAP_PATH` (CLAP's own convention) or `COLLAB_DAW_PLUGIN_PATH`.
pub fn standard_dirs(format: PluginFormat) -> Vec<PathBuf> {
    let name = match format {
        PluginFormat::Clap => "CLAP",
        PluginFormat::Vst3 => "VST3",
    };
    let mut dirs = Vec::new();
    if format == PluginFormat::Clap {
        dirs.extend(env_dirs("CLAP_PATH"));
    }
    dirs.extend(env_dirs("COLLAB_DAW_PLUGIN_PATH"));
    if cfg!(target_os = "macos") {
        if let Some(h) = home() {
            dirs.push(h.join("Library/Audio/Plug-Ins").join(name));
        }
        dirs.push(Path::new("/Library/Audio/Plug-Ins").join(name));
    } else if cfg!(windows) {
        if let Some(common) = std::env::var_os("COMMONPROGRAMFILES") {
            dirs.push(PathBuf::from(common).join(name));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join("Programs/Common").join(name));
        }
    } else {
        let lower = name.to_lowercase();
        if let Some(h) = home() {
            dirs.push(h.join(format!(".{lower}")));
        }
        dirs.push(Path::new("/usr/lib").join(&lower));
        dirs.push(Path::new("/usr/local/lib").join(&lower));
    }
    dirs
}

fn extension(format: PluginFormat) -> &'static str {
    match format {
        PluginFormat::Clap => "clap",
        PluginFormat::Vst3 => "vst3",
    }
}

/// Plugin files and bundles under `dirs`. Bundles (folders named
/// `*.clap`/`*.vst3`) are not searched inside.
pub fn find_plugin_files(format: PluginFormat, dirs: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, ext: &str, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            let is_plugin = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(ext));
            if is_plugin {
                out.push(path);
            } else if path.is_dir() && depth < 6 {
                walk(&path, ext, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    for dir in dirs {
        walk(dir, extension(format), 0, &mut out);
    }
    out.dedup();
    out
}

/// A modification stamp for a file or bundle: the newest of the path and
/// the files one or two levels in (bundles change inside, not at the top).
pub fn modified_stamp(path: &Path) -> u64 {
    fn mtime(p: &Path) -> u64 {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs())
    }
    let mut newest = mtime(path);
    if path.is_dir() {
        for e in std::fs::read_dir(path).into_iter().flatten().flatten() {
            newest = newest.max(mtime(&e.path()));
            if e.path().is_dir() {
                for e2 in std::fs::read_dir(e.path()).into_iter().flatten().flatten() {
                    newest = newest.max(mtime(&e2.path()));
                }
            }
        }
    }
    newest
}

/// Describes one plugin file using the host binary, in a child process.
pub fn scan_file(
    host: &Path,
    format: PluginFormat,
    path: &Path,
    timeout: Duration,
) -> Result<Vec<PluginInfo>, String> {
    let mut child = Command::new(host)
        .arg("scan")
        .arg(format.as_str())
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't start the plugin host: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped");
    let mut stderr = child.stderr.take().expect("piped");
    // Read on threads so a chatty plugin can't fill the pipe and stall.
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("took longer than {}s to load", timeout.as_secs()));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    if !status.success() {
        let last = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        return Err(if last.is_empty() {
            format!("crashed while loading ({status})")
        } else {
            format!("failed to load: {last}")
        });
    }
    // The last line is the result; plugins may print before it.
    let line = out
        .lines()
        .rev()
        .find(|l| l.starts_with('['))
        .unwrap_or("[]");
    serde_json::from_str(line).map_err(|e| format!("unreadable scan result: {e}"))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheEntry {
    pub format: Option<PluginFormat>,
    pub stamp: u64,
    pub plugins: Vec<PluginInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Scan results by file path.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanCache {
    pub files: BTreeMap<PathBuf, CacheEntry>,
}

/// A file that couldn't be scanned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanFailure {
    pub path: PathBuf,
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReport {
    pub plugins: Vec<PluginInfo>,
    pub failures: Vec<ScanFailure>,
}

impl ScanCache {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(self).expect("serializable"))
    }

    /// Everything the cache knows, without scanning.
    pub fn report(&self) -> ScanReport {
        let mut report = ScanReport::default();
        for (path, e) in &self.files {
            report.plugins.extend(e.plugins.iter().cloned());
            if let Some(error) = &e.error {
                report.failures.push(ScanFailure {
                    path: path.clone(),
                    error: error.clone(),
                });
            }
        }
        report.plugins.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.format.cmp(&b.format))
        });
        report
    }

    /// Scans new and changed files in `dirs` (all formats), forgets files
    /// that are gone, and returns everything known. `progress` is called
    /// with each file about to be opened. `force` rescans everything.
    pub fn refresh(
        &mut self,
        host: &Path,
        dirs: &[(PluginFormat, Vec<PathBuf>)],
        force: bool,
        progress: &(dyn Fn(&Path) + Sync),
    ) -> ScanReport {
        let mut found: Vec<(PluginFormat, PathBuf, u64)> = Vec::new();
        for (format, dirs) in dirs {
            for path in find_plugin_files(*format, dirs) {
                let stamp = modified_stamp(&path);
                found.push((*format, path, stamp));
            }
        }
        self.files
            .retain(|path, _| found.iter().any(|(_, p, _)| p == path));
        let todo: Vec<_> = found
            .into_iter()
            .filter(|(format, path, stamp)| {
                force
                    || self
                        .files
                        .get(path)
                        .is_none_or(|e| e.stamp != *stamp || e.format != Some(*format))
            })
            .collect();

        // A few at a time: plugin loading is mostly disk and dynamic linking.
        let workers = std::thread::available_parallelism()
            .map_or(2, |n| n.get())
            .clamp(1, 4);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((format, path, stamp)) = todo.get(i) else {
                        break;
                    };
                    progress(path);
                    let result = scan_file(host, *format, path, SCAN_TIMEOUT);
                    results.lock().unwrap_or_else(|e| e.into_inner()).push((
                        *format,
                        path.clone(),
                        *stamp,
                        result,
                    ));
                });
            }
        });
        for (format, path, stamp, result) in results.into_inner().unwrap_or_else(|e| e.into_inner())
        {
            let entry = match result {
                Ok(mut plugins) => {
                    for p in &mut plugins {
                        p.path = path.clone();
                    }
                    CacheEntry {
                        format: Some(format),
                        stamp,
                        plugins,
                        error: None,
                    }
                }
                Err(error) => CacheEntry {
                    format: Some(format),
                    stamp,
                    plugins: Vec::new(),
                    error: Some(error),
                },
            };
            self.files.insert(path, entry);
        }
        self.report()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_files_and_bundles_but_not_inside_bundles() {
        let root = std::env::temp_dir().join(format!("cdaw-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Vendor/Synth.vst3/Contents/x86_64-linux")).unwrap();
        std::fs::write(
            root.join("Vendor/Synth.vst3/Contents/x86_64-linux/Synth.so"),
            b"",
        )
        .unwrap();
        std::fs::write(root.join("Gain.vst3"), b"").unwrap();
        std::fs::write(root.join("readme.txt"), b"").unwrap();
        std::fs::write(root.join("Thing.clap"), b"").unwrap();
        let vst3 = find_plugin_files(PluginFormat::Vst3, std::slice::from_ref(&root));
        assert_eq!(
            vst3,
            vec![root.join("Gain.vst3"), root.join("Vendor/Synth.vst3")]
        );
        let clap = find_plugin_files(PluginFormat::Clap, std::slice::from_ref(&root));
        assert_eq!(clap, vec![root.join("Thing.clap")]);
        assert!(modified_stamp(&root.join("Vendor/Synth.vst3")) > 0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn standard_dirs_include_env_paths() {
        let dirs = standard_dirs(PluginFormat::Clap);
        assert!(!dirs.is_empty());
    }
}
