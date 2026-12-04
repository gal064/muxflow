use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

/// Kills the daemon on any exit path, so a failing assertion does not leave
/// it holding the test harness open.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Callers remove the runtime and state directories as soon as `daemon-stop`
/// returns. The daemon acknowledges the stop before it flushes its counters
/// there, so returning at the acknowledgement let that flush fail their
/// `rm -rf` with "Directory not empty".
#[test]
fn daemon_stop_returns_once_the_daemon_has_exited() {
    // Short, because the daemon's socket has to fit `sockaddr_un::sun_path`.
    let root = if cfg!(target_os = "macos") {
        PathBuf::from("/private/tmp")
    } else {
        PathBuf::from("/tmp")
    }
    .join(format!("ade-stop-{}", uuid::Uuid::new_v4().simple()));
    let home = root.join("home");
    let runtime = root.join("rt");
    fs::create_dir_all(&runtime).unwrap();
    let socket = runtime.join("host.sock");
    let host = |arguments: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_muxflow-host"));
        command
            .args(arguments)
            .env("HOME", &home)
            .env("ADE_HOST_RUNTIME_DIR", &runtime)
            .env_remove("XDG_RUNTIME_DIR")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    };

    let mut daemon = Daemon(host(&["daemon"]).spawn().unwrap());
    let started = (0..200).any(|_| {
        std::thread::sleep(Duration::from_millis(25));
        socket.exists()
    });
    assert!(started, "the fixture daemon never bound its socket");

    assert!(host(&["daemon-stop"]).status().unwrap().success());
    // A zombie's other threads can take a moment more to finish, before the
    // process can be reaped. Its shutdown work, the 100 ms it waits after the
    // acknowledgement and the flush after that, is long done by then.
    let exited = (0..10).any(|_| {
        let exited = daemon.0.try_wait().unwrap().is_some();
        if !exited {
            std::thread::sleep(Duration::from_millis(5));
        }
        exited
    });
    assert!(
        exited,
        "daemon-stop returned while the daemon was still running"
    );
    fs::remove_dir_all(&root).unwrap();
}
