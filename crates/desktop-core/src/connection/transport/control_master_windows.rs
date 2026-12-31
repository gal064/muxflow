//! Windows transport policy.
//!
//! Windows OpenSSH does not provide the Unix-domain control socket and file
//! ownership model used by the desktop's multiplexed SSH implementation. The
//! Windows client therefore uses independent SSH processes for each bridge.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use crate::connection::{ConnectionSpec, validate_ssh_target};

pub(in crate::connection) struct SshLease {
    target: String,
    config_path: Option<String>,
}

impl SshLease {
    pub(in crate::connection) fn configure(
        &self,
        command: &mut Command,
        target: &str,
        config_path: Option<&str>,
    ) -> Result<(), String> {
        if self.target != target || self.config_path.as_deref() != config_path {
            return Err("SSH lease does not match the requested profile".into());
        }
        command.args(["-o", "ControlMaster=no", "-o", "ControlPath=none"]);
        Ok(())
    }

    pub(in crate::connection) fn require_revalidation(&self) {}

    #[allow(dead_code)]
    pub(in crate::connection) fn control_socket(&self) -> Option<&Path> {
        None
    }
}

pub(in crate::connection) fn acquire_control_master(
    connection: &ConnectionSpec,
) -> Result<Option<SshLease>, String> {
    acquire_control_master_cancellable(connection, false, || false)
}

pub(in crate::connection) fn acquire_control_master_cancellable(
    connection: &ConnectionSpec,
    _after_resume: bool,
    cancelled: impl Fn() -> bool,
) -> Result<Option<SshLease>, String> {
    let ConnectionSpec::Ssh {
        target,
        config_path,
        ..
    } = connection
    else {
        return Ok(None);
    };
    if cancelled() {
        return Err("SSH connection setup cancelled".into());
    }
    validate_ssh_target(target)?;
    Ok(Some(SshLease {
        target: target.clone(),
        config_path: config_path.clone(),
    }))
}

#[allow(dead_code)]
pub(in crate::connection) fn acquire_control_master_for_socket(
    target: &str,
    config_path: Option<&str>,
    _socket: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<SshLease, String> {
    if cancelled() {
        return Err("SSH connection setup cancelled".into());
    }
    validate_ssh_target(target)?;
    Ok(SshLease {
        target: target.to_owned(),
        config_path: config_path.map(ToOwned::to_owned),
    })
}

#[allow(dead_code)]
pub(in crate::connection) fn ssh_profile_control_socket(
    profile_id: &str,
    target: &str,
    config_path: Option<&str>,
) -> Result<PathBuf, String> {
    validate_ssh_target(target)?;
    let mut name = format!("muxflow-ssh-{profile_id}-{target}");
    if let Some(config_path) = config_path {
        name.push('-');
        name.push_str(config_path);
    }
    let safe = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    Ok(std::env::temp_dir().join(format!("{safe}.sock")))
}

pub(crate) fn discard_owned_control_masters(_resumed_at: std::time::Instant) {}

pub fn spawn_orphan_reaper() {}

pub fn close_all_control_masters() {}
