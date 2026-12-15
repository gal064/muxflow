use phase0_core::NotificationRoute;
use serde::Serialize;
use std::{
    path::PathBuf,
    process::Command,
    sync::Arc,
    sync::atomic::{AtomicU32, Ordering},
};

use super::{ActivationSink, TEST_BODY, TEST_TITLE};

static NEXT_RECEIPT: AtomicU32 = AtomicU32::new(1);

#[derive(Clone)]
pub struct NativeNotifications;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationReceipt {
    pub id: u32,
    pub actionable: bool,
}

impl NativeNotifications {
    pub fn new(_activation: Arc<dyn ActivationSink>, _data_dir: Option<PathBuf>) -> Self {
        Self
    }

    pub fn notify(
        &self,
        tag: &str,
        title: &str,
        body: &str,
        _route: NotificationRoute,
        _request_action: bool,
        _present_in_foreground: bool,
    ) -> Result<NotificationReceipt, String> {
        show_toast(tag, title, body)?;
        Ok(NotificationReceipt {
            id: NEXT_RECEIPT.fetch_add(1, Ordering::Relaxed),
            // Portable desktop toasts do not have a registered COM activator.
            // Keep the receipt honest until the installer registers one.
            actionable: false,
        })
    }

    pub fn withdraw(&self, tag: &str) {
        let _ = run_toast_script(WITHDRAW_SCRIPT, tag, "", "");
    }

    pub fn send_test_notification(&self) -> Result<NotificationReceipt, String> {
        show_toast("muxflow-test", TEST_TITLE, TEST_BODY)?;
        Ok(NotificationReceipt {
            id: NEXT_RECEIPT.fetch_add(1, Ordering::Relaxed),
            actionable: false,
        })
    }

    pub fn request_authorization(&self) {}

    pub fn authorization_status(&self) -> Result<String, String> {
        Ok("authorized".into())
    }
}

const SHOW_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$title = [System.Security.SecurityElement]::Escape($env:MUXFLOW_TOAST_TITLE)
$body = [System.Security.SecurityElement]::Escape($env:MUXFLOW_TOAST_BODY)
$tag = $env:MUXFLOW_TOAST_TAG
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument
$xml.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$title</text><text>$body</text></binding></visual></toast>")
$toast = [Windows.UI.Notifications.ToastNotification, Windows.UI.Notifications, ContentType = WindowsRuntime]::new($xml)
$toast.Tag = $tag
$toast.Group = 'muxflow'
$notifier = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]::CreateToastNotifier('Muxflow')
$notifier.Show($toast)
"#;

const WITHDRAW_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$history = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]::History
try { $history.Remove($env:MUXFLOW_TOAST_TAG, 'muxflow') } catch {}
"#;

/// Toast tags are limited to 16 characters; keep a stable, distinct key.
fn toast_tag(tag: &str) -> String {
    if tag.len() <= 16 {
        tag.to_owned()
    } else {
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for byte in tag.bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{:016x}", hash)
    }
}

fn run_toast_script(
    script: &'static str,
    tag: &str,
    title: &str,
    body: &str,
) -> Result<(), String> {
    let mut command = Command::new("powershell.exe");
    crate::platform::hide_console(&mut command);
    let status = command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .env("MUXFLOW_TOAST_TAG", toast_tag(tag))
        .env("MUXFLOW_TOAST_TITLE", title)
        .env("MUXFLOW_TOAST_BODY", body)
        .status()
        .map_err(|error| format!("could not start Windows notification service: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Windows notification service exited with {status}"))
    }
}

/// Uses the WinRT toast API through the PowerShell that ships with Windows.
/// Environment variables carry the user text so shell quoting cannot turn a
/// notification payload into PowerShell source code.
fn show_toast(tag: &str, title: &str, body: &str) -> Result<(), String> {
    run_toast_script(SHOW_SCRIPT, tag, title, body)
}

#[cfg(test)]
mod tests {
    use super::super::PERMISSION_STATUSES;

    #[test]
    fn windows_notification_status_is_supported_by_the_frontend_vocabulary() {
        assert!(PERMISSION_STATUSES.contains(&"authorized"));
    }
}
