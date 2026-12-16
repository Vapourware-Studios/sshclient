//! Facts the renderer reads synchronously from `window.api` before any IPC
//! round trip: the platform, CPU architecture and OS version, spelled the way
//! Electron's `process.platform` / `process.arch` spelled them so the React
//! code needs no changes.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostEnv {
    pub platform: &'static str,
    pub arch: &'static str,
    pub os_version: String,
}

/// Rust's `std::env::consts::OS` in Node's spelling.
pub fn node_platform(os: &str) -> &'static str {
    match os {
        "macos" => "darwin",
        "windows" => "win32",
        "linux" => "linux",
        "freebsd" => "freebsd",
        "openbsd" => "openbsd",
        _ => "unknown",
    }
}

/// Rust's `std::env::consts::ARCH` in Node's spelling.
pub fn node_arch(arch: &str) -> &'static str {
    match arch {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        "arm" => "arm",
        _ => "unknown",
    }
}

pub fn current() -> HostEnv {
    HostEnv {
        platform: node_platform(std::env::consts::OS),
        arch: node_arch(std::env::consts::ARCH),
        os_version: os_version(),
    }
}

/// The renderer turns on its macOS 26 glass look from the major version, so
/// macOS is the one that matters. Unknown stays empty, which the renderer
/// reads as "old".
#[cfg(target_os = "macos")]
fn os_version() -> String {
    std::process::Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|version| version.trim().to_owned())
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn os_version() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|release| release.trim().to_owned())
        .unwrap_or_default()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn os_version() -> String {
    String::new()
}

/// A script that runs before the renderer's own code on every load and pins
/// the facts above on `window.__SSHCLIENT_ENV__`, read-only.
pub fn init_script(env: &HostEnv) -> String {
    let json = serde_json::to_string(env).unwrap_or_else(|_| "{}".to_owned());
    format!(
        "Object.defineProperty(window, '__SSHCLIENT_ENV__', \
         {{ value: Object.freeze({json}), writable: false, configurable: false }});"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_platforms_to_node_names() {
        assert_eq!(node_platform("macos"), "darwin");
        assert_eq!(node_platform("windows"), "win32");
        assert_eq!(node_platform("linux"), "linux");
        assert_eq!(node_platform("haiku"), "unknown");
    }

    #[test]
    fn maps_architectures_to_node_names() {
        assert_eq!(node_arch("aarch64"), "arm64");
        assert_eq!(node_arch("x86_64"), "x64");
        assert_eq!(node_arch("x86"), "ia32");
        assert_eq!(node_arch("riscv64"), "unknown");
    }

    #[test]
    fn init_script_embeds_camel_case_json() {
        let env = HostEnv {
            platform: "darwin",
            arch: "arm64",
            os_version: "26.1".to_owned(),
        };
        let script = init_script(&env);
        assert!(script.contains(r#"{"platform":"darwin","arch":"arm64","osVersion":"26.1"}"#));
        assert!(script.contains("__SSHCLIENT_ENV__"));
    }

    #[test]
    fn init_script_escapes_quotes_in_values() {
        let env = HostEnv {
            platform: "linux",
            arch: "x64",
            os_version: r#"6.1"); alert(1); ("#.to_owned(),
        };
        let script = init_script(&env);
        assert!(script.contains(r#""osVersion":"6.1\"); alert(1); (""#));
    }

    #[test]
    fn current_reports_a_known_platform() {
        assert_ne!(current().platform, "unknown");
    }
}
