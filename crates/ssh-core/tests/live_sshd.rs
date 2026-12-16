//! End-to-end: the public API against a real OpenSSH server on 127.0.0.1.

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use ssh_core::forward::PortValue;
use ssh_core::{
    CloseReason, ConnectConfig, EntryKind, ForwardSpec, LogLevel, Mode, SshManager, Stage,
};
use support::{Event, harness};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn config(server: &support::Sshd, mode: Mode) -> ConnectConfig {
    ConnectConfig {
        host: "127.0.0.1".into(),
        port: Some(server.port),
        username: server.user.clone(),
        private_key: Some(server.key_text()),
        mode,
        ..Default::default()
    }
}

async fn shell(manager: &SshManager, events: &support::Recorder, server: &support::Sshd) -> String {
    let id = manager.connect(&config(server, Mode::Shell)).unwrap();
    events.ready(&id).await;
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn asks_about_a_new_host_key_once_then_remembers_it() {
    let server = sshd_or_skip!();
    let (events, hosts, manager) = harness();

    let first = shell(&manager, &events, &server).await;
    assert_eq!(events.host_key_prompts.load(Ordering::SeqCst), 1);
    let stored = hosts
        .0
        .lock()
        .unwrap()
        .get(&("127.0.0.1".to_string(), server.port))
        .cloned()
        .unwrap();
    assert_eq!(
        stored.len(),
        64,
        "hex SHA-256, same format the vault already holds"
    );

    let stages: Vec<Stage> = events
        .snapshot()
        .iter()
        .filter_map(|e| match e {
            Event::Progress(s, stage) if *s == first => Some(*stage),
            _ => None,
        })
        .collect();
    assert_eq!(
        stages,
        [
            Stage::Connecting,
            Stage::Hostkey,
            Stage::Authenticating,
            Stage::Shell
        ]
    );

    let _second = shell(&manager, &events, &server).await;
    assert_eq!(
        events.host_key_prompts.load(Ordering::SeqCst),
        1,
        "known key must not prompt again"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_host_key_fails_the_connect() {
    let server = sshd_or_skip!();
    let (events, _, manager) = harness();
    events.refuse_host_keys.store(true, Ordering::SeqCst);
    let id = manager.connect(&config(&server, Mode::Shell)).unwrap();
    assert_eq!(events.error(&id).await, "Host denied (verification failed)");
    assert_eq!(manager.session_count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_the_server_does_not_know_is_rejected_without_a_password_prompt() {
    let server = sshd_or_skip!();
    let (events, _, manager) = harness();
    let stranger = server.dir.path().join("stranger");
    support::keygen(&stranger, "ed25519");
    let cfg = ConnectConfig {
        private_key: Some(std::fs::read_to_string(&stranger).unwrap()),
        ..config(&server, Mode::Shell)
    };
    let id = manager.connect(&cfg).unwrap();
    assert_eq!(
        events.error(&id).await,
        "All configured authentication methods failed"
    );
    assert_eq!(
        events.password_prompts.load(Ordering::SeqCst),
        0,
        "server takes keys only"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn shell_round_trip_resize_and_exit_code() {
    let server = sshd_or_skip!();
    let (events, _, manager) = harness();
    let id = shell(&manager, &events, &server).await;
    manager.attach(&id);

    manager.write(&id, b"echo round-$((20+1))-trip\n").await;
    events.output_containing(&id, "round-21-trip").await;

    manager.resize(&id, 132, 43).await;
    manager.write(&id, b"stty size\n").await;
    events.output_containing(&id, "43 132").await;

    manager.write(&id, b"exit 3\n").await;
    let info = events.closed(&id).await;
    assert_eq!(info.reason, CloseReason::Closed);
    assert_eq!(info.exit_code, Some(3));
    events
        .wait_for("recording", |e| match e {
            Event::Recording(s, rec) if *s == id => Some(rec.frames.len()),
            _ => None,
        })
        .await;
    assert_eq!(manager.session_count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn output_before_attach_goes_to_the_log_and_the_backlog() {
    let server = sshd_or_skip!();
    let (events, _, manager) = harness();
    let id = shell(&manager, &events, &server).await;

    manager.write(&id, b"echo before-$((1+1))-attach\n").await;
    events
        .wait_for("output log line", |e| match e {
            Event::Log(s, line, LogLevel::Output)
                if *s == id && line.contains("before-2-attach") =>
            {
                Some(())
            }
            _ => None,
        })
        .await;
    let attach = manager.attach(&id);
    assert!(attach.backlog.contains("before-2-attach"));
    assert!(attach.last_seq > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn disconnect_is_a_clean_close() {
    let server = sshd_or_skip!();
    let (events, _, manager) = harness();
    let id = shell(&manager, &events, &server).await;
    manager.disconnect(&id).await;
    let info = events.closed(&id).await;
    assert_eq!(info.reason, CloseReason::Closed);
    // Our own hang-up is not a transport error: Electron sent no message.
    assert_eq!(info.message, None);
    assert_eq!(manager.session_count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_hosts_get_stamped_and_their_os_detected() {
    let server = sshd_or_skip!();
    let (events, _, manager) = harness();
    let cfg = ConnectConfig {
        id: Some("host-1".into()),
        ..config(&server, Mode::Shell)
    };
    let id = manager.connect(&cfg).unwrap();
    events.ready(&id).await;
    events
        .wait_for("host stamp", |e| {
            matches!(e, Event::HostConnected(h) if h == "host-1").then_some(())
        })
        .await;
    let icon = events
        .wait_for("os icon", |e| match e {
            Event::OsDetected(h, icon) if h == "host-1" => Some(icon.clone()),
            _ => None,
        })
        .await;
    if cfg!(target_os = "macos") {
        assert_eq!(icon, "apple");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn port_forward_tunnels_through_the_session() {
    let server = sshd_or_skip!();
    let (events, _, manager) = harness();
    let id = shell(&manager, &events, &server).await;

    let echo = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = echo.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = socket.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });

    // Ports as the form sends them: text.
    let spec = ForwardSpec {
        bind_port: Some(PortValue::Text("0".into())),
        target_host: Some("127.0.0.1".into()),
        target_port: Some(PortValue::Text(echo_port.to_string())),
        ..Default::default()
    };
    let forward = manager.start_forward(&id, &spec).await.unwrap();
    assert_ne!(forward.bind_port, 0);

    let mut client = tokio::net::TcpStream::connect(("127.0.0.1", forward.bind_port))
        .await
        .unwrap();
    client.write_all(b"through-the-tunnel").await.unwrap();
    let mut buf = [0u8; 18];
    tokio::time::timeout(Duration::from_secs(5), client.read_exact(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buf, b"through-the-tunnel");

    assert!(manager.stop_forward(&id, &forward.id));
    assert!(!manager.stop_forward(&id, &forward.id));
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_session_covers_every_operation() {
    let server = sshd_or_skip!();
    let (events, _, manager) = harness();
    let a = manager.connect(&config(&server, Mode::Sftp)).unwrap();
    let b = manager.connect(&config(&server, Mode::Sftp)).unwrap();
    events.ready(&a).await;
    events.ready(&b).await;

    let work = tempfile::tempdir().unwrap();
    let root = work.path().join("remote");
    let remote = root.to_str().unwrap().to_string();
    assert!(!manager.sftp_home(&a).await.unwrap().is_empty());

    manager.sftp_mkdir(&a, &remote).await.unwrap();
    assert!(manager.sftp_is_dir(&a, &remote).await.unwrap());

    // Single file up, rename, list, down.
    let local = work.path().join("hello.txt");
    std::fs::write(&local, b"hello sftp").unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let s = seen.clone();
    manager
        .sftp_upload(
            &a,
            &local,
            &format!("{remote}/a.txt"),
            move |done, total| s.lock().unwrap().push((done, total)),
        )
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap().last(), Some(&(10, 10)));
    manager
        .sftp_rename(&a, &format!("{remote}/a.txt"), &format!("{remote}/b.txt"))
        .await
        .unwrap();
    manager
        .sftp_mkdir(&a, &format!("{remote}/sub"))
        .await
        .unwrap();
    let names: Vec<(String, EntryKind)> = manager
        .sftp_list(&a, &remote)
        .await
        .unwrap()
        .into_iter()
        .map(|e| (e.name, e.kind))
        .collect();
    assert_eq!(
        names,
        [
            ("sub".into(), EntryKind::Dir),
            ("b.txt".into(), EntryKind::File)
        ]
    );
    let back = work.path().join("back.txt");
    manager
        .sftp_download(&a, &format!("{remote}/b.txt"), &back, |_, _| {})
        .await
        .unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), b"hello sftp");

    // Folder up and down.
    let tree = work.path().join("tree");
    std::fs::create_dir_all(tree.join("x/y")).unwrap();
    std::fs::write(tree.join("x/y/deep.txt"), b"deep").unwrap();
    std::fs::write(tree.join("top.txt"), b"top").unwrap();
    manager
        .sftp_upload_dir(&a, &tree, &format!("{remote}/tree"), |_, _| {})
        .await
        .unwrap();
    let tree_back = work.path().join("tree-back");
    manager
        .sftp_download_dir(&a, &format!("{remote}/tree"), &tree_back, |_, _| {})
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(tree_back.join("x/y/deep.txt")).unwrap(),
        b"deep"
    );
    assert_eq!(std::fs::read(tree_back.join("top.txt")).unwrap(), b"top");

    // Remote to remote, across two sessions.
    manager
        .sftp_transfer_remote(
            &a,
            &format!("{remote}/b.txt"),
            &b,
            &format!("{remote}/c.txt"),
            |_, _| {},
        )
        .await
        .unwrap();
    manager
        .sftp_transfer_remote_dir(
            &a,
            &format!("{remote}/tree"),
            &b,
            &format!("{remote}/tree2"),
            |_, _| {},
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(root.join("c.txt")).unwrap(), b"hello sftp");
    assert_eq!(
        std::fs::read(root.join("tree2/x/y/deep.txt")).unwrap(),
        b"deep"
    );

    // Recursive delete must not follow a symlink out of the folder.
    let outside = work.path().join("outside.txt");
    std::fs::write(&outside, b"keep me").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(work.path(), root.join("tree/escape")).unwrap();
    manager
        .sftp_delete(&a, &format!("{remote}/tree"), true)
        .await
        .unwrap();
    manager
        .sftp_delete(&a, &format!("{remote}/c.txt"), false)
        .await
        .unwrap();
    assert!(!root.join("tree").exists() && !root.join("c.txt").exists());
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep me");

    manager.disconnect(&a).await;
    assert_eq!(events.closed(&a).await.reason, CloseReason::Closed);
}

#[tokio::test(flavor = "multi_thread")]
async fn connects_with_an_agent_and_forwards_it() {
    let server = sshd_or_skip!();
    let agent_sock = server.dir.path().join("agent.sock");
    let Ok(mut agent) = std::process::Command::new("ssh-agent")
        .arg("-D")
        .arg("-a")
        .arg(&agent_sock)
        .stdout(std::process::Stdio::null())
        .spawn()
    else {
        return eprintln!("skipped: no ssh-agent");
    };
    for _ in 0..100 {
        if agent_sock.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let added = std::process::Command::new("ssh-add")
        .arg("-q")
        .arg(&server.client_key)
        .env("SSH_AUTH_SOCK", &agent_sock)
        .status()
        .is_ok_and(|s| s.success());
    assert!(added, "ssh-add failed");

    let events = Arc::new(support::Recorder::default());
    let hosts = Arc::new(support::MemoryHosts::default());
    let sock = agent_sock.clone();
    let manager = SshManager::with_agent_lookup(
        events.clone(),
        hosts,
        Arc::new(move || Some(ssh_core::flags::AgentSocket::Unix(sock.clone()))),
    );
    // No key file: the only way in is the agent.
    let cfg = ConnectConfig {
        private_key: None,
        flags: Some("ForwardAgent=yes".into()),
        ..config(&server, Mode::Shell)
    };
    let id = manager.connect(&cfg).unwrap();
    events.ready(&id).await;
    manager.attach(&id);
    manager
        .write(
            &id,
            b"ssh-add -l >/dev/null && echo agent-$((4+4))-visible\n",
        )
        .await;
    events.output_containing(&id, "agent-8-visible").await;

    let _ = agent.kill();
    let _ = agent.wait();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_never_answers_times_out() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            held.push(socket);
        }
    });
    let (events, _, manager) = harness();
    let cfg = ConnectConfig {
        host: "127.0.0.1".into(),
        port: Some(port),
        username: "demo".into(),
        flags: Some("ConnectTimeout=1".into()),
        ..Default::default()
    };
    let id = manager.connect(&cfg).unwrap();
    assert_eq!(
        events.error(&id).await,
        "Timed out while waiting for handshake"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_port_reports_the_os_error() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let (events, _, manager) = harness();
    let cfg = ConnectConfig {
        host: "127.0.0.1".into(),
        port: Some(port),
        username: "demo".into(),
        ..Default::default()
    };
    let id = manager.connect(&cfg).unwrap();
    assert!(events.error(&id).await.to_lowercase().contains("refused"));
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_requests_fail_before_any_network_traffic() {
    let (_, _, manager) = harness();
    let err = manager.connect(&ConnectConfig::default()).unwrap_err();
    assert_eq!(err.to_string(), "host and username are required");
    let err = manager
        .connect(&ConnectConfig {
            host: "example.com".into(),
            username: "demo".into(),
            flags: Some("StrictHostKeyChecking=no".into()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(err.to_string().contains("Unsupported flag"));
}
