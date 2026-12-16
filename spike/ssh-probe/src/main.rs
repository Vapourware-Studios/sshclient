//! Spike: does russh cover what `src/main/ssh.js` does with ssh2 today?
//!
//! Subcommands (driven by `run-probe.sh` against a throwaway local sshd):
//!   algos                         ssh2 default algorithms vs what russh implements
//!   keys <dir>                    decode every key file in <dir>, print SHA256 fingerprints
//!   connect <port> <user> <key> [kex=..] [cipher=..] [mac=..] [hostkey=..] [compress]
//!                                 one connection pinned to the given algorithms
//!   full <port> <user> <key> <echo_port>
//!                                 auth flow, pty shell, exec, port forward, agent, SFTP ops
//!   bench <port> <user> <key> <mb>
//!                                 SFTP upload/download throughput

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use russh::client::{self, Handle, Msg};
use russh::keys::agent::client::AgentClient;
use russh::keys::{Algorithm, EcdsaCurve, HashAlg, PrivateKey, PrivateKeyWithHashAlg};
use russh::{Channel, ChannelMsg, Preferred, cipher, compression, kex, mac};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PASSPHRASE: &str = "probe-pass";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

// Copied from ssh2's lib/protocol/constants.js DEFAULT_* lists — the app sets
// no `algorithms`, so these are exactly what it offers today.
const SSH2_KEX: &[&str] = &[
    "curve25519-sha256@libssh.org",
    "curve25519-sha256",
    "ecdh-sha2-nistp256",
    "ecdh-sha2-nistp384",
    "ecdh-sha2-nistp521",
    "diffie-hellman-group-exchange-sha256",
    "diffie-hellman-group14-sha256",
    "diffie-hellman-group15-sha512",
    "diffie-hellman-group16-sha512",
    "diffie-hellman-group17-sha512",
    "diffie-hellman-group18-sha512",
];
const SSH2_HOSTKEY: &[&str] = &[
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "rsa-sha2-512",
    "rsa-sha2-256",
    "ssh-rsa",
];
const SSH2_CIPHER: &[&str] = &[
    "aes128-gcm@openssh.com",
    "aes256-gcm@openssh.com",
    "aes128-ctr",
    "aes192-ctr",
    "aes256-ctr",
    "chacha20-poly1305@openssh.com",
];
const SSH2_MAC: &[&str] = &[
    "hmac-sha2-256-etm@openssh.com",
    "hmac-sha2-512-etm@openssh.com",
    "hmac-sha1-etm@openssh.com",
    "hmac-sha2-256",
    "hmac-sha2-512",
    "hmac-sha1",
];
const SSH2_COMPRESSION: &[&str] = &["none", "zlib@openssh.com", "zlib"];

fn host_key_algorithm(name: &str) -> Option<Algorithm> {
    Some(match name {
        "ssh-ed25519" => Algorithm::Ed25519,
        "ecdsa-sha2-nistp256" => Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 },
        "ecdsa-sha2-nistp384" => Algorithm::Ecdsa { curve: EcdsaCurve::NistP384 },
        "ecdsa-sha2-nistp521" => Algorithm::Ecdsa { curve: EcdsaCurve::NistP521 },
        "rsa-sha2-512" => Algorithm::Rsa { hash: Some(HashAlg::Sha512) },
        "rsa-sha2-256" => Algorithm::Rsa { hash: Some(HashAlg::Sha256) },
        "ssh-rsa" => Algorithm::Rsa { hash: None },
        _ => return None,
    })
}

fn kex_name(s: &str) -> Option<kex::Name> {
    kex::Name::try_from(s).ok().filter(|n| kex::ALL_KEX_ALGORITHMS.contains(&n))
}
fn cipher_name(s: &str) -> Option<cipher::Name> {
    cipher::Name::try_from(s).ok().filter(|n| cipher::ALL_CIPHERS.contains(&n))
}
fn mac_name(s: &str) -> Option<mac::Name> {
    mac::Name::try_from(s).ok().filter(|n| mac::ALL_MAC_ALGORITHMS.contains(&n))
}
fn compression_name(s: &str) -> Option<compression::Name> {
    compression::Name::try_from(s)
        .ok()
        .filter(|n| compression::ALL_COMPRESSION_ALGORITHMS.contains(&n))
}

/// russh's own defaults drop a few things ssh2 offers (ECDH-NIST kex,
/// aes128-gcm, SHA-1 MACs). A port would pin this list so the set of servers
/// it can reach does not shrink.
fn ssh2_parity_preferred(compress: bool) -> Preferred {
    let mut kex: Vec<kex::Name> = SSH2_KEX.iter().filter_map(|s| kex_name(s)).collect();
    // russh signals ext-info / strict-kex through pseudo-kex names; keep them.
    kex.extend([
        kex::EXTENSION_SUPPORT_AS_CLIENT,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    ]);
    let compression: Vec<compression::Name> = if compress {
        ["zlib@openssh.com", "zlib", "none"].iter().filter_map(|s| compression_name(s)).collect()
    } else {
        vec![compression::NONE]
    };
    Preferred {
        kex: Cow::Owned(kex),
        key: Cow::Owned(SSH2_HOSTKEY.iter().filter_map(|s| host_key_algorithm(s)).collect()),
        cipher: Cow::Owned(SSH2_CIPHER.iter().filter_map(|s| cipher_name(s)).collect()),
        mac: Cow::Owned(SSH2_MAC.iter().filter_map(|s| mac_name(s)).collect()),
        compression: Cow::Owned(compression),
        ..Preferred::DEFAULT
    }
}

fn cmd_algos() {
    let rows: [(&str, &[&str], fn(&str) -> bool); 5] = [
        ("kex", SSH2_KEX, |s| kex_name(s).is_some()),
        ("hostkey", SSH2_HOSTKEY, |s| host_key_algorithm(s).is_some()),
        ("cipher", SSH2_CIPHER, |s| cipher_name(s).is_some()),
        ("mac", SSH2_MAC, |s| mac_name(s).is_some()),
        ("compression", SSH2_COMPRESSION, |s| compression_name(s).is_some()),
    ];
    for (kind, list, has) in rows {
        for name in list {
            let mark = if has(name) { "ok     " } else { "MISSING" };
            println!("ALGO {mark} {kind:<11} {name}");
        }
    }
}

// ---------------------------------------------------------------- keys

/// Same string the app stores: "SHA256:" + unpadded base64 of the key blob hash.
fn key_fingerprint(key: &PrivateKey) -> String {
    key.public_key().fingerprint(HashAlg::Sha256).to_string()
}

fn load_key(path: &Path) -> Result<PrivateKey> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let pass = name.contains("enc").then_some(PASSPHRASE);
    russh::keys::decode_secret_key(&text, pass).map_err(|e| anyhow!("{e}"))
}

fn cmd_keys(dir: &str) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_none_or(|x| x != "pub"))
        .collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        match load_key(&path) {
            Ok(key) => println!("KEY ok   {name:<28} {}", key_fingerprint(&key)),
            Err(e) => println!("KEY FAIL {name:<28} {e}"),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- client

struct Probe {
    /// What ssh2 hands `hostVerifier` with `hostHash: 'sha256'`: hex SHA-256 of
    /// the raw key blob. Existing trusted-host entries in the vault are this.
    host_key_hex: Arc<std::sync::Mutex<Option<String>>>,
}

impl client::Handler for Probe {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } = server_public_key else {
            bail!("server sent a certificate");
        };
        let blob = key.to_bytes().map_err(|e| anyhow!("{e}"))?;
        *self.host_key_hex.lock().unwrap() = Some(hex::encode(Sha256::digest(&blob)));
        Ok(true)
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        tokio::spawn(async move {
            let Ok(sock) = std::env::var("SSH_AUTH_SOCK") else { return };
            let Ok(mut local) = tokio::net::UnixStream::connect(sock).await else { return };
            let mut remote = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut remote, &mut local).await;
        });
        Ok(())
    }
}

struct Conn {
    handle: Handle<Probe>,
    host_key_hex: String,
}

async fn connect(port: u16, preferred: Preferred) -> Result<Conn> {
    let config = client::Config {
        preferred,
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        ..Default::default()
    };
    let host_key_hex = Arc::new(std::sync::Mutex::new(None));
    let probe = Probe { host_key_hex: host_key_hex.clone() };
    let handle = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client::connect(Arc::new(config), ("127.0.0.1", port), probe),
    )
    .await
    .context("connect timed out")??;
    let host_key_hex = host_key_hex.lock().unwrap().clone().unwrap_or_default();
    Ok(Conn { handle, host_key_hex })
}

async fn auth_key(conn: &mut Conn, user: &str, key: &PrivateKey) -> Result<()> {
    let hash = conn.handle.best_supported_rsa_hash().await?.flatten();
    let res = conn
        .handle
        .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key.clone()), hash))
        .await?;
    if !res.success() {
        bail!("publickey auth rejected: {res:?}");
    }
    Ok(())
}

async fn exec(handle: &Handle<Probe>, cmd: &str, agent_forward: bool) -> Result<(Option<u32>, String)> {
    let mut ch = handle.channel_open_session().await?;
    if agent_forward {
        ch.agent_forward(true).await?;
    }
    ch.exec(true, cmd).await?;
    let mut out = Vec::new();
    let mut code = None;
    while let Some(msg) = ch.wait().await {
        match msg {
            ChannelMsg::Data { data } => out.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, .. } => out.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    Ok((code, String::from_utf8_lossy(&out).trim().to_string()))
}

fn report(name: &str, r: Result<String>) {
    match r {
        Ok(detail) => println!("FEAT ok   {name:<26} {detail}"),
        Err(e) => println!("FEAT FAIL {name:<26} {e:#}"),
    }
}

async fn cmd_connect(port: u16, user: &str, key: &str, pins: &[String]) -> Result<()> {
    let compress = pins.iter().any(|p| p == "compress");
    let mut pref = ssh2_parity_preferred(compress);
    let mut label = Vec::new();
    for pin in pins.iter().filter(|p| p.contains('=')) {
        let (k, v) = pin.split_once('=').unwrap();
        label.push(format!("{k}={v}"));
        match k {
            "kex" => {
                let n = kex_name(v).ok_or_else(|| anyhow!("russh lacks kex {v}"))?;
                pref.kex = Cow::Owned(vec![n, kex::EXTENSION_SUPPORT_AS_CLIENT]);
            }
            "cipher" => pref.cipher = Cow::Owned(vec![cipher_name(v).ok_or_else(|| anyhow!("no {v}"))?]),
            "mac" => pref.mac = Cow::Owned(vec![mac_name(v).ok_or_else(|| anyhow!("no {v}"))?]),
            "hostkey" => pref.key = Cow::Owned(vec![host_key_algorithm(v).ok_or_else(|| anyhow!("no {v}"))?]),
            _ => bail!("unknown pin {k}"),
        }
    }
    if compress {
        label.push("compress".into());
    }
    let key = load_key(Path::new(key))?;
    let result = async {
        let mut conn = connect(port, pref).await?;
        auth_key(&mut conn, user, &key).await?;
        let (code, out) = exec(&conn.handle, "echo probe-ok", false).await?;
        if code != Some(0) || out != "probe-ok" {
            bail!("exec gave {code:?} {out:?}");
        }
        Ok(conn.host_key_hex)
    }
    .await;
    match result {
        Ok(hk) => println!("CONN ok   {:<52} hostkey-sha256-hex={hk}", label.join(" ")),
        Err(e) => println!("CONN FAIL {:<52} {e:#}", label.join(" ")),
    }
    Ok(())
}

async fn cmd_full(port: u16, user: &str, key_path: &str, echo_port: u16) -> Result<()> {
    let key = load_key(Path::new(key_path))?;
    let mut conn = connect(port, ssh2_parity_preferred(false)).await?;

    // The app's auth queue starts with "none" to learn which methods are allowed.
    report("auth none -> methods", async {
        match conn.handle.authenticate_none(user).await? {
            russh::client::AuthResult::Failure { remaining_methods, .. } => {
                Ok(format!("{remaining_methods:?}"))
            }
            russh::client::AuthResult::Success => Ok("accepted with none".into()),
        }
    }.await);

    report("auth agent (publickey)", async {
        let mut agent = AgentClient::connect_env().await?;
        let ids = agent.request_identities().await?;
        let id = ids.first().ok_or_else(|| anyhow!("agent has no keys"))?.clone();
        let mut probe_conn = connect(port, ssh2_parity_preferred(false)).await?;
        let hash = probe_conn.handle.best_supported_rsa_hash().await?.flatten();
        let res = probe_conn
            .handle
            .authenticate_publickey_with(user, id.public_key().into_owned(), hash, &mut agent)
            .await?;
        res.success().then_some(format!("{} agent keys", ids.len())).ok_or_else(|| anyhow!("{res:?}"))
    }.await);

    auth_key(&mut conn, user, &key).await?;
    println!("FEAT ok   auth publickey (file)      {}", key_fingerprint(&key));

    report("exec exit code", async {
        let (code, _) = exec(&conn.handle, "exit 7", false).await?;
        (code == Some(7)).then(|| "exit 7 -> 7".to_string()).ok_or_else(|| anyhow!("got {code:?}"))
    }.await);

    report("shell + pty + resize", async {
        let mut ch = conn.handle.channel_open_session().await?;
        ch.request_pty(true, "xterm-256color", 80, 24, 0, 0, &[]).await?;
        ch.request_shell(true).await?;
        ch.window_change(132, 43, 0, 0).await?;
        ch.data(&b"stty size; exit\n"[..]).await?;
        let mut out = Vec::new();
        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::Data { data } => out.extend_from_slice(&data),
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        let text = String::from_utf8_lossy(&out);
        text.contains("43 132").then(|| "stty size = 43 132".to_string())
            .ok_or_else(|| anyhow!("no resize seen in {:?}", text.chars().take(200).collect::<String>()))
    }.await);

    report("direct-tcpip forward", async {
        let ch = conn.handle.channel_open_direct_tcpip("127.0.0.1", echo_port.into(), "127.0.0.1", 0).await?;
        let mut stream = ch.into_stream();
        stream.write_all(b"ping-through-tunnel\n").await?;
        let mut buf = vec![0u8; 64];
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await??;
        let got = String::from_utf8_lossy(&buf[..n]).trim().to_string();
        (got == "ping-through-tunnel").then_some(got.clone()).ok_or_else(|| anyhow!("echo gave {got:?}"))
    }.await);

    report("agent forwarding", async {
        let (code, out) = exec(&conn.handle, "ssh-add -l", true).await?;
        (code == Some(0)).then(|| out.lines().count().to_string() + " keys visible remotely")
            .ok_or_else(|| anyhow!("ssh-add -l exit {code:?}: {out}"))
    }.await);

    report("compression zlib@openssh", async {
        let mut c = connect(port, ssh2_parity_preferred(true)).await?;
        auth_key(&mut c, user, &key).await?;
        let (code, out) = exec(&c.handle, "head -c 200000 /dev/zero | tr '\\0' a | wc -c", false).await?;
        (code == Some(0)).then(|| format!("200k bytes -> wc {out}")).ok_or_else(|| anyhow!("{code:?}"))
    }.await);

    report("sftp ops", sftp_ops(&conn.handle).await);
    Ok(())
}

async fn open_sftp(handle: &Handle<Probe>) -> Result<SftpSession> {
    let ch = handle.channel_open_session().await?;
    ch.request_subsystem(true, "sftp").await?;
    Ok(SftpSession::new(ch.into_stream()).await?)
}

/// Every SFTP call src/main/ssh.js makes: realpath, readdir, stat, lstat,
/// mkdir, rename, rmdir, unlink, plus file write/read.
async fn sftp_ops(handle: &Handle<Probe>) -> Result<String> {
    let sftp = open_sftp(handle).await?;
    let home = sftp.canonicalize(".").await?;
    let dir = format!("{home}/sshprobe-tmp");
    let _ = sftp.remove_file(format!("{dir}/b.txt")).await;
    let _ = sftp.remove_dir(&dir).await;
    sftp.create_dir(&dir).await?;
    let mut f = sftp
        .open_with_flags(format!("{dir}/a.txt"), OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE)
        .await?;
    f.write_all(b"hello sftp").await?;
    f.shutdown().await?;
    sftp.rename(format!("{dir}/a.txt"), format!("{dir}/b.txt")).await?;
    let st = sftp.metadata(format!("{dir}/b.txt")).await?;
    let lst = sftp.symlink_metadata(format!("{dir}/b.txt")).await?;
    let names: Vec<String> = sftp.read_dir(&dir).await?.map(|e| e.file_name()).collect();
    let mut back = String::new();
    sftp.open(format!("{dir}/b.txt")).await?.read_to_string(&mut back).await?;
    sftp.remove_file(format!("{dir}/b.txt")).await?;
    sftp.remove_dir(&dir).await?;
    if back != "hello sftp" || st.size != Some(10) || lst.size != Some(10) || names != ["b.txt"] {
        bail!("mismatch: back={back:?} size={:?} names={names:?}", st.size);
    }
    Ok("realpath readdir stat lstat mkdir rename read write unlink rmdir".into())
}

async fn cmd_bench(port: u16, user: &str, key_path: &str, mb: usize) -> Result<()> {
    let key = load_key(Path::new(key_path))?;
    let mut conn = connect(port, ssh2_parity_preferred(false)).await?;
    auth_key(&mut conn, user, &key).await?;
    let sftp = open_sftp(&conn.handle).await?;
    let path = format!("{}/sshprobe-bench.bin", sftp.canonicalize(".").await?);
    let chunk = vec![0x5au8; 256 * 1024];
    let total = mb * 1024 * 1024;

    let t = Instant::now();
    let mut f = sftp
        .open_with_flags(&path, OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE)
        .await?;
    let mut written = 0;
    while written < total {
        f.write_all(&chunk).await?;
        written += chunk.len();
    }
    f.shutdown().await?;
    let up = t.elapsed();

    let t = Instant::now();
    let mut f = sftp.open(&path).await?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut read = 0;
    loop {
        let n = f.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        read += n;
    }
    let down = t.elapsed();
    sftp.remove_file(&path).await?;
    if read != total {
        bail!("read {read} of {total}");
    }
    let rate = |d: Duration| total as f64 / 1_048_576.0 / d.as_secs_f64();
    println!("BENCH russh-sftp {mb}MB  upload {:.0} MB/s  download {:.0} MB/s", rate(up), rate(down));
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = |i: usize| args.get(i).map(String::as_str).ok_or_else(|| anyhow!("missing arg {i}"));
    match a(0)? {
        "algos" => cmd_algos(),
        "keys" => cmd_keys(a(1)?)?,
        "connect" => cmd_connect(a(1)?.parse()?, a(2)?, a(3)?, &args[4..]).await?,
        "full" => cmd_full(a(1)?.parse()?, a(2)?, a(3)?, a(4)?.parse()?).await?,
        "bench" => cmd_bench(a(1)?.parse()?, a(2)?, a(3)?, a(4)?.parse()?).await?,
        other => bail!("unknown command {other}"),
    }
    Ok(())
}
