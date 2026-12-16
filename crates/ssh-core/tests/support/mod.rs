//! Test harness: a throwaway OpenSSH server and an event recorder.
//!
//! The server binds 127.0.0.1 only, accepts only a key generated for the test,
//! and is killed when the `Sshd` value drops. Tests skip (pass with a note)
//! where `sshd` or `ssh-keygen` is not installed.

#![allow(dead_code)]

use std::collections::HashMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ssh_core::{
    BoxFuture, CloseInfo, HostKeyPrompt, KnownHosts, LogLevel, PasswordPrompt, Recording,
    SessionEvents, Stage,
};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(15);

fn find(candidates: &[&str]) -> Option<PathBuf> {
    candidates.iter().map(PathBuf::from).find(|p| p.exists())
}

fn run(cmd: &mut Command) -> bool {
    cmd.stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn keygen(path: &Path, kind: &str) {
    assert!(
        run(Command::new("ssh-keygen")
            .args(["-q", "-t", kind, "-N", "", "-C", "test", "-f"])
            .arg(path)),
        "ssh-keygen failed"
    );
}

pub fn current_user() -> String {
    let out = Command::new("id").arg("-un").output().expect("id -un");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

pub struct Sshd {
    child: Child,
    pub port: u16,
    pub dir: TempDir,
    pub client_key: PathBuf,
    pub user: String,
}

impl Sshd {
    /// `None` when this machine has no OpenSSH server to test against.
    pub fn start() -> Option<Self> {
        let sshd = find(&["/usr/sbin/sshd", "/usr/bin/sshd", "/usr/local/sbin/sshd"])?;
        let sftp = find(&[
            "/usr/libexec/sftp-server",
            "/usr/lib/openssh/sftp-server",
            "/usr/libexec/openssh/sftp-server",
        ])?;
        Command::new("ssh-keygen").arg("-?").output().ok()?;
        let dir = tempfile::tempdir().ok()?;
        let host_key = dir.path().join("host_ed25519");
        let client_key = dir.path().join("client_ed25519");
        keygen(&host_key, "ed25519");
        keygen(&client_key, "ed25519");
        let authorized = dir.path().join("authorized_keys");
        std::fs::copy(client_key.with_extension("pub"), &authorized).ok()?;

        let port = free_port();
        let base = format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\n\
StrictModes no\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n\
AllowTcpForwarding yes\nAllowAgentForwarding yes\nSubsystem sftp {}\n",
            host_key.display(),
            dir.path().join("sshd.pid").display(),
            authorized.display(),
            sftp.display()
        );
        let config = dir.path().join("sshd_config");
        // OpenSSH 9.8+ penalises sources with failed logins, which some tests
        // cause on purpose; older servers do not know the option at all.
        std::fs::write(&config, format!("{base}PerSourcePenalties no\n")).ok()?;
        if !run(Command::new(&sshd).arg("-t").arg("-f").arg(&config)) {
            std::fs::write(&config, &base).ok()?;
        }
        let child = Command::new(&sshd)
            .arg("-D")
            .arg("-e")
            .arg("-f")
            .arg(&config)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let server = Self {
            child,
            port,
            dir,
            client_key,
            user: current_user(),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Some(server)
    }

    pub fn key_text(&self) -> String {
        std::fs::read_to_string(&self.client_key).unwrap()
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[macro_export]
macro_rules! sshd_or_skip {
    () => {
        match support::Sshd::start() {
            Some(server) => server,
            None => {
                eprintln!("skipped: no OpenSSH server available");
                return;
            }
        }
    };
}

#[derive(Debug, Clone)]
pub enum Event {
    Progress(String, Stage),
    Log(String, String, LogLevel),
    Ready(String),
    Data(String, String, u64),
    Closed(String, CloseInfo),
    Error(String, String),
    Recording(String, Recording),
    HostConnected(String),
    OsDetected(String, String),
}

#[derive(Default)]
pub struct Recorder {
    pub events: Mutex<Vec<Event>>,
    pub refuse_host_keys: AtomicBool,
    pub host_key_prompts: AtomicUsize,
    pub password_prompts: AtomicUsize,
}

impl Recorder {
    fn push(&self, e: Event) {
        self.events.lock().unwrap().push(e);
    }

    pub fn snapshot(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }

    /// Waits until an event matches, failing the test after a while.
    pub async fn wait_for<T>(&self, what: &str, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(found) = self.snapshot().iter().find_map(&mut pick) {
                return found;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; events: {:#?}",
                self.snapshot()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub async fn ready(&self, id: &str) {
        self.wait_for("ready", |e| {
            matches!(e, Event::Ready(s) if s == id).then_some(())
        })
        .await
    }

    pub async fn error(&self, id: &str) -> String {
        self.wait_for("error", |e| match e {
            Event::Error(s, m) if s == id => Some(m.clone()),
            _ => None,
        })
        .await
    }

    pub async fn closed(&self, id: &str) -> CloseInfo {
        self.wait_for("closed", |e| match e {
            Event::Closed(s, info) if s == id => Some(info.clone()),
            _ => None,
        })
        .await
    }

    /// All terminal output so far for a session.
    pub fn output(&self, id: &str) -> String {
        self.snapshot()
            .iter()
            .filter_map(|e| match e {
                Event::Data(s, text, _) if s == id => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    pub async fn output_containing(&self, id: &str, needle: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.output(id).contains(needle) {
            assert!(
                Instant::now() < deadline,
                "no {needle:?} in output: {:?}",
                self.output(id)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl SessionEvents for Recorder {
    fn progress(&self, s: &str, stage: Stage) {
        self.push(Event::Progress(s.into(), stage));
    }
    fn log(&self, s: &str, line: &str, level: LogLevel) {
        self.push(Event::Log(s.into(), line.into(), level));
    }
    fn ready(&self, s: &str) {
        self.push(Event::Ready(s.into()));
    }
    fn data(&self, s: &str, text: &str, seq: u64) {
        self.push(Event::Data(s.into(), text.into(), seq));
    }
    fn closed(&self, s: &str, info: CloseInfo) {
        self.push(Event::Closed(s.into(), info));
    }
    fn error(&self, s: &str, message: &str) {
        self.push(Event::Error(s.into(), message.into()));
    }
    fn recording(&self, s: &str, recording: Recording) {
        self.push(Event::Recording(s.into(), recording));
    }
    fn host_connected(&self, host_id: &str) {
        self.push(Event::HostConnected(host_id.into()));
    }
    fn os_detected(&self, host_id: &str, icon: &str) {
        self.push(Event::OsDetected(host_id.into(), icon.into()));
    }
    fn confirm_host_key(&self, _: &str, _: HostKeyPrompt) -> BoxFuture<bool> {
        self.host_key_prompts.fetch_add(1, Ordering::SeqCst);
        let trust = !self.refuse_host_keys.load(Ordering::SeqCst);
        Box::pin(async move { trust })
    }
    fn request_password(&self, _: &str, _: PasswordPrompt) -> BoxFuture<Option<String>> {
        self.password_prompts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { None })
    }
}

#[derive(Default)]
pub struct MemoryHosts(pub Mutex<HashMap<(String, u16), String>>);

impl KnownHosts for MemoryHosts {
    fn get(&self, host: &str, port: u16) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .get(&(host.to_string(), port))
            .cloned()
    }
    fn trust(&self, host: &str, port: u16, fp: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .insert((host.to_string(), port), fp.to_string());
        Ok(())
    }
}

pub fn harness() -> (Arc<Recorder>, Arc<MemoryHosts>, ssh_core::SshManager) {
    let events = Arc::new(Recorder::default());
    let hosts = Arc::new(MemoryHosts::default());
    let manager =
        ssh_core::SshManager::with_agent_lookup(events.clone(), hosts.clone(), Arc::new(|| None));
    (events, hosts, manager)
}
