use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

use super::{download_manager::DownloadCollisionPolicy, download_naming::first_free_name};

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct FileIdentity {
    pub(super) device: u64,
    pub(super) inode: u64,
}

pub(super) struct InspectedDestination {
    pub(super) identity: FileIdentity,
    pub(super) regular: bool,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct DestinationKey {
    directory: FileIdentity,
    leaf: OsStringKey,
}

/// Case-folded key matching NTFS/Win32 filename semantics (case-insensitive,
/// ignoring trailing dots/spaces that Win32 strips).
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct OsStringKey(String);

impl OsStringKey {
    fn from_os_str(value: &OsStr) -> Self {
        let trimmed = value
            .to_string_lossy()
            .trim_end_matches(['.', ' '])
            .to_uppercase();
        Self(trimmed)
    }
}

struct DestinationReservation {
    owner: Uuid,
    display_folded: String,
}

#[derive(Default)]
struct ReservationState {
    entries: HashMap<DestinationKey, DestinationReservation>,
}

#[derive(Default)]
pub(super) struct DestinationReservations {
    state: Mutex<ReservationState>,
}

pub(super) struct DestinationLease {
    registry: Arc<DestinationReservations>,
    key: DestinationKey,
    owner: Uuid,
}

pub(super) struct ReservedName {
    pub(super) final_name: OsString,
    pub(super) overwrite_identity: Option<FileIdentity>,
    pub(super) lease: DestinationLease,
}

impl Drop for DestinationLease {
    fn drop(&mut self) {
        self.registry.release(&self.key, self.owner);
    }
}

fn fold_path(path: &Path) -> String {
    path.to_string_lossy().to_uppercase()
}

impl DestinationReservations {
    fn key(directory: FileIdentity, leaf: &OsStr) -> DestinationKey {
        DestinationKey {
            directory,
            leaf: OsStringKey::from_os_str(leaf),
        }
    }

    fn try_reserve(
        self: &Arc<Self>,
        directory: FileIdentity,
        directory_path: &Path,
        leaf: &OsStr,
    ) -> Result<Option<DestinationLease>, String> {
        let key = Self::key(directory, leaf);
        let owner = Uuid::new_v4();
        let mut state = self
            .state
            .lock()
            .map_err(|_| "download destination reservation registry is unavailable")?;
        if state.entries.contains_key(&key) {
            return Ok(None);
        }
        let display: PathBuf = directory_path.join(leaf);
        state.entries.insert(
            key.clone(),
            DestinationReservation {
                owner,
                display_folded: fold_path(&display),
            },
        );
        Ok(Some(DestinationLease {
            registry: Arc::clone(self),
            key,
            owner,
        }))
    }

    fn contains(&self, directory: FileIdentity, leaf: &OsStr) -> Result<bool, String> {
        Ok(self
            .state
            .lock()
            .map_err(|_| "download destination reservation registry is unavailable")?
            .entries
            .contains_key(&Self::key(directory, leaf)))
    }

    fn release(&self, key: &DestinationKey, owner: Uuid) {
        if let Ok(mut state) = self.state.lock()
            && state
                .entries
                .get(key)
                .is_some_and(|entry| entry.owner == owner)
        {
            state.entries.remove(key);
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.entries.len())
            .unwrap_or(0)
    }

    pub(super) fn contains_display_path(&self, path: &Path) -> bool {
        let folded = fold_path(path);
        self.state
            .lock()
            .map(|state| {
                state
                    .entries
                    .values()
                    .any(|entry| entry.display_folded == folded)
            })
            .unwrap_or(true)
    }
}

pub(super) fn reserve_name(
    reservations: &Arc<DestinationReservations>,
    directory_identity: FileIdentity,
    directory_path: &Path,
    requested: &OsStr,
    collision: DownloadCollisionPolicy,
    mut inspect: impl FnMut(&OsStr) -> Result<Option<InspectedDestination>, String>,
) -> Result<ReservedName, String> {
    let name_max = super::download_naming::directory_name_max()?;
    if requested.to_string_lossy().encode_utf16().count() > name_max {
        return Err("destination basename exceeds filesystem NAME_MAX".into());
    }
    if collision != DownloadCollisionPolicy::Rename {
        let existing = inspect(requested)?;
        let overwrite_identity = match (collision, existing) {
            (DownloadCollisionPolicy::Fail, Some(_)) => {
                return Err("destination already exists".into());
            }
            (DownloadCollisionPolicy::OverwriteConfirmed, Some(entry)) if entry.regular => {
                Some(entry.identity)
            }
            (DownloadCollisionPolicy::OverwriteConfirmed, Some(_)) => {
                return Err("overwrite destination must be a regular file".into());
            }
            (_, None) => None,
            (DownloadCollisionPolicy::Rename, _) => unreachable!(),
        };
        let lease = reservations
            .try_reserve(directory_identity, directory_path, requested)?
            .ok_or("download destination is already reserved by another transfer")?;
        return Ok(ReservedName {
            final_name: requested.to_os_string(),
            overwrite_identity,
            lease,
        });
    }
    let mut externally_reserved = Vec::new();
    loop {
        let chosen = first_free_name(requested, name_max, |candidate| {
            let candidate_key = OsStringKey::from_os_str(candidate);
            Ok(inspect(candidate)?.is_some()
                || reservations.contains(directory_identity, candidate)?
                || externally_reserved.contains(&candidate_key))
        })?;
        if let Some(lease) =
            reservations.try_reserve(directory_identity, directory_path, &chosen)?
        {
            return Ok(ReservedName {
                final_name: chosen,
                overwrite_identity: None,
                lease,
            });
        }
        externally_reserved.push(OsStringKey::from_os_str(&chosen));
    }
}
