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
        title: &str,
        body: &str,
        _route: NotificationRoute,
        _request_action: bool,
        _present_in_foreground: bool,
    ) -> Result<NotificationReceipt, String> {
        show_toast(title, body)?;
        Ok(NotificationReceipt {
            id: NEXT_RECEIPT.fetch_add(1, Ordering::Relaxed),
            // Portable desktop toasts do not have a registered COM activator.
            // Keep the receipt honest until the installer registers one.
            actionable: false,
        })
    }

    pub fn send_test_notification(&self) -> Result<NotificationReceipt, String> {
        show_toast(TEST_TITLE, TEST_BODY)?;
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

/// Uses the WinRT toast API through the PowerShell that ships with Windows.
/// Environment variables carry the user text so shell quoting cannot turn a
/// notification payload into PowerShell source code.
fn show_toast(title: &str, body: &str) -> Result<(), String> {
    let script = r#"
$ErrorActionPreference = 'Stop'
$title = [System.Security.SecurityElement]::Escape($env:MUXFLOW_TOAST_TITLE)
$body = [System.Security.SecurityElement]::Escape($env:MUXFLOW_TOAST_BODY)
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument
$xml.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$title</text><text>$body</text></binding></visual></toast>")
$toast = [Windows.UI.Notifications.ToastNotification, Windows.UI.Notifications, ContentType = WindowsRuntime]::new($xml)
$notifier = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]::CreateToastNotifier('Muxflow')
$notifier.Show($toast)
"#;
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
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

#[cfg(test)]
mod tests {
    use super::super::PERMISSION_STATUSES;

    #[test]
    fn windows_notification_status_is_supported_by_the_frontend_vocabulary() {
        assert!(PERMISSION_STATUSES.contains(&"authorized"));
    }
}
