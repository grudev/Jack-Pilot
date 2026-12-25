//! The program itself: `jack-pilot run` with a state folder of its own.

use std::fs::Permissions;
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use jack_pilot::state::NO_BACKUP_MARK;
use serde_json::json;

/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(60);

struct Daemon {
    child: Child,
    said: mpsc::Receiver<String>,
}

impl Daemon {
    fn start(dir: &Path, addresses: &[&str], port: u16) -> Self {
        let config = json!({
            "version": 1,
            "listen": {"interfaces": [], "addresses": addresses},
            "port": port,
        });
        let file = dir.join("config.json");
        std::fs::write(&file, config.to_string()).unwrap();
        std::fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_jack-pilot"))
            .args(["run", "--state"])
            .arg(dir)
            // So that a mistake here cannot reach the real folder either.
            .env("HOME", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (tell, said) = mpsc::channel();
        let out = child.stdout.take().unwrap();
        std::thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(out).read_line(&mut line).unwrap();
            let _ = tell.send(line);
        });
        Self { child, said }
    }

    /// The line that says where it listens. Empty if it ended without one.
    fn said(&self) -> String {
        self.said.recv_timeout(PATIENCE).unwrap()
    }

    fn signal(&self, signal: i32) {
        // SAFETY: it only sends a signal, to a child that has not been waited for.
        assert_eq!(unsafe { libc::kill(self.child.id() as i32, signal) }, 0);
    }

    /// Waits for the end. Returns whether it was a good one, and what is on stderr.
    fn end(mut self) -> (bool, String) {
        let deadline = Instant::now() + PATIENCE;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "it does not end");
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut errors = String::new();
        let mut stderr = self.child.stderr.take().unwrap();
        stderr.read_to_string(&mut errors).unwrap();
        (status.success(), errors)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// With the mark that `tmutil` would leave, so that the daemon never starts it here.
fn private_tempdir() -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    let private = builder.permissions(Permissions::from_mode(0o700));
    let dir = private.tempdir().unwrap();
    let mut mark = Command::new("/usr/bin/xattr");
    mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
    assert!(mark.arg(dir.path()).status().unwrap().success());
    dir
}

fn free_port() -> u16 {
    let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    free.local_addr().unwrap().port()
}

#[test]
fn net_listens_only_on_named_addresses() {
    let (dir, port) = (private_tempdir(), free_port());
    let daemon = Daemon::start(dir.path(), &["127.0.0.1", "::1"], port);
    let expected = format!("listening on 127.0.0.1:{port}, [::1]:{port}\n");
    assert_eq!(daemon.said(), expected);

    let pid = daemon.child.id().to_string();
    let out = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-p", &pid, "-iTCP", "-sTCP:LISTEN"])
        .output()
        .unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    // The first line has the titles, and the address is the last but one word.
    let listening = out.lines().skip(1).map(|line| {
        let mut words = line.split_whitespace().rev();
        assert_eq!(words.next(), Some("(LISTEN)"), "{out}");
        words.next().unwrap().to_string()
    });
    let mut listening: Vec<_> = listening.collect();
    listening.sort();
    // This also fails if `lsof` shows nothing at all.
    let expected = [format!("127.0.0.1:{port}"), format!("[::1]:{port}")];
    assert_eq!(listening, expected, "{out}");
    assert!(!out.contains("*:"), "{out}");
}

fn stops_cleanly_on(signal: i32) {
    let (dir, port) = (private_tempdir(), free_port());
    let daemon = Daemon::start(dir.path(), &["127.0.0.1"], port);
    assert_eq!(daemon.said(), format!("listening on 127.0.0.1:{port}\n"));
    drop(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap());
    daemon.signal(signal);
    let (good, errors) = daemon.end();
    assert!(good, "{errors}");
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
}

#[test]
fn net_stops_cleanly_on_sigterm() {
    stops_cleanly_on(libc::SIGTERM);
}

#[test]
fn net_stops_cleanly_on_sigint() {
    stops_cleanly_on(libc::SIGINT);
}

#[test]
fn net_refuses_exposed_addresses_at_start() {
    // All at once, because a start can take a while.
    let started = ["0.0.0.0", "::", "203.0.113.9"].map(|addr| {
        let dir = private_tempdir();
        let daemon = Daemon::start(dir.path(), &["127.0.0.1", addr], free_port());
        (addr, daemon, dir)
    });
    for (addr, daemon, _dir) in started {
        assert_eq!(daemon.said(), "", "{addr}: it must not listen at all");
        let (good, errors) = daemon.end();
        assert!(!good, "{addr}");
        assert!(errors.contains("is public or stands for all"), "{errors}");
    }
}
