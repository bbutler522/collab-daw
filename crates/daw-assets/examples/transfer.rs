//! Moves audio through a sync server by hand, for checking a deployment:
//!
//! ```sh
//! cargo run -p daw-assets --example transfer -- upload ws://localhost:1234/projects/<id> song.wav
//! cargo run -p daw-assets --example transfer -- download ws://localhost:1234/projects/<id> <sha256> out-dir
//! ```
//!
//! Set `COLLAB_TOKEN` to a project member's Supabase access token.

use daw_assets::{AssetCache, AssetClient};
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let token = std::env::var("COLLAB_TOKEN").ok();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["upload", server, file] => {
            let cache = AssetCache::new(std::env::temp_dir().join("daw-assets-transfer"));
            let (id, _) = cache.import_file(Path::new(file))?;
            let result = AssetClient::new(server, token).upload(&cache, &id)?;
            println!("{id} {result:?}");
        }
        ["download", server, id, dir] => {
            let path =
                AssetClient::new(server, token).download(&AssetCache::new(dir), id, "download")?;
            println!("{}", path.display());
        }
        _ => eprintln!("usage: transfer upload <server> <file> | download <server> <sha256> <dir>"),
    }
    Ok(())
}
