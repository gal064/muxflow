use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    sync::Arc,
};
use tmux_agent_protocol::{PublicationOutcome, PublishFailure, PublishResult, Published};
use uuid::Uuid;

pub(super) use super::destination_lease::DestinationReservations;
use super::{
    destination_lease::{DestinationLease, FileIdentity, InspectedDestination, reserve_name},
    download_manager::DownloadCollisionPolicy,
    identity_component,
};

pub(super) struct ReservedDestination {
    directory_path: PathBuf,
    final_display: PathBuf,
    final_name: std::ffi::OsString,
    overwrite_identity: Option<FileIdentity>,
    collision: DownloadCollisionPolicy,
    _lease: DestinationLease,
}
pub(super) struct PreparedDestination {
    _reservation: Arc<ReservedDestination>,
    directory_path: PathBuf,
    final_display: PathBuf,
    final_name: std::ffi::OsString,
    partial_path: PathBuf,
    overwrite_identity: Option<FileIdentity>,
    collision: DownloadCollisionPolicy,
}

impl ReservedDestination {
    pub(super) fn reserve(
        path: &Path,
        collision: DownloadCollisionPolicy,
        reservations: Arc<DestinationReservations>,
    ) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err("download destination path must be absolute".into());
        }
        let directory_path = path
            .parent()
            .ok_or("download destination has no parent")?
            .to_owned();
        let directory = File::open(&directory_path)
            .map_err(|error| format!("destination parent is unavailable: {error}"))?;
        if !directory
            .metadata()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            return Err("destination parent is not a directory".into());
        }
        let directory_identity =
            identity(&directory.metadata().map_err(|error| error.to_string())?);
        let requested = path
            .file_name()
            .ok_or("download destination has no basename")?;
        let reserved = reserve_name(
            &reservations,
            &directory,
            directory_identity,
            &directory_path,
            requested,
            collision,
            |candidate| {
                let candidate_path = directory_path.join(candidate);
                match fs::symlink_metadata(candidate_path) {
                    Ok(metadata) => Ok(Some(InspectedDestination {
                        identity: identity(&metadata),
                        regular: metadata.is_file(),
                    })),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(error.to_string()),
                }
            },
        )?;
        Ok(Self {
            directory_path: directory_path.clone(),
            final_display: directory_path.join(&reserved.final_name),
            final_name: reserved.final_name,
            overwrite_identity: reserved.overwrite_identity,
            collision,
            _lease: reserved.lease,
        })
    }

    #[cfg(test)]
    pub(super) fn final_path(&self) -> &Path {
        &self.final_display
    }
    #[cfg(test)]
    fn release_as(&self, _owner: Uuid) {}
}

impl PreparedDestination {
    #[cfg(test)]
    pub(super) fn open(path: &Path, collision: DownloadCollisionPolicy) -> Result<Self, String> {
        Self::prepare(Arc::new(ReservedDestination::reserve(
            path,
            collision,
            Arc::default(),
        )?))
    }
    pub(super) fn prepare(reserved: Arc<ReservedDestination>) -> Result<Self, String> {
        let partial_path = reserved
            .directory_path
            .join(format!(".muxflow-download-{}.partial", Uuid::new_v4()));
        let probe = reserved
            .directory_path
            .join(format!(".muxflow-preflight-{}", Uuid::new_v4()));
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
            .map_err(|error| format!("destination is not writable: {error}"))?;
        fs::remove_file(probe).map_err(|error| error.to_string())?;
        Ok(Self {
            _reservation: reserved.clone(),
            directory_path: reserved.directory_path.clone(),
            final_display: reserved.final_display.clone(),
            final_name: reserved.final_name.clone(),
            partial_path,
            overwrite_identity: reserved.overwrite_identity,
            collision: reserved.collision,
        })
    }
    pub(super) fn final_path(&self) -> &Path {
        &self.final_display
    }
    pub(super) fn ensure_available(&self, _required: u64) -> Result<(), String> {
        Ok(())
    }
    pub(super) fn create_partial(&self) -> Result<File, String> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.partial_path)
            .map_err(|error| format!("destination preflight failed: {error}"))
    }
    pub(super) fn cleanup_partial(&self) -> Result<(), String> {
        match fs::remove_file(&self.partial_path) {
            Ok(()) | Err(_) if !self.partial_path.exists() => Ok(()),
            Err(error) => Err(format!("local partial cleanup failed: {error}")),
        }
    }
    pub(super) fn publish(&self) -> PublishResult<()> {
        if !self.partial_path.exists() {
            return Err(PublishFailure {
                outcome: PublicationOutcome::NotPublished,
                message: "download partial disappeared before publication".into(),
            });
        }
        if self.collision == DownloadCollisionPolicy::OverwriteConfirmed
            && self.overwrite_identity.is_some()
        {
            let current =
                fs::symlink_metadata(&self.final_display).map_err(|error| PublishFailure {
                    outcome: PublicationOutcome::NotPublished,
                    message: error.to_string(),
                })?;
            if identity(&current) != self.overwrite_identity.unwrap() || !current.is_file() {
                return Err(PublishFailure {
                    outcome: PublicationOutcome::NotPublished,
                    message: "confirmed overwrite destination was substituted; refusing overwrite"
                        .into(),
                });
            }
            fs::remove_file(&self.final_display).map_err(|error| PublishFailure {
                outcome: PublicationOutcome::NotPublished,
                message: error.to_string(),
            })?;
        }
        fs::rename(&self.partial_path, &self.final_display).map_err(|error| PublishFailure {
            outcome: PublicationOutcome::NotPublished,
            message: error.to_string(),
        })?;
        Ok(Published {
            value: (),
            cleanup_error: None,
        })
    }
}

fn identity(metadata: &fs::Metadata) -> FileIdentity {
    FileIdentity {
        device: identity_component(metadata.len(), "file size").unwrap_or_default(),
        inode: metadata
            .modified()
            .ok()
            .and_then(|time| time.elapsed().ok())
            .map(|age| age.as_nanos() as u64)
            .unwrap_or_default(),
    }
}
