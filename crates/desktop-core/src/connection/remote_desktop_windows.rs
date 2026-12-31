//! Remote desktop viewing is not available in the Windows client yet.
//!
//! The viewer launches a local Bash launcher together with noVNC and
//! websockify and reaches the SSH tunnel over a Unix-domain socket. The
//! Windows client talks to remote hosts through Windows OpenSSH, which does
//! not expose that local Unix-socket workflow.

use super::ConnectionSpec;

pub enum ViewerEvent {
    Ready { open_url: Option<String> },
    Finished(Result<(), ViewerError>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerError {
    pub message: String,
    pub install: Option<String>,
}

impl From<String> for ViewerError {
    fn from(message: String) -> Self {
        Self {
            message,
            install: None,
        }
    }
}

pub struct RemoteDesktop;

impl RemoteDesktop {
    pub fn start(_connection: &ConnectionSpec, _label: &str) -> Result<Self, String> {
        Err("Desktop sharing is not available in the Windows client yet.".into())
    }

    pub fn stop(&mut self) {}

    pub fn next_event(&self) -> Option<ViewerEvent> {
        None
    }
}
