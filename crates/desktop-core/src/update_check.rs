//! Whether a newer Muxflow release has been published, and installing it.
//!
//! The check reads the small manifest the release workflow attaches to every
//! GitHub release, so the title bar can offer the update. `releases/latest` never
//! resolves to a draft or a pre-release, so a version appears here only once it
//! has been published. The fetch happens here rather than in the webview so the
//! content security policy stays closed to every outside origin.
//!
//! Installing runs the published installer, the same command the README gives,
//! which verifies the package and swaps it in with rollback.
//!
//! The installer script itself is verified against the SHA-256 the manifest
//! carries before it is executed, so a compromised or downgraded release cannot
//! run arbitrary code on the operator's machine through the update path.

use std::{
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};

const MANIFEST_URL: &str = "https://github.com/gal064/muxflow/releases/latest/download/latest.json";
const LATEST_RELEASE_URL: &str = "https://github.com/gal064/muxflow/releases/latest";
/// The only links the notice may open, whatever the manifest says.
const RELEASE_PAGE_PREFIX: &str = "https://github.com/gal064/muxflow/releases/";
/// The release manifest is a small JSON object.
const MANIFEST_LIMIT_BYTES: u64 = 16 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
/// Set once an update is installed: the next exit relaunches the new version.
static RELAUNCH_ON_EXIT: AtomicBool = AtomicBool::new(false);
const INSTALL_URL: &str = "https://github.com/gal064/muxflow/releases/latest/download/install.sh";
/// The installer script is bounded; a legitimate one is well under 64 KiB.
const INSTALL_SCRIPT_LIMIT_BYTES: u64 = 64 * 1024;

#[derive(Debug, Deserialize)]
struct Manifest {
    version: String,
    tag: Option<String>,
    url: String,
    /// SHA-256 of the published install.sh, hex-encoded lowercase.
    install_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableUpdate {
    pub version: String,
    pub url: String,
}

/// `Some` when the published release is newer than the running app. A failed
/// fetch or an unreadable manifest is an error the caller may ignore; it never
/// shows a notice.
pub async fn check_for_update(running: (u64, u64, u64)) -> Result<Option<AvailableUpdate>, String> {
    // MUXFLOW_UPDATE_MANIFEST_URL points a development build at a local
    // manifest; releases always read the published one.
    let url = std::env::var("MUXFLOW_UPDATE_MANIFEST_URL").unwrap_or_else(|_| MANIFEST_URL.into());
    let body = crate::platform::spawn_blocking(move || fetch_manifest(&url))
        .await
        .map_err(|error| error.to_string())??;
    evaluate(running, option_env!("MUXFLOW_RELEASE_TAG"), &body)
}

/// Installs the latest release. The caller then closes the window, so unsaved
/// work goes through the normal close path, and the exit relaunches. Only a copy
/// in the installer's default location is replaced; any other copy gets an error
/// and the caller opens the release page.
pub async fn install_update() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    if !is_default_install(&exe, Path::new(&home)) {
        return Err("this copy of Muxflow is not in the default install location".into());
    }
    // Re-fetch the manifest so the SHA-256 is current at install time, not
    // cached from the check that offered the update.
    let url = std::env::var("MUXFLOW_UPDATE_MANIFEST_URL").unwrap_or_else(|_| MANIFEST_URL.into());
    let body = crate::platform::spawn_blocking(move || fetch_manifest(&url))
        .await
        .map_err(|error| error.to_string())??;
    let manifest: Manifest = serde_json::from_str(&body)
        .map_err(|error| format!("unreadable update manifest: {error}"))?;
    let expected_sha = manifest.install_sha256.to_lowercase();
    // Download install.sh to a temp file, verify its SHA-256, then execute.
    let output = crate::platform::spawn_blocking(move || {
        let dir = std::env::temp_dir();
        let script_path = dir.join(format!("muxflow-install-{}.sh", std::process::id()));
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .build()
            .into();
        let script_bytes = agent
            .get(INSTALL_URL)
            .call()
            .map_err(|error| format!("update failed: could not download install.sh: {error}"))?
            .body_mut()
            .with_config()
            .limit(INSTALL_SCRIPT_LIMIT_BYTES)
            .read_to_vec()
            .map_err(|error| format!("update failed: could not read install.sh: {error}"))?;
        let actual_sha = format!("{:x}", Sha256::digest(&script_bytes));
        if actual_sha != expected_sha {
            return Err(format!(
                "update failed: install.sh SHA-256 mismatch (expected {expected_sha}, got {actual_sha})"
            ));
        }
        std::fs::write(&script_path, &script_bytes)
            .map_err(|error| format!("update failed: could not write install.sh: {error}"))?;
        let result = Command::new("bash")
            .arg(&script_path)
            .output()
            .map_err(|error| format!("update failed: {error}"));
        let _ = std::fs::remove_file(&script_path);
        result
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| format!("{error}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(format!("update failed: {}", detail.trim()));
    }
    RELAUNCH_ON_EXIT.store(true, Ordering::Relaxed);
    Ok(())
}

pub fn relaunch_on_exit() -> bool {
    RELAUNCH_ON_EXIT.load(Ordering::Relaxed)
}

fn is_default_install(exe: &Path, home: &Path) -> bool {
    if cfg!(target_os = "macos") {
        exe.starts_with("/Applications/Muxflow.app")
    } else {
        exe.starts_with(home.join(".local/lib/muxflow"))
    }
}

fn fetch_manifest(url: &str) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(TIMEOUT))
        .build()
        .into();
    agent
        .get(url)
        .call()
        .map_err(|error| format!("update check failed: {error}"))?
        .body_mut()
        .with_config()
        .limit(MANIFEST_LIMIT_BYTES)
        .read_to_string()
        .map_err(|error| format!("update check failed: {error}"))
}

fn evaluate(
    running: (u64, u64, u64),
    running_tag: Option<&str>,
    body: &str,
) -> Result<Option<AvailableUpdate>, String> {
    let manifest: Manifest = serde_json::from_str(body)
        .map_err(|error| format!("unreadable update manifest: {error}"))?;
    let published = parse_version(&manifest.version)
        .ok_or_else(|| format!("unreadable update version: {:?}", manifest.version))?;
    if !manifest.url.starts_with(RELEASE_PAGE_PREFIX) {
        return Err("update manifest points outside the Muxflow releases".into());
    }
    // RCs and stable builds carry the same numeric package version.
    let is_rc = |tag: &str| tag.contains("-rc.");
    if manifest.tag.as_deref().is_some_and(is_rc) {
        return Ok(None);
    }
    let newer = published > running || (published == running && running_tag.is_some_and(is_rc));
    Ok(newer.then_some(AvailableUpdate {
        version: manifest.version,
        // The version is the last check's answer; the destination stays current
        // even if another release is published before the next successful check.
        url: LATEST_RELEASE_URL.into(),
    }))
}

/// A strict `X.Y.Z`: the only shape set-version.sh writes.
fn parse_version(value: &str) -> Option<(u64, u64, u64)> {
    let mut parts = value.split('.');
    let mut next = || -> Option<u64> {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str, url: &str) -> String {
        serde_json::json!({
            "version": version,
            "url": url,
            "install_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        })
        .to_string()
    }

    const PAGE: &str = "https://github.com/gal064/muxflow/releases/tag/v0.2.0";

    #[test]
    fn only_a_copy_in_the_default_location_updates_itself() {
        let home = Path::new("/home/user");
        let installed = if cfg!(target_os = "macos") {
            "/Applications/Muxflow.app/Contents/MacOS/Muxflow"
        } else {
            "/home/user/.local/lib/muxflow/muxflow"
        };
        assert!(is_default_install(Path::new(installed), home));
        assert!(!is_default_install(
            Path::new("/home/user/dev/muxflow/target/debug/muxflow"),
            home
        ));
    }

    #[test]
    fn a_newer_release_links_to_latest_even_when_the_manifest_pins_a_tag() {
        assert_eq!(
            evaluate((0, 1, 0), None, &manifest("0.2.0", PAGE)).unwrap(),
            Some(AvailableUpdate {
                version: "0.2.0".into(),
                url: LATEST_RELEASE_URL.into()
            })
        );
        assert!(
            evaluate((0, 1, 9), None, &manifest("0.1.10", PAGE))
                .unwrap()
                .is_some()
        );
        assert!(
            evaluate((1, 9, 9), None, &manifest("2.0.0", PAGE))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn the_same_or_an_older_release_offers_nothing() {
        assert_eq!(
            evaluate((0, 2, 0), None, &manifest("0.2.0", PAGE)).unwrap(),
            None
        );
        assert_eq!(
            evaluate((0, 3, 0), None, &manifest("0.2.0", PAGE)).unwrap(),
            None
        );
        assert_eq!(
            evaluate((0, 1, 10), None, &manifest("0.1.9", PAGE)).unwrap(),
            None
        );
    }

    #[test]
    fn stable_replaces_only_an_rc_at_the_same_version() {
        let stable = serde_json::json!({
            "version": "0.2.0", "tag": "v0.2.0-ios", "url": format!("{PAGE}-ios"),
            "install_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        })
        .to_string();
        let offered = |tag| evaluate((0, 2, 0), Some(tag), &stable).unwrap().is_some();
        assert!(offered("v0.2.0-rc.3"));
        assert!(offered("v0.2.0-rc.3-ios-internal"));
        assert!(!offered("v0.2.0"));
        assert!(!offered("v0.2.0-ios"));
        assert!(!offered("v0.2.0-ios-internal"));
        assert_eq!(
            evaluate((0, 2, 1), Some("v0.2.1-rc.1"), &stable).unwrap(),
            None
        );
    }

    #[test]
    fn a_published_rc_is_never_offered() {
        let rc = serde_json::json!({
            "version": "0.2.0", "tag": "v0.2.0-rc.2", "url": format!("{PAGE}-rc.2"),
            "install_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        })
        .to_string();
        assert_eq!(evaluate((0, 1, 9), None, &rc).unwrap(), None);
        assert_eq!(evaluate((0, 2, 0), Some("v0.2.0-rc.1"), &rc).unwrap(), None);
    }

    #[test]
    fn a_link_outside_the_muxflow_releases_is_refused() {
        for url in [
            "https://example.com/muxflow",
            "http://github.com/gal064/muxflow/releases/tag/v0.2.0",
            "https://github.com/gal064/muxflow-evil/releases/tag/v0.2.0",
            "https://github.com.evil.example/gal064/muxflow/releases/",
        ] {
            assert!(
                evaluate((0, 1, 0), None, &manifest("0.2.0", url)).is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn only_a_strict_version_is_understood() {
        for version in [
            "0.2",
            "0.2.0.1",
            "v0.2.0",
            "0.2.0-rc.1",
            "0.2.x",
            "",
            "0..1",
            "+1.0.0",
        ] {
            assert!(
                evaluate((0, 1, 0), None, &manifest(version, PAGE)).is_err(),
                "{version}"
            );
        }
        assert!(evaluate((0, 1, 0), None, "not json").is_err());
        assert!(evaluate((0, 1, 0), None, r#"{"version":"0.2.0"}"#).is_err());
    }
}
