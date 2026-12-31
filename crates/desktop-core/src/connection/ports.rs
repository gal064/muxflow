//! Local port forwards from SSH hosts: the native half of the Ports tab.
//!
//! Each forward is its own `ssh -N -L` process, not a forward added to the
//! control master. A master forward outlives the client that asked for it,
//! needs a separate `-O cancel`, and vanishes silently when the master resets;
//! a dedicated process is removed by ending it and fails where it can be seen.
//! The price is one key-auth handshake per forward, the same trade the bulk
//! lane already makes.
//!
//! Nothing here is persisted. Forwards live exactly as long as this process:
//! see [`GUARD_SCRIPT`] for how that holds even through `kill -9`.

#[cfg(not(windows))]
use std::process::ChildStdin;
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read},
    process::{Child, ChildStderr, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
};

use serde::Serialize;

use crate::platform::EventSink;

use super::{ConnectionSpec, acquire_control_master, transport::ssh_base};

/// How `ssh -v` reports our listener, bound or not. Only our own port counts:
/// the host's ssh config may add `LocalForward`s that ssh also binds (or fails
/// to, when the control master already holds them), and those must neither
/// make a forward `active` nor fail it. That is also why there is no
/// `ExitOnForwardFailure`: it would fail a forward over a port nobody typed.
fn listening_line(local_port: u16) -> String {
    format!("Local forwarding listening on 127.0.0.1 port {local_port}.")
}

fn bind_failure_prefix(local_port: u16) -> String {
    format!("bind [127.0.0.1]:{local_port}: ")
}

/// Lines of ssh's own diagnostics kept for a failed forward's message.
const DIAGNOSTIC_LINES: usize = 3;
const DIAGNOSTIC_LINE_CHARS: usize = 300;

/// Ties the forward's lifetime to a pipe this process holds.
///
/// The wrapper's stdin is a pipe whose only write end lives in Muxflow. The OS
/// closes it however Muxflow ends — quit, crash or `kill -9` — and the watcher
/// then kills ssh within milliseconds. Removing a forward takes the same path:
/// drop the pipe. Portable across Linux and macOS, unlike `PR_SET_PDEATHSIG`.
///
/// The watcher reads a duplicate (fd 3) because a non-interactive shell gives
/// an asynchronous list `/dev/null` as stdin unless it is redirected
/// explicitly. When ssh exits on its own, the watcher subshell is ended and its
/// `cat` lingers only until Muxflow drops the pipe for the failed forward.
///
/// Once both are started, the wrapper's own stderr goes to `/dev/null`: ssh
/// keeps the pipe it inherited, while the shell's job notices — macOS `sh`
/// reports the killed watcher as "Terminated: 15" — never reach the error a
/// failed forward shows.
#[cfg(not(windows))]
const GUARD_SCRIPT: &str = r#"exec 3<&0
"$@" </dev/null 3<&- &
forward=$!
( cat >/dev/null; kill "$forward" 2>/dev/null ) <&3 >/dev/null 2>&1 &
watch=$!
exec 3<&- 2>/dev/null
wait "$forward"
status=$?
kill "$watch" 2>/dev/null
exit "$status""#;

#[cfg(not(windows))]
struct ForwardGuard(ChildStdin);

#[cfg(windows)]
struct ForwardGuard {
    _job: win_job::JobGuard,
}

#[cfg(windows)]
mod win_job {
    use std::{ffi::c_void, io, os::windows::io::AsRawHandle, process::Child, ptr};

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            info_class: u32,
            info: *const c_void,
            info_len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    /// Owns an anonymous Windows Job Object configured with
    /// `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Dropping it — or terminating
    /// Muxflow itself — closes the handle and ends every assigned process.
    pub(super) struct JobGuard(*mut c_void);

    // Safety: Windows kernel handles are process-wide and safe to send/drop
    // from any thread; JobGuard is never aliased mutably across threads.
    unsafe impl Send for JobGuard {}
    unsafe impl Sync for JobGuard {}

    impl JobGuard {
        pub(super) fn new() -> io::Result<Self> {
            let handle = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let guard = Self(handle);
            let mut info: JobObjectExtendedLimitInformation = unsafe { std::mem::zeroed() };
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    guard.0,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&raw const info).cast(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(guard)
        }

        pub(super) fn assign(&self, child: &Child) -> io::Result<()> {
            let ok = unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) };
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ForwardState {
    Starting,
    Active,
    Failed,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PortForward {
    pub profile_id: String,
    pub remote_port: u16,
    pub local_port: u16,
    pub state: ForwardState,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DetectedPort {
    pub port: u16,
    /// Known only for the user's own processes; `ss -p` cannot name others.
    pub process: Option<String>,
}

struct Entry {
    id: u64,
    forward: PortForward,
    /// Lifetime guard. Dropping it ends the forward.
    guard: Option<ForwardGuard>,
}

type Notify = Arc<dyn Fn(&str) + Send + Sync>;

/// Every forward this process owns, across all hosts.
#[derive(Default)]
pub struct PortForwards(Arc<Registry>);

#[derive(Default)]
struct Registry {
    entries: Mutex<Vec<Entry>>,
    next_id: AtomicU64,
}

impl PortForwards {
    /// Ends every forward. The guard pipe would do this anyway when the process
    /// exits; doing it at quit keeps a graceful exit from depending on that.
    pub fn stop_all(&self) {
        self.0.entries.lock().unwrap().clear();
    }
}

impl Registry {
    fn start(
        self: &Arc<Self>,
        profile_id: &str,
        remote_port: u16,
        local_port: u16,
        mut command: Command,
        notify: Notify,
    ) -> Result<(), String> {
        if remote_port == 0 || local_port == 0 {
            return Err("ports must be between 1 and 65535".into());
        }
        let mut entries = self.entries.lock().unwrap();
        // A failed forward is retried by forwarding again, and its local port
        // is free, so failed entries never block a new one.
        entries.retain(|entry| {
            entry.forward.state != ForwardState::Failed
                || (entry.forward.local_port != local_port
                    && !(entry.forward.profile_id == profile_id
                        && entry.forward.remote_port == remote_port))
        });
        if entries.iter().any(|entry| {
            entry.forward.profile_id == profile_id && entry.forward.remote_port == remote_port
        }) {
            return Err(format!("port {remote_port} is already forwarded"));
        }
        if entries
            .iter()
            .any(|entry| entry.forward.local_port == local_port)
        {
            return Err(format!(
                "local port {local_port} is already used by another forward"
            ));
        }
        let (child, guard, stderr) = spawn_forward(&mut command)?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        entries.push(Entry {
            id,
            forward: PortForward {
                profile_id: profile_id.to_owned(),
                remote_port,
                local_port,
                state: ForwardState::Starting,
                error: None,
            },
            guard,
        });
        drop(entries);
        notify(profile_id);
        let registry = Arc::clone(self);
        let owner = profile_id.to_owned();
        if let Err(error) = thread::Builder::new()
            .name("port-forward".into())
            .spawn(move || registry.monitor(id, &owner, local_port, child, stderr, &notify))
        {
            self.entries.lock().unwrap().retain(|entry| entry.id != id);
            return Err(format!("failed to monitor ssh: {error}"));
        }
        Ok(())
    }

    /// Follows one forward's ssh until it exits: `active` once our listener is
    /// bound, `failed` with ssh's own words when the bind is refused or ssh
    /// ends while the forward is still wanted.
    fn monitor(
        &self,
        id: u64,
        profile_id: &str,
        local_port: u16,
        mut child: Child,
        stderr: impl Read,
        notify: &Notify,
    ) {
        let listening = listening_line(local_port);
        let bind_failure = bind_failure_prefix(local_port);
        let mut diagnostics: VecDeque<String> = VecDeque::with_capacity(DIAGNOSTIC_LINES);
        // Split on bytes: a `ProxyCommand` may write anything to stderr, and one
        // non-UTF-8 line must not end the watch.
        for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
            // ssh ends its log lines with `\r\n`.
            let line = String::from_utf8_lossy(&line);
            let line = line.trim();
            if line.starts_with(&bind_failure) {
                // ssh carries on without the forward; failing it drops the
                // guard, which ends ssh.
                if self.fail(id, line.chars().take(DIAGNOSTIC_LINE_CHARS).collect()) {
                    notify(profile_id);
                }
            } else if line.ends_with(&listening) {
                if self.update(id, |forward| {
                    if forward.state == ForwardState::Starting {
                        forward.state = ForwardState::Active;
                    }
                }) {
                    notify(profile_id);
                }
            } else if is_diagnostic(line) {
                if diagnostics.len() == DIAGNOSTIC_LINES {
                    diagnostics.pop_front();
                }
                diagnostics.push_back(line.chars().take(DIAGNOSTIC_LINE_CHARS).collect());
            }
        }
        let status = child.wait();
        let error = if diagnostics.is_empty() {
            match status {
                Ok(status) => format!("ssh exited ({status})"),
                Err(error) => format!("ssh exited: {error}"),
            }
        } else {
            Vec::from(diagnostics).join("; ")
        };
        if self.fail(id, error) {
            notify(profile_id);
        }
    }

    /// Marks a still-wanted forward failed and drops its guard, which ends its
    /// ssh (or releases the guard's lingering `cat` once ssh is gone). A
    /// forward that already failed keeps its first, more specific error.
    fn fail(&self, id: u64, error: String) -> bool {
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };
        entry.guard = None;
        if entry.forward.state == ForwardState::Failed {
            return false;
        }
        entry.forward.state = ForwardState::Failed;
        entry.forward.error = Some(error);
        true
    }

    fn update(&self, id: u64, change: impl FnOnce(&mut PortForward)) -> bool {
        let mut entries = self.entries.lock().unwrap();
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };
        change(&mut entry.forward);
        true
    }

    /// Removes matching forwards; dropping their guards ends their ssh.
    fn stop(&self, matches: impl Fn(&PortForward) -> bool) -> bool {
        let mut entries = self.entries.lock().unwrap();
        let before = entries.len();
        entries.retain(|entry| !matches(&entry.forward));
        entries.len() != before
    }

    fn list(&self) -> Vec<PortForward> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.forward.clone())
            .collect()
    }
}

/// ssh's `-v` output minus the chatter: what is left is what went wrong.
fn is_diagnostic(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty()
        && ![
            "debug",
            "OpenSSH_",
            "Authenticated to",
            "Transferred:",
            "Bytes per second",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
}

fn ssh_parts(connection: &ConnectionSpec) -> Result<(&str, &str, Option<&str>), String> {
    connection.validate()?;
    match connection {
        ConnectionSpec::Ssh {
            profile_id,
            target,
            config_path,
        } => Ok((profile_id, target, config_path.as_deref())),
        ConnectionSpec::Local => Err("port forwarding needs an SSH host".into()),
    }
}

fn forward_command(
    target: &str,
    config_path: Option<&str>,
    remote_port: u16,
    local_port: u16,
) -> Command {
    let mut ssh = ssh_base(config_path);
    ssh.args([
        "-v",
        "-N",
        "-o",
        "ControlMaster=no",
        "-o",
        "ControlPath=none",
        "-L",
    ])
    // One explicit address here: bound as `localhost`, ssh settles for `::1`
    // alone when `127.0.0.1` is taken, and the forward looks healthy while
    // the browser reaches whatever holds the port. The Ports tab opens
    // `127.0.0.1` for the same reason. The far side stays `localhost` so
    // servers bound only to `::1` (Vite and others) are reachable.
    .arg(format!("127.0.0.1:{local_port}:localhost:{remote_port}"))
    .arg(target);
    #[cfg(not(windows))]
    {
        guarded(&ssh)
    }
    #[cfg(windows)]
    {
        ssh
    }
}

#[cfg(not(windows))]
fn guarded(inner: &Command) -> Command {
    let mut command = Command::new("sh");
    crate::platform::hide_console(&mut command);
    command
        .arg("-c")
        .arg(GUARD_SCRIPT)
        .arg("muxflow-port-forward")
        .arg(inner.get_program())
        .args(inner.get_args());
    command
}

#[cfg(not(windows))]
fn spawn_forward(
    command: &mut Command,
) -> Result<(Child, Option<ForwardGuard>, ChildStderr), String> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to start ssh: {error}"))?;
    let guard = child.stdin.take().map(ForwardGuard);
    let stderr = child.stderr.take().expect("stderr is piped");
    Ok((child, guard, stderr))
}

#[cfg(windows)]
fn spawn_forward(
    command: &mut Command,
) -> Result<(Child, Option<ForwardGuard>, ChildStderr), String> {
    let job = win_job::JobGuard::new()
        .map_err(|error| format!("failed to create port-forward job object: {error}"))?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to start ssh: {error}"))?;
    let guard = match job.assign(&child) {
        Ok(()) => Some(ForwardGuard { _job: job }),
        Err(error) => {
            // If ssh already exited before assignment, let monitor() report
            // its diagnostics; otherwise kill it so it cannot outlive Muxflow.
            if matches!(child.try_wait(), Ok(Some(_))) {
                None
            } else {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed to assign ssh to job object: {error}"));
            }
        }
    };
    let stderr = child.stderr.take().expect("stderr is piped");
    Ok((child, guard, stderr))
}

/// Lists listening TCP sockets: `ss` on Linux, `lsof` where there is no `ss`
/// (macOS).
const DETECT_COMMAND: &str = "ss -ltnHp 2>/dev/null || lsof -nP -iTCP -sTCP:LISTEN -Fcn";

/// Parses `ss -ltnHp` or `lsof -Fcn` into the ports worth suggesting:
/// unprivileged, reachable through a loopback forward, one row per port, the
/// user's own processes first.
pub(crate) fn parse_listening_ports(output: &str) -> Vec<DetectedPort> {
    let mut ports: Vec<DetectedPort> = Vec::new();
    let mut lsof_process: Option<String> = None;
    for line in output.lines() {
        let (local, process) = match line.as_bytes().first() {
            // lsof: `p` starts a process, `c` names it, `n` is one of its sockets.
            Some(b'p') => {
                lsof_process = None;
                continue;
            }
            Some(b'c') => {
                lsof_process = Some(line[1..].to_owned());
                continue;
            }
            Some(b'n') => (&line[1..], lsof_process.clone()),
            // ss: State Recv-Q Send-Q Local:Port Peer:Port [Process]
            _ => {
                let Some(local) = line.split_whitespace().nth(3) else {
                    continue;
                };
                let process = line
                    .split_once("users:((\"")
                    .and_then(|(_, rest)| rest.split_once('"'))
                    .map(|(name, _)| name.to_owned());
                (local, process)
            }
        };
        let Some((address, port)) = local.rsplit_once(':') else {
            continue;
        };
        let Ok(port) = port.parse::<u16>() else {
            continue;
        };
        if port < 1024 || !reachable_through_loopback(address) {
            continue;
        }
        match ports.iter_mut().find(|existing| existing.port == port) {
            Some(existing) => {
                if existing.process.is_none() {
                    existing.process = process;
                }
            }
            None => ports.push(DetectedPort { port, process }),
        }
    }
    ports.sort_by_key(|detected| (detected.process.is_none(), detected.port));
    ports
}

fn reachable_through_loopback(address: &str) -> bool {
    let address = address.split('%').next().unwrap_or(address);
    let address = address.trim_start_matches('[').trim_end_matches(']');
    matches!(address, "*" | "0.0.0.0" | "::" | "::1" | "::ffff:127.0.0.1")
        || address.starts_with("127.")
}

fn detect_ports(connection: &ConnectionSpec) -> Result<Vec<DetectedPort>, String> {
    let (_, target, config_path) = ssh_parts(connection)?;
    // Rides the host's control master: one round trip, no new handshake.
    let lease = acquire_control_master(connection)?.ok_or("port detection needs an SSH host")?;
    let mut command = ssh_base(config_path);
    command.arg("-T");
    lease.configure(&mut command, target, config_path)?;
    let output = command
        .arg(target)
        .arg(DETECT_COMMAND)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("failed to run ssh: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "listening ports are unavailable on this host".into()
        } else {
            stderr
        });
    }
    Ok(parse_listening_ports(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

fn emitter(changed: Arc<dyn EventSink>) -> Notify {
    Arc::new(move |profile_id: &str| {
        let _ = changed.send_json(&profile_id);
    })
}

pub fn ports_forward(
    changed: Arc<dyn EventSink>,
    forwards: &PortForwards,
    connection: ConnectionSpec,
    remote_port: u16,
    local_port: u16,
) -> Result<(), String> {
    let (profile_id, target, config_path) = ssh_parts(&connection)?;
    let command = forward_command(target, config_path, remote_port, local_port);
    forwards.0.start(
        profile_id,
        remote_port,
        local_port,
        command,
        emitter(changed),
    )
}

pub fn ports_stop(
    changed: Arc<dyn EventSink>,
    forwards: &PortForwards,
    profile_id: String,
    remote_port: u16,
) {
    if forwards
        .0
        .stop(|forward| forward.profile_id == profile_id && forward.remote_port == remote_port)
    {
        emitter(changed)(&profile_id);
    }
}

pub fn ports_stop_host(changed: Arc<dyn EventSink>, forwards: &PortForwards, profile_id: String) {
    if forwards.0.stop(|forward| forward.profile_id == profile_id) {
        emitter(changed)(&profile_id);
    }
}

pub fn ports_list(forwards: &PortForwards) -> Vec<PortForward> {
    forwards.0.list()
}

pub async fn ports_detect(connection: ConnectionSpec) -> Result<Vec<DetectedPort>, String> {
    crate::platform::spawn_blocking(move || detect_ports(&connection))
        .await
        .map_err(|error| format!("port detection task failed: {error}"))?
}

#[cfg(test)]
#[path = "ports/tests.rs"]
mod tests;
