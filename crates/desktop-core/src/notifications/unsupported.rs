use phase0_core::NotificationRoute;
use serde::Serialize;
use std::{path::PathBuf, sync::Arc};

use super::ActivationSink;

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
        _tag: &str,
        _title: &str,
        _body: &str,
        _route: NotificationRoute,
        _request_action: bool,
        _present_in_foreground: bool,
    ) -> Result<NotificationReceipt, String> {
        Err(UNIMPLEMENTED.into())
    }

    pub fn withdraw(&self, _tag: &str) {}

    pub fn send_test_notification(&self) -> Result<NotificationReceipt, String> {
        Err(UNIMPLEMENTED.into())
    }

    /// Nothing to ask for: only macOS has a permission prompt.
    pub fn request_authorization(&self) {}

    /// The same word the other two backends use for "there is nothing here to
    /// grant" — the UI has one branch for it rather than a platform check.
    pub fn authorization_status(&self) -> Result<String, String> {
        Ok("unsupported".into())
    }
}

const UNIMPLEMENTED: &str =
    "native notification activation is not implemented on this platform yet";
