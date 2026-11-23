use std::{
    ffi::{OsStr, OsString},
    fs::File,
    path::Path,
};

pub(super) fn first_free_name(
    requested: &OsStr,
    name_max: usize,
    mut taken: impl FnMut(&OsStr) -> Result<bool, String>,
) -> Result<OsString, String> {
    if !taken(requested)? {
        return Ok(requested.to_os_string());
    }
    for index in 1..=10_000 {
        let candidate = renamed_name(requested, index, name_max)?;
        if !taken(&candidate)? {
            return Ok(candidate);
        }
    }
    Err("could not choose a non-colliding destination name".into())
}

pub(super) fn suggest_non_colliding_name(
    directory: &Path,
    requested: &OsStr,
    reserved: impl Fn(&Path) -> bool,
) -> Result<OsString, String> {
    let text = requested.to_string_lossy();
    if text.is_empty() || text.contains('/') || text.contains('\\') || text == "." || text == ".." {
        return Err("download name must be a single path component".into());
    }
    let name_max = 255;
    if text.encode_utf16().count() > name_max {
        return Err("destination basename exceeds filesystem NAME_MAX".into());
    }
    first_free_name(requested, name_max, |candidate| {
        let path = directory.join(candidate);
        if reserved(&path) {
            return Ok(true);
        }
        match std::fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(format!(
                "could not inspect the Downloads directory: {error}"
            )),
        }
    })
}

pub(super) fn directory_name_max(_directory: &File) -> Result<usize, String> {
    Ok(255)
}

fn renamed_name(requested: &OsStr, index: usize, name_max: usize) -> Result<OsString, String> {
    let path = Path::new(requested);
    let stem = path.file_stem().unwrap_or(requested).to_string_lossy();
    let extension = path.extension().map(|value| value.to_string_lossy());
    let suffix = format!(" ({index})");
    let extension_len = extension
        .as_ref()
        .map_or(0, |value| value.encode_utf16().count() + 1);
    let suffix_len = suffix.encode_utf16().count();
    if suffix_len + extension_len >= name_max {
        return Err("filesystem NAME_MAX is too small for collision suffix".into());
    }
    let budget = name_max - suffix_len - extension_len;
    let stem = stem.chars().take(budget).collect::<String>();
    if stem.is_empty() {
        return Err("destination basename cannot fit collision suffix".into());
    }
    let mut value = format!("{stem}{suffix}");
    if let Some(extension) = extension {
        value.push('.');
        value.push_str(&extension);
    }
    Ok(OsString::from(value))
}
