//! Termius's master key, stored by keytar in the OS secret store: the
//! Windows Credential Manager, the macOS login Keychain, or the
//! freedesktop Secret Service. The service name changed between Termius
//! versions, so every spelling is tried, the current one first; every key
//! found is kept, and the database decides which one fits.

use crate::b64;
use crate::locate::Os;

const KEY_ACCOUNT: &str = "localKey";
const KEY_SERVICES: [&str; 2] = ["termius-app", "Termius"];
pub const MASTER_KEY_BYTES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasterKey {
    pub bytes: [u8; MASTER_KEY_BYTES],
    pub service: String,
}

/// Why a helper program gave no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunError {
    /// The program is not installed.
    Missing,
    /// It ran and failed (nothing stored under that name, say).
    Failed,
}

/// Runs a program and hands back its stdout.
pub type Runner<'a> = &'a dyn Fn(&str, &[&str]) -> Result<String, RunError>;

/// Rules out what plainly is not a key; which key is right is settled
/// later, against the database.
pub fn looks_like_master_key(b64_value: &str) -> bool {
    b64::decode_lenient(b64_value.trim()).len() == MASTER_KEY_BYTES
}

/// keytar writes Windows credentials under the target `service/account`.
pub fn windows_cred_targets() -> Vec<String> {
    let mut targets: Vec<String> = KEY_SERVICES
        .iter()
        .map(|s| format!("{s}/{KEY_ACCOUNT}"))
        .collect();
    targets.extend(KEY_SERVICES.iter().map(|s| (*s).to_owned()));
    targets
}

fn powershell_binaries(system_root: Option<String>) -> Vec<String> {
    let root = system_root.unwrap_or_else(|| "C:\\Windows".to_owned());
    vec![
        format!("{root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
        "powershell.exe".to_owned(),
        "pwsh.exe".to_owned(),
    ]
}

/// The credential blob is whatever keytar stored: UTF-8, or UTF-16LE.
fn decode_keytar_blob(buf: &[u8]) -> Option<String> {
    if let Ok(s) = std::str::from_utf8(buf) {
        return Some(s.to_owned());
    }
    if !buf.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

fn read_windows(run: Runner, system_root: Option<String>) -> Result<Vec<(String, String)>, String> {
    let mut found = Vec::new();
    for bin in powershell_binaries(system_root) {
        for target in windows_cred_targets() {
            let script = cred_read_script(&target);
            let Ok(out) = run(
                &bin,
                &["-NoProfile", "-NonInteractive", "-Command", &script],
            ) else {
                continue;
            };
            let blob = b64::decode_lenient(out.trim());
            if blob.is_empty() {
                continue;
            }
            let Some(decoded) = decode_keytar_blob(&blob) else {
                continue;
            };
            if looks_like_master_key(&decoded) {
                let service = target.split('/').next().unwrap_or_default().to_owned();
                found.push((service, decoded));
            }
        }
    }
    if found.is_empty() {
        return Err("Termius key not found in Credential Manager — is Termius installed and logged in on this Windows account?".into());
    }
    Ok(found)
}

fn read_mac(run: Runner) -> Result<Vec<(String, String)>, String> {
    let found: Vec<(String, String)> = KEY_SERVICES
        .iter()
        .filter_map(|service| {
            let out = run(
                "security",
                &[
                    "find-generic-password",
                    "-s",
                    service,
                    "-a",
                    KEY_ACCOUNT,
                    "-w",
                ],
            )
            .ok()?;
            let out = out.trim().to_owned();
            looks_like_master_key(&out).then(|| ((*service).to_owned(), out))
        })
        .collect();
    if found.is_empty() {
        return Err("Termius key not found in Keychain — is Termius installed and logged in on this machine?".into());
    }
    Ok(found)
}

fn read_linux(run: Runner) -> Result<Vec<(String, String)>, String> {
    let mut found = Vec::new();
    let mut saw_secret_tool = false;
    for service in KEY_SERVICES {
        match run(
            "secret-tool",
            &["lookup", "service", service, "account", KEY_ACCOUNT],
        ) {
            Ok(out) => {
                saw_secret_tool = true;
                let out = out.trim().to_owned();
                if looks_like_master_key(&out) {
                    found.push((service.to_owned(), out));
                }
            }
            Err(RunError::Failed) => saw_secret_tool = true,
            Err(RunError::Missing) => {}
        }
    }
    if !found.is_empty() {
        return Ok(found);
    }
    if !saw_secret_tool {
        return Err("secret-tool is not installed, so the Termius key cannot be read from the keyring. Install it (libsecret-tools on Debian/Ubuntu, libsecret on Arch, libsecret-tools on Fedora) and try again.".into());
    }
    Err("Termius key not found in the Secret Service — is Termius installed and logged in on this machine, and is your keyring unlocked?".into())
}

/// Every distinct 32-byte key the secret store holds, current name first.
pub fn fetch_master_keys(
    os: Os,
    run: Runner,
    system_root: Option<String>,
) -> Result<Vec<MasterKey>, String> {
    let candidates = match os {
        Os::Windows => read_windows(run, system_root)?,
        Os::Mac => read_mac(run)?,
        Os::Linux => read_linux(run)?,
    };
    let mut keys: Vec<MasterKey> = Vec::new();
    for (service, value) in candidates {
        let Ok(bytes) = <[u8; MASTER_KEY_BYTES]>::try_from(b64::decode_lenient(value.trim()))
        else {
            continue;
        };
        if keys.iter().all(|k| k.bytes != bytes) {
            keys.push(MasterKey { bytes, service });
        }
    }
    if keys.is_empty() {
        return Err("Termius master key is not 32 bytes".into());
    }
    Ok(keys)
}

/// Reads one generic credential through advapi32's CredRead and prints its
/// blob as base64.
fn cred_read_script(target: &str) -> String {
    format!(
        r#"
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public class SshClientCredReader {{
  [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  public static extern bool CredRead(string target, int type, int reservedFlag, out IntPtr credentialPtr);
  [DllImport("advapi32.dll", SetLastError = true)]
  public static extern bool CredFree(IntPtr cred);
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct CREDENTIAL {{
    public int Flags;
    public int Type;
    public IntPtr TargetName;
    public IntPtr Comment;
    public long LastWritten;
    public int CredentialBlobSize;
    public IntPtr CredentialBlob;
    public int Persist;
    public int AttributeCount;
    public IntPtr Attributes;
    public IntPtr TargetAlias;
    public IntPtr UserName;
  }}
}}
"@
$credPtr = [IntPtr]::Zero
$ok = [SshClientCredReader]::CredRead("{target}", 1, 0, [ref]$credPtr)
if (-not $ok) {{ exit 1 }}
$cred = [System.Runtime.InteropServices.Marshal]::PtrToStructure($credPtr, [type][SshClientCredReader+CREDENTIAL])
$bytes = New-Object byte[] $cred.CredentialBlobSize
[System.Runtime.InteropServices.Marshal]::Copy($cred.CredentialBlob, $bytes, 0, $cred.CredentialBlobSize)
[SshClientCredReader]::CredFree($credPtr) | Out-Null
[Convert]::ToBase64String($bytes)
"#
    )
}

/// Runs a helper program for real. Windows gets no console window.
pub fn run_program(bin: &str, args: &[&str]) -> Result<String, RunError> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Ok(_) => Err(RunError::Failed),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(RunError::Missing),
        Err(_) => Err(RunError::Failed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_b64(fill: u8) -> String {
        b64::encode(&[fill; MASTER_KEY_BYTES])
    }

    #[test]
    fn windows_targets_cover_both_names_current_first() {
        let targets = windows_cred_targets();
        let pos = |t: &str| targets.iter().position(|x| x == t).unwrap();
        assert!(pos("termius-app/localKey") < pos("Termius/localKey"));
        let mut unique = targets.clone();
        unique.dedup();
        assert_eq!(unique.len(), targets.len());
    }

    #[test]
    fn only_32_byte_values_look_like_keys() {
        let key = key_b64(7);
        assert!(looks_like_master_key(&key));
        assert!(looks_like_master_key(&format!("  {key}\n")));
        assert!(!looks_like_master_key(&b64::encode(b"not-a-key")));
        assert!(!looks_like_master_key(""));
    }

    #[test]
    fn mac_keeps_every_distinct_key_in_service_order() {
        let run = |_: &str, args: &[&str]| -> Result<String, RunError> {
            Ok(match args[2] {
                "termius-app" => format!("{}\n", key_b64(1)),
                _ => key_b64(2),
            })
        };
        let keys = fetch_master_keys(Os::Mac, &run, None).unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].service, "termius-app");
        assert_eq!(keys[0].bytes, [1; 32]);

        let same = |_: &str, _: &[&str]| Ok(key_b64(3));
        assert_eq!(fetch_master_keys(Os::Mac, &same, None).unwrap().len(), 1);

        let none = |_: &str, _: &[&str]| Err(RunError::Failed);
        assert_eq!(
            fetch_master_keys(Os::Mac, &none, None).unwrap_err(),
            "Termius key not found in Keychain — is Termius installed and logged in on this machine?"
        );
    }

    #[test]
    fn linux_tells_a_missing_secret_tool_from_an_empty_keyring() {
        let missing = |_: &str, _: &[&str]| Err(RunError::Missing);
        assert!(
            fetch_master_keys(Os::Linux, &missing, None)
                .unwrap_err()
                .starts_with("secret-tool is not installed")
        );
        let empty = |_: &str, _: &[&str]| Err(RunError::Failed);
        assert!(
            fetch_master_keys(Os::Linux, &empty, None)
                .unwrap_err()
                .starts_with("Termius key not found in the Secret Service")
        );
        let stale = |_: &str, _: &[&str]| Ok(b64::encode(b"stale"));
        assert!(fetch_master_keys(Os::Linux, &stale, None).is_err());
    }

    #[test]
    fn windows_decodes_utf16_credential_blobs() {
        let key = key_b64(9);
        let utf16: Vec<u8> = key.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let blob = b64::encode(&utf16);
        let run = move |_: &str, args: &[&str]| -> Result<String, RunError> {
            if args[3].contains("\"termius-app/localKey\"") {
                Ok(blob.clone())
            } else {
                Err(RunError::Failed)
            }
        };
        let keys = fetch_master_keys(Os::Windows, &run, Some("D:\\Win".into())).unwrap();
        assert_eq!(
            keys,
            [MasterKey {
                bytes: [9; 32],
                service: "termius-app".into()
            }]
        );
    }
}
