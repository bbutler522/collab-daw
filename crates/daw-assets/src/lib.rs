//! Audio assets on this machine, and moving them to and from collaborators.
//!
//! Every audio file in a project is identified by the SHA-256 of its bytes.
//! This crate keeps a content-addressed cache of those files on disk and
//! talks to the sync server's asset endpoints:
//!
//! * [`AssetCache`] stores each file once under its hash. Importing a file
//!   copies it in, so the project no longer depends on where the original
//!   lives and no local paths end up in the shared document.
//! * [`AssetClient`] uploads cached files and downloads missing ones. The
//!   server answers with where to send the bytes (itself, or a presigned
//!   object-storage URL), so the same client works with both backends.
//!
//! Nothing is trusted on the way in: every download and every copy is
//! hashed as it streams, and only lands under its name if the hash matches.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum AssetError {
    #[error("{0} is not a SHA-256 asset id")]
    BadId(String),
    #[error("the bytes hash to {actual}, not {expected}")]
    HashMismatch { expected: String, actual: String },
    #[error("asset {0} is not in the local cache")]
    NotCached(String),
    #[error("asset {0} is not on the server")]
    NotOnServer(String),
    #[error("the server refused the request ({status}): {body}")]
    Server { status: u16, body: String },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Http(#[from] ureq::Error),
}

pub type Result<T> = std::result::Result<T, AssetError>;

/// Checks that `id` is a lowercase hex SHA-256. Ids become file names, so
/// this also keeps paths inside the cache.
pub fn check_id(id: &str) -> Result<()> {
    let ok = id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if ok {
        Ok(())
    } else {
        Err(AssetError::BadId(id.to_owned()))
    }
}

/// Copies `reader` into `writer`, returning the hex SHA-256 of what passed.
fn copy_hashing(reader: &mut impl Read, writer: &mut impl Write) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n])?;
    }
    writer.flush()?;
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Keeps only a short, safe file extension (it helps the decoder pick a
/// format), or none.
fn clean_extension(name: &str) -> Option<String> {
    let ext = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
    (!ext.is_empty() && ext.len() <= 8 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(ext)
}

/// A folder of audio files named by their SHA-256:
/// `<root>/<first two hex chars>/<sha256>[.<ext>]`.
#[derive(Debug, Clone)]
pub struct AssetCache {
    root: PathBuf,
}

impl AssetCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn shard(&self, id: &str) -> PathBuf {
        self.root.join(&id[..2])
    }

    fn entry_path(&self, id: &str, original_name: &str) -> PathBuf {
        let file = match clean_extension(original_name) {
            Some(ext) => format!("{id}.{ext}"),
            None => id.to_owned(),
        };
        self.shard(id).join(file)
    }

    /// The cached file for `id`, if there is one.
    pub fn find(&self, id: &str) -> Result<Option<PathBuf>> {
        check_id(id)?;
        let dir = match fs::read_dir(self.shard(id)) {
            Ok(dir) => dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        for entry in dir {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let stem = name.split('.').next().unwrap_or_default();
            if stem == id && !name.ends_with(".part") && entry.file_type()?.is_file() {
                return Ok(Some(entry.path()));
            }
        }
        Ok(None)
    }

    pub fn require(&self, id: &str) -> Result<PathBuf> {
        self.find(id)?
            .ok_or_else(|| AssetError::NotCached(id.to_owned()))
    }

    /// Streams `reader` into the cache. The entry appears only if the bytes
    /// hash to `expected` (or, with `None`, under whatever they hash to).
    /// Returns the id and the cached path.
    pub fn insert_from(
        &self,
        reader: &mut impl Read,
        expected: Option<&str>,
        original_name: &str,
    ) -> Result<(String, PathBuf)> {
        if let Some(id) = expected {
            check_id(id)?;
        }
        fs::create_dir_all(&self.root)?;
        let tmp = self.root.join(format!(
            "incoming-{}-{}.part",
            std::process::id(),
            unique_suffix()
        ));
        let result = (|| {
            let mut out = io::BufWriter::new(File::create(&tmp)?);
            let actual = copy_hashing(reader, &mut out)?;
            out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
            if let Some(expected) = expected {
                if actual != expected {
                    return Err(AssetError::HashMismatch {
                        expected: expected.to_owned(),
                        actual,
                    });
                }
            }
            if let Some(existing) = self.find(&actual)? {
                return Ok((actual, existing));
            }
            fs::create_dir_all(self.shard(&actual))?;
            let dest = self.entry_path(&actual, original_name);
            fs::rename(&tmp, &dest)?;
            Ok((actual, dest))
        })();
        let _ = fs::remove_file(&tmp);
        result
    }

    /// Copies a local file into the cache. Re-importing the same bytes
    /// leaves the existing entry in place.
    pub fn import_file(&self, path: &Path) -> Result<(String, PathBuf)> {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut file = File::open(path)?;
        self.insert_from(&mut file, None, &name)
    }
}

fn unique_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or_default();
    nanos ^ COUNTER.fetch_add(1, Ordering::Relaxed).rotate_left(48)
}

/// What the server says about an upload.
#[derive(Debug, Deserialize)]
struct UploadTarget {
    exists: bool,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    /// Object storage: POST here once the PUT is done, so the server checks
    /// the upload in.
    #[serde(default)]
    complete: Option<String>,
}

/// Whether an upload sent bytes or found the asset already stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uploaded {
    Sent,
    AlreadyStored,
}

/// Talks to a sync server's asset endpoints for one project.
#[derive(Clone)]
pub struct AssetClient {
    agent: ureq::Agent,
    /// The project's asset base, e.g. `http://localhost:1234/projects/<id>`
    /// (no trailing slash); requests go to `<base>/assets/<sha256>`.
    base: String,
    token: Option<String>,
}

impl AssetClient {
    /// `base` is the project's asset base URL; a `ws://`/`wss://` URL is
    /// accepted and converted. `token` is the signed-in user's access token.
    pub fn new(base: &str, token: Option<String>) -> Self {
        let base = base.trim_end_matches('/');
        let base = if let Some(rest) = base.strip_prefix("ws://") {
            format!("http://{rest}")
        } else if let Some(rest) = base.strip_prefix("wss://") {
            format!("https://{rest}")
        } else {
            base.to_owned()
        };
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            // Large files on slow links: no overall timeout, but give up on
            // a stalled connection.
            .timeout_recv_body(Some(Duration::from_secs(60)))
            .timeout_send_body(Some(Duration::from_secs(60)))
            .build()
            .into();
        Self {
            agent,
            base,
            token: token.filter(|t| !t.is_empty()),
        }
    }

    fn url(&self, path_or_url: &str) -> String {
        if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
            path_or_url.to_owned()
        } else {
            format!("{}{}", self.base, path_or_url)
        }
    }

    fn auth(&self) -> Option<String> {
        self.token.as_ref().map(|t| format!("Bearer {t}"))
    }

    fn check(
        mut response: ureq::http::Response<ureq::Body>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(response);
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(4096)
            .read_to_string()
            .unwrap_or_default();
        Err(AssetError::Server { status, body })
    }

    /// Uploads a cached asset unless the server already has it.
    pub fn upload(&self, cache: &AssetCache, id: &str) -> Result<Uploaded> {
        let path = cache.require(id)?;
        let size = fs::metadata(&path)?.len();

        let mut req = self.agent.post(self.url(&format!("/assets/{id}/upload")));
        if let Some(auth) = self.auth() {
            req = req.header("authorization", auth);
        }
        let mut response = Self::check(req.send_json(serde_json::json!({ "size": size }))?)?;
        let target: UploadTarget = response.body_mut().read_json()?;
        if target.exists {
            return Ok(Uploaded::AlreadyStored);
        }
        let url = target.url.ok_or_else(|| AssetError::Server {
            status: 200,
            body: "upload target has no url".into(),
        })?;
        let same_server = !url.starts_with("http://") && !url.starts_with("https://");
        let mut put = self.agent.put(self.url(&url));
        for (k, v) in &target.headers {
            put = put.header(k.as_str(), v.as_str());
        }
        // Our token goes to our server only, never to a storage provider.
        if same_server {
            if let Some(auth) = self.auth() {
                put = put.header("authorization", auth);
            }
        }
        Self::check(put.send(File::open(&path)?)?)?;
        if let Some(complete) = target.complete {
            let mut req = self.agent.post(self.url(&complete));
            if let Some(auth) = self.auth() {
                req = req.header("authorization", auth);
            }
            Self::check(req.send_empty()?)?;
        }
        Ok(Uploaded::Sent)
    }

    /// Downloads `id` into the cache if it isn't there yet, verifying the
    /// hash. Returns the cached path.
    pub fn download(&self, cache: &AssetCache, id: &str, original_name: &str) -> Result<PathBuf> {
        if let Some(path) = cache.find(id)? {
            return Ok(path);
        }
        let mut req = self.agent.get(self.url(&format!("/assets/{id}")));
        if let Some(auth) = self.auth() {
            // Stripped by ureq if the server redirects to object storage.
            req = req.header("authorization", auth);
        }
        let response = req.call()?;
        if response.status().as_u16() == 404 {
            return Err(AssetError::NotOnServer(id.to_owned()));
        }
        let response = Self::check(response)?;
        let mut reader = response.into_body().into_reader();
        let (_, path) = cache.insert_from(&mut reader, Some(id), original_name)?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests;
