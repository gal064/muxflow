use std::{
    ffi::{OsStr, OsString, c_void},
    fs::{self, File, OpenOptions},
    io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Component, Path, PathBuf},
    ptr,
};

const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const FILE_SHARE_DELETE: u32 = 0x0000_0004;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
const ERROR_LOCK_VIOLATION: i32 = 33;
const REPLACEFILE_IGNORE_MERGE_ERRORS: u32 = 0x0000_0002;

#[repr(C)]
#[derive(Clone, Copy)]
struct FileTime {
    low: u32,
    high: u32,
}

#[repr(C)]
struct ByHandleFileInformation {
    file_attributes: u32,
    creation_time: FileTime,
    last_access_time: FileTime,
    last_write_time: FileTime,
    volume_serial_number: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: *mut c_void,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        file_name: *const u16,
        desired_access: u32,
        share_mode: u32,
        security_attributes: *mut c_void,
        creation_disposition: u32,
        flags_and_attributes: u32,
        template_file: *mut c_void,
    ) -> *mut c_void;
    fn GetFileInformationByHandle(file: *mut c_void, info: *mut ByHandleFileInformation) -> i32;
    fn GetDiskFreeSpaceExW(
        directory_name: *const u16,
        free_bytes_available_to_caller: *mut u64,
        total_number_of_bytes: *mut u64,
        total_number_of_free_bytes: *mut u64,
    ) -> i32;
    fn LockFileEx(
        file: *mut c_void,
        flags: u32,
        reserved: u32,
        number_of_bytes_to_lock_low: u32,
        number_of_bytes_to_lock_high: u32,
        overlapped: *mut Overlapped,
    ) -> i32;
    fn MoveFileExW(existing_file_name: *const u16, new_file_name: *const u16, flags: u32) -> i32;
    fn ReplaceFileW(
        replaced_file_name: *const u16,
        replacement_file_name: *const u16,
        backup_file_name: *const u16,
        replace_flags: u32,
        exclude: *mut c_void,
        reserved: *mut c_void,
    ) -> i32;
    fn CloseHandle(object: *mut c_void) -> i32;
}

struct RawHandleGuard(*mut c_void);

impl Drop for RawHandleGuard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WinFileInfo {
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) regular: bool,
    pub(super) dir: bool,
    pub(super) reparse: bool,
}

fn inspect_raw_handle(handle: *mut c_void) -> io::Result<WinFileInfo> {
    let mut info: ByHandleFileInformation = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(handle, &raw mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let reparse = (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    let dir = (info.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 && !reparse;
    let regular =
        (info.file_attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)) == 0;
    Ok(WinFileInfo {
        device: u64::from(info.volume_serial_number),
        inode: (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low),
        regular,
        dir,
        reparse,
    })
}

/// Opens `path` with zero access rights and `FILE_FLAG_OPEN_REPARSE_POINT` so
/// symlinks/junctions are never traversed, then reads its real NTFS
/// `(volume_serial, file_index)` identity and attributes.
pub(super) fn inspect_path_nofollow(path: &Path) -> io::Result<WinFileInfo> {
    let wide = wide_null(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _guard = RawHandleGuard(handle);
    inspect_raw_handle(handle)
}

pub(super) fn free_space_available(directory: &Path) -> io::Result<u64> {
    let wide = wide_null(directory);
    let mut available: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &raw mut available,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(available)
    }
}

/// Atomically renames `source` to `destination` without replacing an existing
/// target (`MoveFileExW` with flags = 0).
pub(super) fn move_file_noreplace(source: &Path, destination: &Path) -> io::Result<()> {
    let src = wide_null(source);
    let dst = wide_null(destination);
    let ok = unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), 0) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Atomically replaces `destination` with `replacement` using `ReplaceFileW`,
/// avoiding an unlink-before-rename data-loss window.
pub(super) fn replace_file_atomic(destination: &Path, replacement: &Path) -> io::Result<()> {
    let dst = wide_null(destination);
    let src = wide_null(replacement);
    let ok = unsafe {
        ReplaceFileW(
            dst.as_ptr(),
            src.as_ptr(),
            ptr::null(),
            REPLACEFILE_IGNORE_MERGE_ERRORS,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn validate_leaf(name: &OsStr) -> Result<(), String> {
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => {
            let text = name.to_string_lossy();
            if text.contains(':') {
                return Err("filename must not contain drive or stream separators".into());
            }
            Ok(())
        }
        _ => Err("filename must be a single path component".into()),
    }
}

pub(super) struct LocalOwnedDirectory {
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

    pub(super) fn open_existing(path: &Path) -> Result<Self, String> {
        Self::open_path(path, "directory")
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
        let info = inspect_path_nofollow(path)
            .map_err(|error| format!("could not open {label}: {error}"))?;
        if info.reparse {
            return Err(format!("{label} must not be a symlink or reparse point"));
        }
        if !info.dir {
            return Err(format!("{label} is not a directory"));
        }
        Ok(Self {
            path: path.to_owned(),
            identity: (info.device, info.inode),
        })
    }

    pub(super) fn current_namespace_matches(&self) -> bool {
        inspect_path_nofollow(&self.path).is_ok_and(|info| {
            !info.reparse && info.dir && (info.device, info.inode) == self.identity
        })
    }

    pub(super) fn create_private(&self, name: &OsStr) -> Result<File, String> {
        validate_leaf(name)?;
        if !self.current_namespace_matches() {
            return Err("staging directory changed on disk".into());
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path.join(name))
            .map_err(|error| error.to_string())
    }

    pub(super) fn open_readonly(&self, name: &OsStr) -> Result<File, String> {
        validate_leaf(name)?;
        if !self.current_namespace_matches() {
            return Err("staging directory changed on disk".into());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.path.join(name))
            .map_err(|error| error.to_string())?;
        let info = inspect_raw_handle(file.as_raw_handle()).map_err(|error| error.to_string())?;
        if info.reparse || !info.regular {
            return Err("staging entry is not a regular file".into());
        }
        Ok(file)
    }

    pub(super) fn entries(&self) -> Result<Vec<(OsString, EntryMetadata)>, String> {
        let mut result = Vec::new();
        for entry in fs::read_dir(&self.path).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let info = match inspect_path_nofollow(&entry.path()) {
                Ok(info) => info,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.to_string()),
            };
            result.push((
                entry.file_name(),
                EntryMetadata {
                    regular: info.regular,
                    symlink: info.reparse,
                    uid: 0,
                    device: info.device,
                    inode: info.inode,
                },
            ));
        }
        Ok(result)
    }

    pub(super) fn unlink(&self, name: &OsStr) -> Result<(), String> {
        validate_leaf(name)?;
        if !self.current_namespace_matches() {
            return Err("staging directory changed on disk".into());
        }
        fs::remove_file(self.path.join(name)).map_err(|error| error.to_string())
    }

    pub(super) fn quarantine_and_delete(
        &self,
        name: &OsStr,
        expected_device: u64,
        expected_inode: u64,
    ) -> Result<bool, String> {
        validate_leaf(name)?;
        if !self.current_namespace_matches() {
            return Ok(false);
        }
        let source = self.path.join(name);
        let info = match inspect_path_nofollow(&source) {
            Ok(info) => info,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.to_string()),
        };
        if info.reparse
            || !info.regular
            || (info.device, info.inode) != (expected_device, expected_inode)
        {
            return Ok(false);
        }
        let quarantine = OsString::from(format!(
            ".muxflow-quarantine-{}.partial",
            uuid::Uuid::new_v4()
        ));
        let target = self.path.join(&quarantine);
        match move_file_noreplace(&source, &target) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.to_string()),
        }
        let moved = inspect_path_nofollow(&target).map_err(|error| error.to_string())?;
        if moved.reparse
            || !moved.regular
            || (moved.device, moved.inode) != (expected_device, expected_inode)
        {
            let _ = move_file_noreplace(&target, &source);
            return Err("quarantined file identity changed; refusing delete".into());
        }
        fs::remove_file(target).map_err(|error| error.to_string())?;
        Ok(true)
    }
}

pub(super) fn clipboard_cache_path(home: &Path) -> PathBuf {
    home.join("AppData/Local/Muxflow/clipboard")
}

pub(super) fn lock_file(file: &File, operation: i32) -> Result<(), String> {
    let flags = if operation == 0 {
        0
    } else {
        LOCKFILE_EXCLUSIVE_LOCK
    };
    let mut overlapped: Overlapped = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            flags,
            0,
            u32::MAX,
            u32::MAX,
            &raw mut overlapped,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}

pub(super) fn try_lock_file_exclusive(file: &File) -> Result<bool, String> {
    let mut overlapped: Overlapped = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            u32::MAX,
            u32::MAX,
            &raw mut overlapped,
        )
    };
    if ok != 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION) {
        Ok(false)
    } else {
        Err(error.to_string())
    }
}

pub(super) fn directory_entry_names(directory: &File) -> Result<Vec<OsString>, String> {
    let _ = directory;
    Err("directory enumeration by handle is unavailable on Windows".into())
}
