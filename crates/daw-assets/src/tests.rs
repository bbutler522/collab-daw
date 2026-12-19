use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("daw-assets-{name}-{}", unique_suffix()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sha(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

#[test]
fn import_copies_once_under_the_hash() {
    let dir = temp_dir("import");
    let src = dir.join("Kick Drum.WAV");
    fs::write(&src, b"RIFF fake audio").unwrap();
    let cache = AssetCache::new(dir.join("cache"));

    let (id, path) = cache.import_file(&src).unwrap();
    assert_eq!(id, sha(b"RIFF fake audio"));
    assert_eq!(path, cache.root().join(&id[..2]).join(format!("{id}.wav")));
    assert_eq!(fs::read(&path).unwrap(), b"RIFF fake audio");

    // The original can move or change; the cache keeps the imported bytes.
    fs::write(&src, b"something else").unwrap();
    assert_eq!(cache.require(&id).unwrap(), path);
    assert_eq!(fs::read(&path).unwrap(), b"RIFF fake audio");

    // Importing identical bytes again reuses the entry.
    let again = dir.join("copy.flac");
    fs::write(&again, b"RIFF fake audio").unwrap();
    assert_eq!(cache.import_file(&again).unwrap(), (id, path));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn insert_rejects_wrong_bytes_and_leaves_nothing_behind() {
    let dir = temp_dir("mismatch");
    let cache = AssetCache::new(&dir);
    let expected = sha(b"the real thing");
    let err = cache
        .insert_from(&mut &b"an impostor"[..], Some(&expected), "x.wav")
        .unwrap_err();
    assert!(matches!(err, AssetError::HashMismatch { .. }));
    assert!(cache.find(&expected).unwrap().is_none());
    let leftovers: Vec<_> = fs::read_dir(&dir).unwrap().collect();
    assert!(leftovers.is_empty(), "temp file left behind: {leftovers:?}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ids_are_validated() {
    let cache = AssetCache::new(temp_dir("ids"));
    for bad in [
        "",
        "../../etc/passwd",
        &"A".repeat(64),
        &"g".repeat(64),
        &"a".repeat(63),
    ] {
        assert!(
            matches!(cache.find(bad), Err(AssetError::BadId(_))),
            "{bad}"
        );
    }
    assert!(cache.find(&"a".repeat(64)).unwrap().is_none());
}

#[test]
fn odd_extensions_are_dropped() {
    assert_eq!(clean_extension("a.WAV").as_deref(), Some("wav"));
    assert_eq!(clean_extension("noext"), None);
    assert_eq!(clean_extension("weird.w/a"), None);
    assert_eq!(clean_extension("long.abcdefghij"), None);
}

/// A tiny stand-in for the sync server's filesystem asset endpoints.
struct FakeServer {
    url: String,
    store: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    auth_seen: Arc<Mutex<Vec<Option<String>>>>,
}

fn fake_server() -> FakeServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // A project-scoped base, as the app passes it.
    let url = format!("ws://{}/projects/p1", listener.local_addr().unwrap());
    let store: Arc<Mutex<BTreeMap<String, Vec<u8>>>> = Default::default();
    let auth_seen: Arc<Mutex<Vec<Option<String>>>> = Default::default();
    let (store2, auth2) = (store.clone(), auth_seen.clone());
    // Uploads land here until the client completes them, like object storage.
    let staged: Arc<Mutex<BTreeMap<String, Vec<u8>>>> = Default::default();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut parts = line.split_whitespace();
            let (method, path) = (
                parts.next().unwrap().to_owned(),
                parts.next().unwrap().to_owned(),
            );
            let mut len = 0usize;
            let mut auth = None;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                let (k, v) = h.split_once(':').unwrap();
                match k.to_ascii_lowercase().as_str() {
                    "content-length" => len = v.trim().parse().unwrap(),
                    "authorization" => auth = Some(v.trim().to_owned()),
                    _ => {}
                }
            }
            auth2.lock().unwrap().push(auth);
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let Some(rest) = path.strip_prefix("/projects/p1/assets/") else {
                write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                )
                .unwrap();
                continue;
            };
            let (id, action) = rest.split_once('/').unwrap_or((rest, ""));
            let id = id.to_owned();
            let (status, out): (&str, Vec<u8>) = match (method.as_str(), action) {
                ("POST", "upload") if store2.lock().unwrap().contains_key(&id) => {
                    ("200 OK", br#"{"exists":true}"#.to_vec())
                }
                ("POST", "upload") => (
                    "200 OK",
                    format!(
                        r#"{{"exists":false,"url":"/assets/{id}","method":"PUT","headers":{{}},"complete":"/assets/{id}/complete"}}"#
                    )
                    .into_bytes(),
                ),
                ("PUT", "") => {
                    staged.lock().unwrap().insert(id, body);
                    ("200 OK", b"{}".to_vec())
                }
                ("POST", "complete") => match staged.lock().unwrap().remove(&id) {
                    Some(b) => {
                        store2.lock().unwrap().insert(id, b);
                        ("200 OK", b"{}".to_vec())
                    }
                    None => ("409 Conflict", b"{}".to_vec()),
                },
                ("GET", "") => match store2.lock().unwrap().get(&id) {
                    Some(b) => ("200 OK", b.clone()),
                    None => ("404 Not Found", b"{}".to_vec()),
                },
                _ => ("405 Method Not Allowed", vec![]),
            };
            write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                out.len()
            )
            .unwrap();
            stream.write_all(&out).unwrap();
        }
    });
    FakeServer {
        url,
        store,
        auth_seen,
    }
}

#[test]
fn uploads_then_another_machine_downloads() {
    let server = fake_server();
    let dir = temp_dir("roundtrip");
    let mine = AssetCache::new(dir.join("mine"));
    let theirs = AssetCache::new(dir.join("theirs"));
    let bytes: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let src = dir.join("take.flac");
    fs::write(&src, &bytes).unwrap();
    let (id, _) = mine.import_file(&src).unwrap();

    let client = AssetClient::new(&server.url, Some("tok".into()));
    assert_eq!(client.upload(&mine, &id).unwrap(), Uploaded::Sent);
    assert_eq!(client.upload(&mine, &id).unwrap(), Uploaded::AlreadyStored);
    assert_eq!(server.store.lock().unwrap()[&id], bytes);

    let path = client.download(&theirs, &id, "take.flac").unwrap();
    assert!(path.to_string_lossy().ends_with(&format!("{id}.flac")));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(server
        .auth_seen
        .lock()
        .unwrap()
        .iter()
        .all(|a| a.as_deref() == Some("Bearer tok")));

    // Missing on the server is its own error.
    let missing = sha(b"nobody uploaded this");
    assert!(matches!(
        client.download(&theirs, &missing, "x.wav"),
        Err(AssetError::NotOnServer(_))
    ));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn download_rejects_tampered_bytes() {
    let server = fake_server();
    let id = sha(b"original");
    server
        .store
        .lock()
        .unwrap()
        .insert(id.clone(), b"tampered".to_vec());
    let cache = AssetCache::new(temp_dir("tamper"));
    let client = AssetClient::new(&server.url, None);
    assert!(matches!(
        client.download(&cache, &id, "a.wav"),
        Err(AssetError::HashMismatch { .. })
    ));
    assert!(cache.find(&id).unwrap().is_none());
}
