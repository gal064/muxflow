//! Remote helper probe and installation for the Windows desktop client.
//!
//! On Unix desktops these operations are delegated to the bundled
//! `muxflow-host helper` subcommand, which borrows the desktop's OpenSSH
//! control socket. Windows OpenSSH has no control-master sockets, so the
//! Windows client runs the same probe and install transactions directly over
//! plain `ssh` processes.

use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const DEFAULT_REMOTE_PATH: &str = "$HOME/.local/bin/muxflow-host";

fn validate_target(target: &str) -> Result<(), String> {
    if target.is_empty()
        || target.starts_with('-')
        || target.chars().any(char::is_whitespace)
        || target.bytes().any(|byte| byte == 0)
    {
        Err("invalid SSH target".into())
    } else {
        Ok(())
    }
}

struct Ssh {
    target: String,
    config: Option<String>,
}

impl Ssh {
    fn new(target: &str, config: Option<&str>) -> Result<Self, String> {
        validate_target(target)?;
        Ok(Self {
            target: target.to_owned(),
            config: config.map(ToOwned::to_owned),
        })
    }

    fn base_command(&self) -> Command {
        let mut command = Command::new("ssh");
        crate::platform::hide_console(&mut command);
        if let Some(config) = &self.config {
            command.arg("-F").arg(config);
        }
        command.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=3",
            "-o",
            "ControlMaster=no",
            "-o",
            "ControlPath=none",
        ]);
        command
    }

    fn command(&self, script: &str) -> Result<Vec<u8>, String> {
        let output = self
            .base_command()
            .arg("-T")
            .arg(&self.target)
            .arg(script)
            .output()
            .map_err(|error| format!("failed to start ssh: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "remote command failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(output.stdout)
    }

    fn upload_independent(&self, source: &Path, destination: &str) -> Result<(), String> {
        let mut command = self.base_command();
        command
            .args(["-T"])
            .arg(&self.target)
            .arg(format!("cat > {destination}"));
        let mut file = File::open(source)
            .map_err(|error| format!("read helper artifact for upload: {error}"))?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("start helper upload: {error}"))?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| "SSH upload stdin unavailable".to_owned())?;
        let copied = std::io::copy(&mut file, &mut input).and_then(|_| input.flush());
        drop(input);
        let output = child
            .wait_with_output()
            .map_err(|error| format!("wait for helper upload: {error}"))?;
        let detail = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            return Err(format!(
                "helper upload failed ({}): {}",
                output.status,
                detail.trim()
            ));
        }
        copied.map_err(|error| {
            let detail = detail.trim();
            if detail.is_empty() {
                format!("helper upload failed while copying the artifact: {error}")
            } else {
                format!("helper upload failed while copying the artifact: {detail}")
            }
        })
    }
}

/// Prints a remote file's SHA-256. GNU coreutils has `sha256sum`; macOS before
/// 14 has only `shasum`. Both print `digest  path`.
fn remote_sha256(path: &str) -> String {
    format!(
        "{{ if command -v sha256sum >/dev/null 2>&1; then sha256sum {path}; else shasum -a 256 {path}; fi; }} | cut -d' ' -f1"
    )
}

/// Finds tmux in the non-interactive SSH environment without sourcing a shell
/// profile. Kept in step with `tmux-control`'s Linux and macOS candidates: this
/// probe runs before a helper is necessarily installed, so it cannot delegate
/// yet. macOS `sshd` runs commands with no Homebrew or MacPorts on PATH.
fn remote_tmux_version_command() -> &'static str {
    r#"tmux_bin=''; if [ "${MUXFLOW_TMUX_PATH+x}" = x ]; then case "$MUXFLOW_TMUX_PATH" in /*) ;; *) echo 'MUXFLOW_TMUX_PATH must be absolute' >&2; exit 1;; esac; [ -f "$MUXFLOW_TMUX_PATH" ] && [ -x "$MUXFLOW_TMUX_PATH" ] || { echo 'MUXFLOW_TMUX_PATH is not executable' >&2; exit 1; }; tmux_bin=$MUXFLOW_TMUX_PATH; elif resolved=$(command -v tmux 2>/dev/null) && [ "${resolved#/}" != "$resolved" ] && [ -f "$resolved" ] && [ -x "$resolved" ]; then tmux_bin=$resolved; else for candidate in /usr/local/bin/tmux /usr/bin/tmux /bin/tmux /home/linuxbrew/.linuxbrew/bin/tmux /run/current-system/sw/bin/tmux /nix/var/nix/profiles/default/bin/tmux /usr/pkg/bin/tmux /snap/bin/tmux /opt/homebrew/bin/tmux /opt/local/bin/tmux /opt/pkg/bin/tmux "$HOME/.local/bin/tmux" "$HOME/.nix-profile/bin/tmux" "$HOME/.linuxbrew/bin/tmux"; do if [ -f "$candidate" ] && [ -x "$candidate" ]; then tmux_bin=$candidate; break; fi; done; fi; [ -n "$tmux_bin" ] || { echo 'tmux executable was not found' >&2; exit 127; }; "$tmux_bin" -V"#
}

fn probe(ssh: &Ssh, remote_path: &str) -> Result<Value, String> {
    let path = expand_remote_path(remote_path);
    let script = format!(
        "set -eu; os=$(uname -s); arch=$(uname -m); printf '%s\\n%s\\n' \"$os\" \"$arch\"; {}; if git_version=$(git --version 2>/dev/null); then printf '%s\\n' \"$git_version\"; else printf 'unavailable\\n'; fi; if [ -x {path} ]; then printf 'installed\\n'; if version=$({path} version 2>/dev/null); then printf '%s\\n' \"$version\"; else printf '\\n'; fi; {}; else printf 'absent\\n\\n\\n'; fi",
        remote_tmux_version_command(),
        remote_sha256(&path),
    );
    let output = ssh.command(&script)?;
    let text = String::from_utf8(output)
        .map_err(|error| format!("remote probe was not UTF-8: {error}"))?;
    let mut lines = text.lines().map(ToOwned::to_owned);
    let operating_system = lines.next().ok_or("remote probe omitted OS")?;
    let architecture = lines.next().ok_or("remote probe omitted architecture")?;
    let tmux_version = lines.next().ok_or("remote probe omitted tmux version")?;
    let git_version = lines.next().ok_or("remote probe omitted Git version")?;
    let status = lines.next().ok_or("remote probe omitted install status")?;
    let version_line = lines.next().unwrap_or_default();
    let digest = lines.next().filter(|value| !value.is_empty());
    let helper_version = serde_json::from_str::<Value>(&version_line)
        .ok()
        .and_then(|value| value.get("helperVersion")?.as_str().map(ToOwned::to_owned));
    Ok(json!({
        "operatingSystem": operating_system,
        "architecture": architecture,
        "tmuxVersion": tmux_version,
        "gitVersion": git_version,
        "installed": status == "installed",
        "helperVersion": helper_version,
        "digest": digest,
        "remotePath": remote_path,
    }))
}

pub(super) fn probe_target(target: &str, config_path: Option<&str>) -> Result<Value, String> {
    let ssh = Ssh::new(target, config_path)?;
    probe(&ssh, DEFAULT_REMOTE_PATH)
}

struct RemoteInstallLock<'a> {
    ssh: &'a Ssh,
    path: String,
}

impl<'a> RemoteInstallLock<'a> {
    fn acquire(ssh: &'a Ssh, final_path: &str) -> Result<Self, String> {
        let path = format!("{final_path}.install.lock");
        ssh.command(&format!(
            "set -eu; for i in $(seq 1 300); do if mkdir {path} 2>/dev/null; then exit 0; fi; sleep 0.1; done; echo 'another helper install still owns the remote lock' >&2; exit 1"
        ))
        .map_err(|error| format!("acquire remote helper install lock: {error}"))?;
        Ok(Self { ssh, path })
    }
}

impl Drop for RemoteInstallLock<'_> {
    fn drop(&mut self) {
        let _ = self.ssh.command(&format!("rmdir {}", self.path));
    }
}

/// Sets `$socket` and `$log` and stops whatever daemon holds the socket.
/// `daemon-stop --force` asks it to shut down and, if it cannot, sends SIGTERM
/// only after proving the recorded PID is still that daemon — the same check
/// on Linux and macOS, so this script needs no `/proc`.
fn stop_remote_daemon(final_path: &str) -> String {
    format!(
        "runtime=/tmp/muxflow-$(id -u); install -d -m 0700 \"$runtime\"; socket=\"$runtime/host.sock\"; log=\"$runtime/daemon-start.log\"; if [ -S \"$socket\" ]; then {final_path} daemon-stop --force >/dev/null; fi; for i in $(seq 1 100); do [ ! -S \"$socket\" ] && break; sleep 0.05; done; [ ! -S \"$socket\" ];"
    )
}

fn restart_remote_daemon(ssh: &Ssh, final_path: &str) -> Result<(), String> {
    let script = format!(
        "set -eu; {} nohup {final_path} daemon </dev/null >\"$log\" 2>&1 & for i in $(seq 1 100); do [ -S \"$socket\" ] && break; sleep 0.05; done; [ -S \"$socket\" ]; {final_path} protocol-check >/dev/null || {{ cat \"$log\" >&2; false; }}",
        stop_remote_daemon(final_path),
    );
    ssh.command(&script)
        .map(|_| ())
        .map_err(|error| format!("restart and verify upgraded remote daemon: {error}"))
}

#[cfg(test)]
fn validate_remote_path(path: &str) -> Result<(), String> {
    let suffix = path.strip_prefix("$HOME/");
    if suffix.is_none_or(|suffix| {
        suffix.is_empty()
            || suffix.contains("..")
            || !suffix.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'-')
            })
    }) {
        Err("remote helper path must be a simple path below $HOME".into())
    } else {
        Ok(())
    }
}

fn expand_remote_path(path: &str) -> String {
    path.replacen("$HOME", "\"$HOME\"", 1)
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let length = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if length == 0 {
            break;
        }
        digest.update(&buffer[..length]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// The `uname -s` and architecture a helper executable runs on, read from its
/// header: a little-endian ELF for Linux or a thin 64-bit Mach-O for macOS.
fn executable_target(path: &Path) -> Result<(&'static str, &'static str), String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut header = [0_u8; 20];
    file.read_exact(&mut header)
        .map_err(|error| error.to_string())?;
    if &header[..4] == b"\x7fELF" && header[5] == 1 {
        return match u16::from_le_bytes([header[18], header[19]]) {
            62 => Ok(("Linux", "x86_64")),
            183 => Ok(("Linux", "aarch64")),
            machine => Err(format!("unsupported ELF machine {machine}")),
        };
    }
    if header[..4] == 0xfeed_facf_u32.to_le_bytes() {
        return match u32::from_le_bytes([header[4], header[5], header[6], header[7]]) {
            0x0100_0007 => Ok(("Darwin", "x86_64")),
            0x0100_000c => Ok(("Darwin", "aarch64")),
            cpu => Err(format!("unsupported Mach-O CPU type {cpu:#x}")),
        };
    }
    Err("helper artifact is neither a little-endian ELF nor a 64-bit Mach-O executable".into())
}

fn normalize_arch(value: &str) -> &str {
    match value {
        "amd64" | "x86_64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        other => other,
    }
}

fn tmux_supported(version: &str) -> bool {
    let Some(version) = version.strip_prefix("tmux ") else {
        return false;
    };
    let mut parts = version.split(['.', 'a', 'b', 'c', 'd']);
    let major = parts.next().and_then(|value| value.parse::<u32>().ok());
    let minor = parts.next().and_then(|value| value.parse::<u32>().ok());
    matches!((major, minor), (Some(major), Some(minor)) if major > 3 || (major == 3 && minor >= 3))
}

fn metadata_string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

pub(super) fn install_target(
    target: &str,
    config_path: Option<&str>,
    artifact: &Path,
    expected_digest: &str,
    allow_upgrade: bool,
) -> Result<String, String> {
    if !expected_digest.bytes().all(|byte| byte.is_ascii_hexdigit()) || expected_digest.len() != 64
    {
        return Err("expected digest must be 64 hexadecimal characters".into());
    }
    let expected_digest = expected_digest.to_ascii_lowercase();
    let actual_digest = sha256_file(artifact)?;
    if actual_digest != expected_digest {
        return Err("local helper digest mismatch; refusing upload".into());
    }
    let (artifact_os, artifact_arch) = executable_target(artifact)?;
    let ssh = Ssh::new(target, config_path)?;
    let remote_path = DEFAULT_REMOTE_PATH;
    let expand_path = expand_remote_path(remote_path);
    let before = probe(&ssh, &remote_path)?;
    let before_os = metadata_string(&before, "operatingSystem")
        .ok_or("remote helper probe omitted operating system")?;
    if before_os != artifact_os {
        return Err(format!(
            "helper is built for {artifact_os}, but the host runs {before_os}"
        ));
    }
    let before_tmux = metadata_string(&before, "tmuxVersion")
        .ok_or("remote helper probe omitted tmux version")?;
    if !tmux_supported(before_tmux) {
        return Err(format!(
            "remote tmux 3.3 or newer is required, found {before_tmux}"
        ));
    }
    let before_arch = metadata_string(&before, "architecture")
        .ok_or("remote helper probe omitted architecture")?;
    if normalize_arch(before_arch) != artifact_arch {
        return Err(format!(
            "helper architecture {artifact_arch} does not match remote {before_arch}"
        ));
    }
    let before_installed = before
        .get("installed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let before_digest = before.get("digest").and_then(Value::as_str);
    if before_installed && before_digest == Some(expected_digest.as_str()) {
        restart_remote_daemon(&ssh, &expand_path)?;
        return Ok(format!("helper-current: pass digest={expected_digest}"));
    }
    if before_installed && !allow_upgrade {
        return Err("a different helper is installed; explicit --allow-upgrade is required".into());
    }

    let partial = format!("{expand_path}.{}.partial", Uuid::new_v4());
    let parent = expand_path
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .ok_or("remote helper path has no parent")?;
    let staged = (|| -> Result<(RemoteInstallLock<'_>, String), String> {
        ssh.command(&format!(
            "set -eu; install -d -m 0700 {parent}; umask 077; : > {partial}"
        ))?;
        ssh.upload_independent(artifact, &partial)?;
        let remote_digest = String::from_utf8(ssh.command(&remote_sha256(&partial))?)
            .map_err(|error| format!("remote digest was not UTF-8: {error}"))?
            .trim()
            .to_owned();
        if remote_digest != expected_digest {
            return Err("uploaded helper digest mismatch; existing helper was not replaced".into());
        }
        let metadata =
            String::from_utf8(ssh.command(&format!("chmod 0700 {partial}; {partial} version"))?)
                .map_err(|error| format!("uploaded helper version was not UTF-8: {error}"))?;
        let value: Value = serde_json::from_str(metadata.trim())
            .map_err(|error| format!("uploaded helper failed version verification: {error}"))?;
        if value.get("architecture").and_then(Value::as_str) != Some(artifact_arch) {
            return Err("uploaded helper reported unexpected architecture".into());
        }
        let install_lock = RemoteInstallLock::acquire(&ssh, &expand_path)?;
        let backup = format!("{expand_path}.{}.previous", Uuid::new_v4());
        ssh.command(&format!(
            "set -eu; chmod 0755 {partial}; if [ -e {expand_path} ]; then cp -p {expand_path} {backup}; fi; mv -f {partial} {expand_path}"
        ))?;
        Ok((install_lock, backup))
    })();
    let (_install_lock, backup) = match staged {
        Ok(value) => value,
        Err(error) => {
            let _ = ssh.command(&format!("rm -f {partial}"));
            return Err(error);
        }
    };
    if let Err(error) = restart_remote_daemon(&ssh, &expand_path) {
        let rollback = ssh.command(&format!(
            "set -eu; {} if [ -e {backup} ]; then mv -f {backup} {expand_path}; nohup {expand_path} daemon </dev/null >\"$log\" 2>&1 & for i in $(seq 1 100); do [ -S \"$socket\" ] && break; sleep 0.05; done; {expand_path} protocol-check >/dev/null || {{ cat \"$log\" >&2; false; }}; else rm -f {expand_path}; fi",
            stop_remote_daemon(&expand_path),
        ));
        return match rollback {
            Ok(_) => Err(format!(
                "{error}: new helper failed handshake; previous helper restored [rollback=restored]"
            )),
            Err(rollback_error) => Err(format!(
                "{error}: new helper failed handshake and rollback also failed [rollback=failed]: {rollback_error}"
            )),
        };
    }
    ssh.command(&format!("rm -f {backup}"))?;
    Ok(format!(
        "helper-installed: pass digest={expected_digest} path={remote_path}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_targets_and_paths() {
        assert!(validate_target("workbox").is_ok());
        assert!(validate_target("user@example.com").is_ok());
        assert!(validate_target("-oProxyCommand=bad").is_err());
        assert!(validate_target("host name").is_err());
        assert!(validate_target("").is_err());
        assert!(validate_remote_path("$HOME/.local/bin/muxflow-host").is_ok());
        assert!(validate_remote_path("$HOME/../victim").is_err());
        assert!(validate_remote_path("/tmp/muxflow-host").is_err());
    }

    #[test]
    fn enforces_minimum_tmux_version() {
        assert!(tmux_supported("tmux 3.3a"));
        assert!(tmux_supported("tmux 3.7"));
        assert!(tmux_supported("tmux 4.0"));
        assert!(!tmux_supported("tmux 3.2"));
        assert!(!tmux_supported("tmux next-3.3"));
        assert!(!tmux_supported(""));
    }

    #[test]
    fn remote_probe_fallback_order_matches_the_runtime_resolver() {
        let script = remote_tmux_version_command();
        let fixed = script.find("/usr/local/bin/tmux").unwrap();
        let home = script.find("$HOME/.local/bin/tmux").unwrap();
        assert!(
            fixed < home,
            "fixed-prefix candidates must precede home candidates"
        );
        assert!(script.find("/opt/homebrew/bin/tmux").unwrap() < home);
        assert!(script.contains("/opt/local/bin/tmux"));
    }

    #[test]
    fn remote_digest_falls_back_to_shasum() {
        let script = remote_sha256("\"$HOME\"/helper");
        assert!(script.contains("sha256sum"));
        assert!(script.contains("shasum -a 256"));
    }

    #[test]
    fn expand_remote_path_quotes_home() {
        assert_eq!(
            expand_remote_path(DEFAULT_REMOTE_PATH),
            "\"$HOME\"/.local/bin/muxflow-host"
        );
    }

    #[test]
    fn executable_target_reads_elf_and_mach_o_headers() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, header: &[u8]| {
            let path = dir.path().join(name);
            let mut bytes = header.to_vec();
            bytes.resize(64, 0);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let elf = |machine: u16| {
            let mut header = [0_u8; 20];
            header[..4].copy_from_slice(b"\x7fELF");
            header[5] = 1;
            header[18..20].copy_from_slice(&machine.to_le_bytes());
            header
        };
        let mach_o = |cpu: u32| {
            let mut header = [0_u8; 8];
            header[..4].copy_from_slice(&0xfeed_facf_u32.to_le_bytes());
            header[4..8].copy_from_slice(&cpu.to_le_bytes());
            header
        };
        for (name, header, expected) in [
            ("linux-x86_64", elf(62).to_vec(), ("Linux", "x86_64")),
            ("linux-aarch64", elf(183).to_vec(), ("Linux", "aarch64")),
            (
                "macos-aarch64",
                mach_o(0x0100_000c).to_vec(),
                ("Darwin", "aarch64"),
            ),
            (
                "macos-x86_64",
                mach_o(0x0100_0007).to_vec(),
                ("Darwin", "x86_64"),
            ),
        ] {
            assert_eq!(executable_target(&write(name, &header)).unwrap(), expected);
        }
        // A universal binary, a 32-bit ARM Mach-O and junk are all refused.
        for header in [
            0xcafe_babe_u32.to_be_bytes().to_vec(),
            mach_o(12).to_vec(),
            b"#!/bin/sh\n".to_vec(),
        ] {
            assert!(executable_target(&write("refused", &header)).is_err());
        }
    }

    #[test]
    fn normalizes_remote_architecture_names() {
        assert_eq!(normalize_arch("amd64"), "x86_64");
        assert_eq!(normalize_arch("x86_64"), "x86_64");
        assert_eq!(normalize_arch("arm64"), "aarch64");
        assert_eq!(normalize_arch("aarch64"), "aarch64");
        assert_eq!(normalize_arch("riscv64"), "riscv64");
    }
}
