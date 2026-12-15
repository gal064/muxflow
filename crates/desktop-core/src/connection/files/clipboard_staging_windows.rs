use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde_json::{Value, json};
use uuid::Uuid;

use super::local_staging::{LocalOwnedDirectory, clipboard_cache_path, lock_file};

const MAX_PNG_BYTES: usize = 25 * 1024 * 1024;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub(super) fn stage_clipboard_png(png_bytes: &[u8]) -> Result<Value, String> {
    if png_bytes.len() > MAX_PNG_BYTES {
        return Err("clipboard PNG exceeds the 25 MiB encoded-image limit".into());
    }
    if png_bytes.len() < PNG_SIGNATURE.len() || &png_bytes[..PNG_SIGNATURE.len()] != PNG_SIGNATURE {
        return Err("clipboard image does not have a valid PNG signature".into());
    }
    let home = std::env::var_os("USERPROFILE").ok_or("USERPROFILE is unavailable")?;
    let home = PathBuf::from(home);
    let directory = clipboard_cache_path(&home);
    let staging = LocalOwnedDirectory::open_clipboard_cache(&home)?;
    let id = Uuid::new_v4();
    let name = format!("{id}.png");
    let path = directory.join(&name);
    let mut file = staging.create_private(std::ffi::OsStr::new(&name))?;
    use std::io::Write;
    file.write_all(png_bytes)
        .map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())?;
    Ok(json!({
        "path": path,
        "name": format!("clipboard-{id}.png"),
        "sizeBytes": png_bytes.len().to_string(),
        "blake3": blake3::hash(png_bytes).to_hex().to_string(),
    }))
}

pub(super) fn lock_owned_source(path: &Path, file: File) -> Result<Option<Arc<File>>, String> {
    let Some(home) = std::env::var_os("USERPROFILE") else {
        return Ok(None);
    };
    if path.parent() != Some(clipboard_cache_path(&PathBuf::from(home)).as_path()) {
        return Ok(None);
    }
    lock_file(&file, 0)?;
    Ok(Some(Arc::new(file)))
}
