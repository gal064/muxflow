use std::{
    io::{BufRead, BufReader, Read},
    net::{Ipv4Addr, TcpListener},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use uuid::Uuid;

use super::{ConnectionSpec, transport::ssh_base};

const LAUNCHER: &str = include_str!("remote_desktop.sh");

pub enum ViewerEvent {
    Ready { open_url: Option<String> },
    Finished(Result<(), String>),
}

pub struct RemoteDesktop {
    // EOF tells the launcher to clean up, including when the app is killed.
    lease: Option<ChildStdin>,
    events: Receiver<ViewerEvent>,
}

impl RemoteDesktop {
    pub fn start(connection: &ConnectionSpec, label: &str) -> Result<Self, String> {
        connection.validate()?;
        let ConnectionSpec::Ssh {
            target,
            config_path,
            ..
        } = connection
        else {
            return Err("Desktop sharing needs an SSH host.".into());
        };

        // Keep the port bound from allocation through the websockify handoff.
        // Bash receives the listener on fd 2 and moves it before redirecting
        // diagnostics. Its stdin remains available for the cleanup lease.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|error| format!("Could not reserve a viewer port: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| error.to_string())?
            .port();
        let origin = format!("http://127.0.0.1:{port}");
        let ssh = ssh_base(config_path.as_deref());
        let mut child = Command::new("/bin/bash")
            .env_remove("BASH_ENV")
            .args(["-c", LAUNCHER, "muxflow-remote-desktop", &origin])
            .arg(Uuid::new_v4().simple().to_string())
            .arg(target)
            .arg(ssh.get_program())
            .args(ssh.get_args())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(OwnedFd::from(listener)))
            .spawn()
            .map_err(|error| format!("Could not start the desktop viewer: {error}"))?;

        let lease = child.stdin.take();
        let output = child.stdout.take().expect("launcher stdout was piped");
        let (tx, events) = mpsc::channel();
        let label = label.to_owned();
        thread::Builder::new()
            .name("remote-desktop".into())
            .spawn(move || {
                let mut runtime = String::new();
                let _ = BufReader::new(output).read_line(&mut runtime);
                let runtime = runtime.trim();
                let ready = runtime.strip_prefix("/tmp/muxflow-view.").is_some_and(|suffix| {
                    suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                });
                if ready {
                    let viewer = check_tunnel(runtime, &label).and_then(|()| open_viewer(runtime));
                    match viewer {
                        Ok(open_url) => {
                            let _ = tx.send(ViewerEvent::Ready { open_url });
                        }
                        Err(error) => {
                            // The UI drops the lease as soon as it receives the error.
                            let _ = tx.send(ViewerEvent::Finished(Err(error)));
                            let _ = child.wait();
                            return;
                        }
                    }
                }
                let status = child.wait().ok().and_then(|status| status.code());
                let result = match status {
                    Some(0) if ready => Ok(()),
                    Some(10) => Err("noVNC isn’t installed on this computer.".into()),
                    Some(11) => Err("websockify isn’t installed on this computer.".into()),
                    Some(12) => Err(format!("WayVNC isn’t installed on {label}.")),
                    Some(13) => Err(format!("Couldn’t identify a running Wayland desktop on {label}.")),
                    Some(14) => Err(format!("WayVNC couldn’t start on {label}. Check that its Wayland compositor supports WayVNC.")),
                    Some(15) => Err(format!("Couldn’t open the SSH tunnel to {label}.")),
                    Some(17) => Err("Update websockify to 0.11 or later on this computer.".into()),
                    _ => Err("Couldn’t start the local desktop viewer.".into()),
                };
                let _ = tx.send(ViewerEvent::Finished(result));
            })
            .map_err(|error| format!("Could not monitor the desktop viewer: {error}"))?;
        Ok(Self { lease, events })
    }

    pub fn stop(&mut self) {
        self.lease = None;
    }

    pub fn next_event(&self) -> Option<ViewerEvent> {
        self.events.try_recv().ok()
    }
}

fn check_tunnel(runtime: &str, label: &str) -> Result<(), String> {
    let probe = || {
        let mut tunnel = UnixStream::connect(format!("{runtime}/vnc"))?;
        tunnel.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut greeting = [0; 12];
        tunnel.read_exact(&mut greeting)?;
        Ok::<_, std::io::Error>(greeting.starts_with(b"RFB "))
    };
    match probe() {
        Ok(true) => Ok(()),
        _ => Err(format!(
            "Couldn’t reach WayVNC over SSH on {label}. Check that the host allows Unix socket forwarding."
        )),
    }
}

/// The private redirect is a file. Resolve the HTTP browser explicitly so a
/// different application registered for HTML documents does not open it.
#[cfg(target_os = "macos")]
fn open_viewer(runtime: &str) -> Result<Option<String>, String> {
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};

    let browser = NSURL::URLWithString(&NSString::from_str("http://127.0.0.1/"))
        .and_then(|url| NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url))
        .and_then(|url| url.path())
        .ok_or("Couldn’t find the default web browser.")?;
    let opened = Command::new("/usr/bin/open")
        .args([
            "-a",
            &browser.to_string(),
            &format!("{runtime}/viewer.html"),
        ])
        .status()
        .is_ok_and(|status| status.success());
    opened
        .then_some(None)
        .ok_or_else(|| "Couldn’t open the viewer in the default web browser.".into())
}

#[cfg(not(target_os = "macos"))]
fn open_viewer(runtime: &str) -> Result<Option<String>, String> {
    let url = format!("file://{runtime}/viewer.html");
    let default_handler = |program: &str, args: &[&str]| {
        let output = Command::new(program).args(args).output().ok()?;
        let desktop = String::from_utf8(output.stdout).ok()?.trim().to_owned();
        (output.status.success() && desktop.ends_with(".desktop")).then_some(desktop)
    };
    let Some(browser) = default_handler("xdg-settings", &["get", "default-web-browser"]) else {
        return Ok(Some(url));
    };
    if default_handler("xdg-mime", &["query", "default", "text/html"]).as_ref() == Some(&browser) {
        return Ok(Some(url));
    }
    let launched = Command::new("gtk-launch")
        .args(["--", &browser, &url])
        .status()
        .is_ok_and(|status| status.success());
    launched
        .then_some(None)
        .ok_or_else(|| "Couldn’t open the viewer in the default web browser.".into())
}
