//! W110: the resident worker daemon's lifecycle and relay regression
//! suite.
//!
//! The daemon runs in a child process (the helper test below, re-invoked
//! through `current_exe`), so idle-exit and root-gone-exit are observed
//! as real process exits. The worker is a tiny shell script that speaks
//! the version handshake and echoes its stdin, which exercises the real
//! socket handshake and both relay directions without a rustc session.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use smelt_engine::Pool;
use smelt_engine::daemon::{
    DAEMON_POOL, DAEMON_POOL_MAX, DaemonSpec, pool_target, reachable, serve, socket_path,
};
use smelt_engine::proto::{Job, PROTO_VERSION};

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-daemon-w110-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_driver(dir: &Path) -> PathBuf {
    let driver = dir.join("fake-driver");
    let script = format!(
        "#!/bin/sh\n\
         if [ -n \"$SMELT_W110_PIDFILE\" ]; then echo \"$$\" >> \"$SMELT_W110_PIDFILE\"; fi\n\
         printf 'version {PROTO_VERSION}\\n'\n\
         exec cat\n"
    );
    fs::write(&driver, script).unwrap();
    let mut permissions = fs::metadata(&driver).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&driver, permissions).unwrap();
    driver
}

fn spec_for(dir: &Path, driver: &Path, idle: Duration, pool: usize) -> DaemonSpec {
    let arena_dir = dir.join("root/target/smelt");
    fs::create_dir_all(&arena_dir).unwrap();
    let arena = arena_dir.join("arena.cas");
    let socket = dir.join("daemon.sock");
    DaemonSpec {
        driver: driver.to_path_buf(),
        arena,
        incremental: arena_dir.join("incremental"),
        socket,
        pool,
        idle,
    }
}

struct Daemon {
    child: Option<Child>,
    status: Option<ExitStatus>,
}

impl Daemon {
    fn spawn(spec: &DaemonSpec, pidfile: Option<&Path>) -> Self {
        let exe = std::env::current_exe().unwrap();
        let mut command = Command::new(exe);
        command
            .arg("--exact")
            .arg("daemon_child_helper")
            .arg("--nocapture")
            .env("SMELT_W110_DAEMON_CHILD", "1")
            .env("SMELT_W110_DRIVER", &spec.driver)
            .env("SMELT_W110_ARENA", &spec.arena)
            .env("SMELT_W110_INCREMENTAL", &spec.incremental)
            .env("SMELT_W110_SOCKET", &spec.socket)
            .env("SMELT_W110_POOL", spec.pool.to_string())
            .env("SMELT_W110_IDLE_MS", spec.idle.as_millis().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(pidfile) = pidfile {
            command.env("SMELT_W110_PIDFILE", pidfile);
        }
        let child = command.spawn().unwrap();
        Self {
            child: Some(child),
            status: None,
        }
    }

    fn try_wait(&mut self) -> Option<ExitStatus> {
        if let Some(status) = self.status {
            return Some(status);
        }
        let status = self.child.as_mut()?.try_wait().unwrap()?;
        self.child = None;
        self.status = Some(status);
        Some(status)
    }

    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The helper test body run by the daemon child process. In a normal test
/// run the marker is absent and this is a no-op.
#[test]
fn daemon_child_helper() {
    if std::env::var_os("SMELT_W110_DAEMON_CHILD").is_none() {
        return;
    }
    let env = |name: &str| std::env::var(name).unwrap();
    let spec = DaemonSpec {
        driver: PathBuf::from(env("SMELT_W110_DRIVER")),
        arena: PathBuf::from(env("SMELT_W110_ARENA")),
        incremental: PathBuf::from(env("SMELT_W110_INCREMENTAL")),
        socket: PathBuf::from(env("SMELT_W110_SOCKET")),
        pool: env("SMELT_W110_POOL").parse().unwrap(),
        idle: Duration::from_millis(env("SMELT_W110_IDLE_MS").parse().unwrap()),
    };
    if let Err(error) = serve(&spec) {
        panic!("daemon serve failed: {error}");
    }
}

fn expected_handshake() -> String {
    format!("version {PROTO_VERSION}")
}

fn read_handshake(stream: &UnixStream) -> String {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    line.trim_end().to_owned()
}

fn wait_handshake(socket: &Path, timeout: Duration) -> UnixStream {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(stream) = UnixStream::connect(socket)
            && stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .is_ok()
        {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() {
                assert_eq!(line.trim_end(), expected_handshake());
                return stream;
            }
        }
        assert!(
            Instant::now() < deadline,
            "daemon socket {} never answered the handshake",
            socket.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn echo_connection(socket: &Path, payload: &[u8]) {
    let stream = UnixStream::connect(socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    assert_eq!(read_handshake(&stream), expected_handshake());
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let owned = payload.to_vec();
    let mut writer = stream;
    let writer_thread = std::thread::spawn(move || {
        writer.write_all(&owned).unwrap();
        writer.shutdown(Shutdown::Write).unwrap();
        writer
    });
    let mut got = Vec::new();
    reader.read_to_end(&mut got).unwrap();
    let _writer = writer_thread.join().unwrap();
    assert_eq!(got.len(), payload.len(), "echoed byte count");
    assert_eq!(got, payload, "relayed bytes match");
}

fn read_pids(path: &Path) -> Vec<u32> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

fn wait_for_pids(path: &Path, timeout: Duration) -> Vec<u32> {
    let deadline = Instant::now() + timeout;
    loop {
        let pids = read_pids(path);
        if !pids.is_empty() {
            return pids;
        }
        assert!(
            Instant::now() < deadline,
            "the fake worker never recorded its pid"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_pid_count(path: &Path, count: usize, timeout: Duration) -> Vec<u32> {
    let deadline = Instant::now() + timeout;
    loop {
        let pids = read_pids(path);
        if pids.len() >= count {
            return pids;
        }
        assert!(
            Instant::now() < deadline,
            "expected {count} worker pids, saw {}",
            pids.len()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn open_connected(socket: &Path) -> UnixStream {
    let stream = UnixStream::connect(socket).unwrap();
    assert_eq!(read_handshake(&stream), expected_handshake());
    stream
}

fn process_alive(pid: u32) -> bool {
    let Ok(raw) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only probes whether the process exists.
    unsafe { libc::kill(raw, 0) == 0 }
}

fn wait_until_dead(pids: &[u32], timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if pids.iter().all(|&pid| !process_alive(pid)) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "worker processes survived daemon exit: {pids:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_exit(daemon: &mut Daemon, timeout: Duration) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = daemon.try_wait() {
            return status;
        }
        assert!(Instant::now() < deadline, "daemon did not exit in time");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from((index * 31 + usize::from(seed)) % 251).unwrap())
        .collect()
}

#[test]
fn handshake_and_relay_survive_repeated_and_concurrent_connections() {
    let dir = scratch("relay");
    let driver = write_driver(&dir);
    let spec = spec_for(&dir, &driver, Duration::from_secs(30), 1);
    let mut daemon = Daemon::spawn(&spec, None);
    let ready = wait_handshake(&spec.socket, Duration::from_secs(5));
    drop(ready);

    for round in 0..12_u8 {
        echo_connection(
            &spec.socket,
            &payload(32 * 1024 + usize::from(round), round),
        );
    }

    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..6_u8)
            .map(|seed| {
                let socket = spec.socket.clone();
                scope.spawn(move || {
                    echo_connection(&socket, &payload(64 * 1024, seed));
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
    });

    daemon.kill();
    let _ = fs::remove_file(&spec.socket);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_stale_socket_file_is_replaced() {
    let dir = scratch("stale");
    let driver = write_driver(&dir);
    let spec = spec_for(&dir, &driver, Duration::from_secs(30), 1);
    let stale = UnixListener::bind(&spec.socket).unwrap();
    drop(stale);
    assert!(spec.socket.exists(), "the stale socket file is left behind");

    let mut daemon = Daemon::spawn(&spec, None);
    let ready = wait_handshake(&spec.socket, Duration::from_secs(5));
    drop(ready);
    assert!(
        reachable(&spec.socket),
        "the daemon replaced the stale socket"
    );
    echo_connection(&spec.socket, b"after the stale socket");

    daemon.kill();
    let _ = fs::remove_file(&spec.socket);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_daemons_leave_exactly_one_listener() {
    let dir = scratch("race");
    let driver = write_driver(&dir);
    let spec = spec_for(&dir, &driver, Duration::from_secs(30), 1);
    let stale = UnixListener::bind(&spec.socket).unwrap();
    drop(stale);

    let mut daemons: Vec<Daemon> = (0..6).map(|_| Daemon::spawn(&spec, None)).collect();
    let deadline = Instant::now() + Duration::from_secs(10);
    let exited = loop {
        let mut statuses = Vec::new();
        let mut running = 0;
        for daemon in &mut daemons {
            match daemon.try_wait() {
                Some(status) => statuses.push(status),
                None => running += 1,
            }
        }
        if running == 1 && statuses.len() == 5 {
            break statuses;
        }
        assert!(
            Instant::now() < deadline,
            "expected one winning daemon and five exiting racers, {running} still running"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    for status in exited {
        assert!(status.success(), "a losing racer exits cleanly: {status:?}");
    }

    let ready = wait_handshake(&spec.socket, Duration::from_secs(5));
    drop(ready);
    echo_connection(&spec.socket, b"the winner still serves");
    for daemon in &mut daemons {
        daemon.kill();
    }
    let _ = fs::remove_file(&spec.socket);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn idle_exit_cleans_up_the_retained_workers() {
    let dir = scratch("idle");
    let driver = write_driver(&dir);
    let pidfile = dir.join("pids");
    let spec = spec_for(&dir, &driver, Duration::from_millis(250), 1);
    let mut daemon = Daemon::spawn(&spec, Some(&pidfile));
    let ready = wait_handshake(&spec.socket, Duration::from_secs(5));
    drop(ready);
    wait_for_pids(&pidfile, Duration::from_secs(5));

    let status = wait_exit(&mut daemon, Duration::from_secs(5));
    assert!(status.success(), "idle daemon exits cleanly: {status:?}");
    assert!(!spec.socket.exists(), "idle exit removes its socket");
    wait_until_dead(&read_pids(&pidfile), Duration::from_secs(3));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn root_gone_exit_cleans_up_the_retained_workers() {
    let dir = scratch("root-gone");
    let driver = write_driver(&dir);
    let pidfile = dir.join("pids");
    let spec = spec_for(&dir, &driver, Duration::from_secs(30), 1);
    let mut daemon = Daemon::spawn(&spec, Some(&pidfile));
    let ready = wait_handshake(&spec.socket, Duration::from_secs(5));
    drop(ready);
    wait_for_pids(&pidfile, Duration::from_secs(5));

    fs::remove_dir_all(spec.arena.parent().unwrap()).unwrap();
    let status = wait_exit(&mut daemon, Duration::from_secs(5));
    assert!(
        status.success(),
        "root-gone daemon exits cleanly: {status:?}"
    );
    assert!(!spec.socket.exists(), "root-gone exit removes its socket");
    wait_until_dead(&read_pids(&pidfile), Duration::from_secs(3));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pool_falls_back_when_a_daemon_never_answers_the_handshake() {
    let dir = scratch("fallback");
    let driver = write_driver(&dir);
    let spec = spec_for(&dir, &driver, Duration::from_secs(30), 1);
    let socket = socket_path(&spec.arena);
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let _ = fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    let stall = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        std::thread::sleep(Duration::from_millis(1300));
        drop(stream);
    });

    let mut pool = Pool::new(&spec.driver, &spec.arena, &spec.incremental, 1);
    let job = Job {
        args: Vec::new(),
        sources: BTreeMap::new(),
        outputs: Vec::new(),
        plugin: None,
        env: BTreeMap::new(),
        incremental: false,
    };
    let sent = pool.send(0, &job);
    assert!(
        sent.is_ok(),
        "the pool falls back to its own worker: {sent:?}"
    );
    let _ = pool.shutdown();
    stall.join().unwrap();
    let _ = fs::remove_file(&socket);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn socket_path_is_stable_per_arena() {
    let dir = scratch("socket-path");
    let first = socket_path(&dir.join("a/target/smelt/arena.cas"));
    let same = socket_path(&dir.join("a/target/smelt/arena.cas"));
    let other = socket_path(&dir.join("b/target/smelt/arena.cas"));
    assert_eq!(first, same, "the same arena names one socket");
    assert_ne!(first, other, "two roots never share a socket");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pool_target_tracks_demand_within_bounds() {
    assert_eq!(pool_target(0), DAEMON_POOL);
    assert_eq!(pool_target(1), DAEMON_POOL);
    assert_eq!(pool_target(3), 3);
    assert_eq!(pool_target(usize::MAX), DAEMON_POOL_MAX);
}

#[test]
fn prewarm_is_capped_to_the_bounded_stack() {
    let dir = scratch("prewarm-cap");
    let driver = write_driver(&dir);
    let pidfile = dir.join("pids");
    let spec = spec_for(&dir, &driver, Duration::from_secs(30), 99);
    let mut daemon = Daemon::spawn(&spec, Some(&pidfile));
    wait_for_pid_count(&pidfile, DAEMON_POOL_MAX, Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        read_pids(&pidfile).len(),
        DAEMON_POOL_MAX,
        "the idle stack stays bounded at the cap"
    );
    daemon.kill();
    let _ = fs::remove_file(&spec.socket);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_parallel_burst_grows_the_ready_stack_to_its_demand() {
    let dir = scratch("demand");
    let driver = write_driver(&dir);
    let pidfile = dir.join("pids");
    let spec = spec_for(&dir, &driver, Duration::from_secs(30), 1);
    let mut daemon = Daemon::spawn(&spec, Some(&pidfile));
    wait_for_pid_count(&pidfile, 1, Duration::from_secs(5));

    let first: Vec<UnixStream> = (0..3).map(|_| open_connected(&spec.socket)).collect();
    wait_for_pid_count(&pidfile, 3, Duration::from_secs(5));
    drop(first);
    wait_for_pid_count(&pidfile, 6, Duration::from_secs(5));

    let second: Vec<UnixStream> = (0..3).map(|_| open_connected(&spec.socket)).collect();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        read_pids(&pidfile).len(),
        6,
        "the next parallel burst attaches to the prewarmed stack"
    );
    drop(second);
    wait_for_pid_count(&pidfile, 9, Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(read_pids(&pidfile).len(), 9);

    daemon.kill();
    let _ = fs::remove_file(&spec.socket);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn concurrent_refills_never_spawn_workers_past_the_target() {
    let dir = scratch("refill");
    let driver = write_driver(&dir);
    let pidfile = dir.join("pids");
    let spec = spec_for(&dir, &driver, Duration::from_secs(30), DAEMON_POOL_MAX);
    let mut daemon = Daemon::spawn(&spec, Some(&pidfile));
    wait_for_pid_count(&pidfile, DAEMON_POOL_MAX, Duration::from_secs(5));

    let burst: Vec<UnixStream> = (0..6).map(|_| open_connected(&spec.socket)).collect();
    wait_for_pid_count(&pidfile, DAEMON_POOL_MAX + 2, Duration::from_secs(5));
    drop(burst);
    let expected = DAEMON_POOL_MAX + 2 + DAEMON_POOL_MAX;
    wait_for_pid_count(&pidfile, expected, Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        read_pids(&pidfile).len(),
        expected,
        "each closing connection reserves at most one refill slot"
    );

    daemon.kill();
    let _ = fs::remove_file(&spec.socket);
    let _ = fs::remove_dir_all(&dir);
}
