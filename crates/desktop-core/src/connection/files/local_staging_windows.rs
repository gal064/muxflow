use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

use super::identity_component;

pub(super) struct LocalOwnedDirectory {
    file: File,
    path: PathBuf,
    identity: (u64, u64),
}

pub(super) struct EntryMetadata {
    pub(super) regular: bool,
    pub(super) symlink: bool,
    pub(super) uid: u32,
    pub(super) device: u64,
    pub(super) inode: u64,
}

impl LocalOwnedDirectory {
    #[cfg(test)]
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        Self::open_path(path, "staging directory")
    }

    pub(super) fn open_clipboard_cache(home: &Path) -> Result<Self, String> {
        if !home.is_absolute() {
            return Err("HOME must be absolute".into());
        }
        let path = clipboard_cache_path(home);
        fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        Self::open_path(&path, "clipboard staging directory")
    }

    fn open_path(path: &Path, label: &str) -> Result<Self, String> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| format!("could not open {label}: {error}"))?;
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_dir() {
            return Err(format!("{label} is not a directory"));
        }
        Ok(Self {
            file,
            path: path.to_owned(),
            identity: (
                identity_component(metadata.len(), "directory size").unwrap_or_default(),
                identity_component(
                    metadata
                        .modified()
                        .ok()
                        .and_then(|time| time.elapsed().ok())
                        .map(|age| age.as_nanos() as u64)
                        .unwrap_or_default(),
                    "directory timestamp",
                )
                .unwrap_or_default(),
            ),
        })
    }

    pub(super) fn current_namespace_matches(&self) -> bool {
        fs::symlink_metadata(&self.path).is_ok_and(|metadata| metadata.is_dir())
    }

    pub(super) fn create_private(&self, name: &OsStr) -> Result<File, String> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join(name))
            .map_err(|error| error.to_string())
    }

    pub(super) fn open_readonly(&self, name: &OsStr) -> Result<File, String> {
        File::open(self.path.join(name)).map_err(|error| error.to_string())
    }

    pub(super) fn entries(&self) -> Result<Vec<(OsString, EntryMetadata)>, String> {
        let mut result = Vec::new();
        for entry in fs::read_dir(&self.path).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(|error| error.to_string())?;
            let file_type = metadata.file_type();
            result.push((
                entry.file_name(),
                EntryMetadata {
                    regular: file_type.is_file(),
                    symlink: file_type.is_symlink(),
                    uid: 0,
                    device: metadata.len(),
                    inode: metadata
                        .modified()
                        .ok()
                        .and_then(|time| time.elapsed().ok())
                        .map(|age| age.as_nanos() as u64)
                        .unwrap_or_default(),
                },
            ));
        }
        Ok(result)
    }

    pub(super) fn unlink(&self, name: &OsStr) -> Result<(), String> {
        fs::remove_file(self.path.join(name)).map_err(|error| error.to_string())
    }

    pub(super) fn quarantine_and_delete(
        &self,
        name: &OsStr,
        _expected_device: u64,
        _expected_inode: u64,
    ) -> Result<bool, String> {
        let quarantine = OsString::from(format!(
            ".muxflow-quarantine-{}.partial",
            uuid::Uuid::new_v4()
        ));
        let source = self.path.join(name);
        let target = self.path.join(&quarantine);
        fs::rename(&source, &target).map_err(|error| error.to_string())?;
        fs::remove_file(target).map_err(|error| error.to_string())?;
        Ok(true)
    }
}

pub(super) fn clipboard_cache_path(home: &Path) -> PathBuf {
    home.join("AppData/Local/Muxflow/clipboard")
}

pub(super) fn lock_file(_file: &File, _operation: i32) -> Result<(), String> {
    Ok(())
}

pub(super) fn try_lock_file_exclusive(_file: &File) -> Result<bool, String> {
    Ok(true)
}

pub(super) fn directory_entry_names(directory: &File) -> Result<Vec<OsString>, String> {
    let _ = directory;
    Err("directory enumeration by handle is unavailable on Windows".into())
}
