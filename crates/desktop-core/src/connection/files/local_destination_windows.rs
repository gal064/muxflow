use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
use tmux_agent_protocol::{PublicationOutcome, PublishFailure, PublishResult, Published};
use uuid::Uuid;

pub(super) use super::destination_lease::DestinationReservations;
use super::{
    destination_lease::{DestinationLease, FileIdentity, InspectedDestination, reserve_name},
    download_manager::DownloadCollisionPolicy,
    local_staging::{
        free_space_available, inspect_path_nofollow, move_file_noreplace, replace_file_atomic,
    },
};

pub(super) struct ReservedDestination {
    directory_path: PathBuf,
    directory_identity: FileIdentity,
    final_display: PathBuf,
    overwrite_identity: Option<FileIdentity>,
    collision: DownloadCollisionPolicy,
    _lease: DestinationLease,
}

pub(super) struct PreparedDestination {
    _reservation: Arc<ReservedDestination>,
    directory_path: PathBuf,
    directory_identity: FileIdentity,
    final_display: PathBuf,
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
        let dir_info = inspect_path_nofollow(&directory_path)
            .map_err(|error| format!("destination parent is unavailable: {error}"))?;
        if dir_info.reparse {
            return Err("destination parent must not be a symlink or reparse point".into());
        }
        if !dir_info.dir {
            return Err("destination parent is not a directory".into());
        }
        let directory_identity = FileIdentity {
            device: dir_info.device,
            inode: dir_info.inode,
        };
        let requested = path
            .file_name()
            .ok_or("download destination has no basename")?;
        let reserved = reserve_name(
            &reservations,
            directory_identity,
            &directory_path,
            requested,
            collision,
            |candidate| {
                let candidate_path = directory_path.join(candidate);
                match inspect_path_nofollow(&candidate_path) {
                    Ok(info) => Ok(Some(InspectedDestination {
                        identity: FileIdentity {
                            device: info.device,
                            inode: info.inode,
                        },
                        regular: info.regular && !info.reparse,
                    })),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(error.to_string()),
                }
            },
        )?;
        Ok(Self {
            directory_path: directory_path.clone(),
            directory_identity,
            final_display: directory_path.join(&reserved.final_name),
            overwrite_identity: reserved.overwrite_identity,
            collision,
            _lease: reserved.lease,
        })
    }

    #[cfg(test)]
    pub(super) fn final_path(&self) -> &Path {
        &self.final_display
    }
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
            directory_identity: reserved.directory_identity,
            final_display: reserved.final_display.clone(),
            partial_path,
            overwrite_identity: reserved.overwrite_identity,
            collision: reserved.collision,
        })
    }

    pub(super) fn final_path(&self) -> &Path {
        &self.final_display
    }

    pub(super) fn ensure_available(&self, required: u64) -> Result<(), String> {
        let available = free_space_available(&self.directory_path)
            .map_err(|error| format!("could not check free disk space: {error}"))?;
        if available < required {
            return Err(format!(
                "insufficient local disk space for download ({available} bytes available, {required} bytes required)"
            ));
        }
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
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("local partial cleanup failed: {error}")),
        }
    }

    pub(super) fn publish(&self) -> PublishResult<()> {
        let dir_info =
            inspect_path_nofollow(&self.directory_path).map_err(|error| PublishFailure {
                outcome: PublicationOutcome::NotPublished,
                message: format!("destination parent is unavailable: {error}"),
            })?;
        let current_dir_identity = FileIdentity {
            device: dir_info.device,
            inode: dir_info.inode,
        };
        if dir_info.reparse || !dir_info.dir || current_dir_identity != self.directory_identity {
            return Err(PublishFailure {
                outcome: PublicationOutcome::NotPublished,
                message: "destination parent changed before publication; refusing publish".into(),
            });
        }

        let partial_info =
            inspect_path_nofollow(&self.partial_path).map_err(|_| PublishFailure {
                outcome: PublicationOutcome::NotPublished,
                message: "download partial disappeared before publication".into(),
            })?;
        if partial_info.reparse || !partial_info.regular {
            return Err(PublishFailure {
                outcome: PublicationOutcome::NotPublished,
                message: "download partial is not a regular file".into(),
            });
        }

        if self.collision == DownloadCollisionPolicy::OverwriteConfirmed
            && let Some(expected) = self.overwrite_identity
        {
            let current =
                inspect_path_nofollow(&self.final_display).map_err(|error| PublishFailure {
                    outcome: PublicationOutcome::NotPublished,
                    message: error.to_string(),
                })?;
            let current_identity = FileIdentity {
                device: current.device,
                inode: current.inode,
            };
            if current.reparse || !current.regular || current_identity != expected {
                return Err(PublishFailure {
                    outcome: PublicationOutcome::NotPublished,
                    message: "confirmed overwrite destination was substituted; refusing overwrite"
                        .into(),
                });
            }
            replace_file_atomic(&self.final_display, &self.partial_path).map_err(|error| {
                PublishFailure {
                    outcome: PublicationOutcome::NotPublished,
                    message: error.to_string(),
                }
            })?;
        } else {
            // Fail, Rename, or OverwriteConfirmed when target did not exist at
            // reserve time: refuse to clobber a file that appeared concurrently.
            move_file_noreplace(&self.partial_path, &self.final_display).map_err(|error| {
                PublishFailure {
                    outcome: PublicationOutcome::NotPublished,
                    message: error.to_string(),
                }
            })?;
        }

        Ok(Published {
            value: (),
            cleanup_error: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn overwrite_uses_atomic_replace_and_rejects_substitution() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("report.txt");
        fs::write(&target, b"original").unwrap();

        let prepared =
            PreparedDestination::open(&target, DownloadCollisionPolicy::OverwriteConfirmed)
                .unwrap();
        prepared
            .create_partial()
            .unwrap()
            .write_all(b"updated")
            .unwrap();
        prepared.publish().unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"updated");

        // A second reservation whose target is replaced before publish must fail
        // without deleting the substituted file.
        let prepared2 =
            PreparedDestination::open(&target, DownloadCollisionPolicy::OverwriteConfirmed)
                .unwrap();
        prepared2
            .create_partial()
            .unwrap()
            .write_all(b"stale")
            .unwrap();
        fs::remove_file(&target).unwrap();
        fs::write(&target, b"substituted").unwrap();
        let err = prepared2.publish().unwrap_err();
        assert_eq!(err.outcome, PublicationOutcome::NotPublished);
        assert!(err.message.contains("substituted"));
        assert_eq!(fs::read(&target).unwrap(), b"substituted");
        prepared2.cleanup_partial().unwrap();
    }

    #[test]
    fn no_replace_refuses_to_clobber_concurrent_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("fresh.txt");
        let prepared = PreparedDestination::open(&target, DownloadCollisionPolicy::Fail).unwrap();
        prepared
            .create_partial()
            .unwrap()
            .write_all(b"ours")
            .unwrap();
        fs::write(&target, b"theirs").unwrap();
        let err = prepared.publish().unwrap_err();
        assert_eq!(err.outcome, PublicationOutcome::NotPublished);
        assert_eq!(fs::read(&target).unwrap(), b"theirs");
        prepared.cleanup_partial().unwrap();
    }

    #[test]
    fn reservations_are_case_insensitive_on_windows() {
        let dir = tempfile::tempdir().unwrap();
        let reservations = Arc::new(DestinationReservations::default());
        let first = ReservedDestination::reserve(
            &dir.path().join("Report.PDF"),
            DownloadCollisionPolicy::Rename,
            Arc::clone(&reservations),
        )
        .unwrap();
        let second = ReservedDestination::reserve(
            &dir.path().join("report.pdf"),
            DownloadCollisionPolicy::Rename,
            Arc::clone(&reservations),
        )
        .unwrap();
        assert_ne!(
            first.final_path().to_string_lossy().to_uppercase(),
            second.final_path().to_string_lossy().to_uppercase()
        );
    }

    #[test]
    fn disk_space_check_rejects_impossible_size() {
        let dir = tempfile::tempdir().unwrap();
        let prepared =
            PreparedDestination::open(&dir.path().join("big.bin"), DownloadCollisionPolicy::Fail)
                .unwrap();
        assert!(prepared.ensure_available(1).is_ok());
        assert!(prepared.ensure_available(u64::MAX).is_err());
    }

    #[test]
    fn exclusive_file_lock_blocks_concurrent_exclusive_lock() {
        use super::super::local_staging::{lock_file, try_lock_file_exclusive};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("staged.png");
        fs::write(&path, b"png").unwrap();
        let shared = File::open(&path).unwrap();
        lock_file(&shared, 0).unwrap();
        let contender = File::open(&path).unwrap();
        assert!(!try_lock_file_exclusive(&contender).unwrap());
        drop(shared);
        assert!(try_lock_file_exclusive(&contender).unwrap());
    }
}
