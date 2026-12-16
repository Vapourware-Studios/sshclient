//! WebKitGTK workarounds, applied on Linux before the first webview exists.
//!
//! With NVIDIA's proprietary driver, WebKitGTK's DMA-BUF renderer gives a
//! blank or white window, and on Wayland the driver's explicit sync can
//! crash the compositor connection ("Error 71"). Both have an environment
//! switch that WebKitGTK / the driver read once at startup. They cost some
//! compositing speed, so they are only set when the NVIDIA driver is loaded,
//! and never over a value the user already chose: setting
//! `WEBKIT_DISABLE_DMABUF_RENDERER=0` keeps the DMA-BUF renderer on, and
//! `SSHCLIENT_WEBKIT_WORKAROUNDS=off` turns every workaround here off.
//!
//! The detection is plain logic, built and tested on every OS; only
//! `apply` exists on Linux.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

/// What the system looks like, injectable for tests.
pub trait GpuProbe {
    fn env(&self, name: &str) -> Option<String>;
    fn exists(&self, path: &str) -> bool;
}

pub const DISABLE_DMABUF: &str = "WEBKIT_DISABLE_DMABUF_RENDERER";
pub const NV_DISABLE_EXPLICIT_SYNC: &str = "__NV_DISABLE_EXPLICIT_SYNC";
const OPT_OUT: &str = "SSHCLIENT_WEBKIT_WORKAROUNDS";
/// Present while NVIDIA's own kernel module (proprietary or open) is
/// loaded; nouveau creates neither.
const NVIDIA_MARKERS: [&str; 2] = ["/proc/driver/nvidia/version", "/sys/module/nvidia"];

fn nvidia_driver(probe: &dyn GpuProbe) -> bool {
    NVIDIA_MARKERS.iter().any(|path| probe.exists(path))
}

fn wayland_session(probe: &dyn GpuProbe) -> bool {
    let session = probe.env("XDG_SESSION_TYPE").unwrap_or_default();
    session.eq_ignore_ascii_case("wayland")
        || probe.env("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

/// The variables to set, in order. Empty unless the NVIDIA driver is in use.
pub fn workarounds(probe: &dyn GpuProbe) -> Vec<(&'static str, &'static str)> {
    let opted_out = probe
        .env(OPT_OUT)
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "off" | "0" | "false"));
    if opted_out || !nvidia_driver(probe) {
        return Vec::new();
    }
    let mut wanted = vec![(DISABLE_DMABUF, "1")];
    if wayland_session(probe) {
        wanted.push((NV_DISABLE_EXPLICIT_SYNC, "1"));
    }
    wanted
        .into_iter()
        .filter(|(name, _)| probe.env(name).is_none())
        .collect()
}

/// The real system.
#[cfg(target_os = "linux")]
struct SystemProbe;

#[cfg(target_os = "linux")]
impl GpuProbe for SystemProbe {
    fn env(&self, name: &str) -> Option<String> {
        std::env::var_os(name).map(|v| v.to_string_lossy().into_owned())
    }

    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }
}

/// Sets the workarounds this machine needs. Must run before any other
/// thread starts (it changes the process environment).
#[cfg(target_os = "linux")]
pub fn apply() {
    for (name, value) in workarounds(&SystemProbe) {
        // SAFETY: called first thing in `run()`, while the process still has
        // a single thread, so nothing can read the environment concurrently.
        unsafe { std::env::set_var(name, value) };
        eprintln!("[webview] NVIDIA driver found: set {name}={value}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fake {
        env: HashMap<&'static str, &'static str>,
        paths: Vec<&'static str>,
    }

    impl GpuProbe for Fake {
        fn env(&self, name: &str) -> Option<String> {
            self.env.get(name).map(|v| (*v).to_owned())
        }
        fn exists(&self, path: &str) -> bool {
            self.paths.contains(&path)
        }
    }

    fn nvidia(env: &[(&'static str, &'static str)]) -> Fake {
        Fake {
            env: env.iter().copied().collect(),
            paths: vec!["/proc/driver/nvidia/version"],
        }
    }

    #[test]
    fn nothing_without_the_nvidia_driver() {
        let probe = Fake {
            env: [("XDG_SESSION_TYPE", "wayland")].into_iter().collect(),
            paths: vec!["/sys/module/amdgpu"],
        };
        assert!(workarounds(&probe).is_empty());
    }

    #[test]
    fn nvidia_on_x11_disables_dmabuf_only() {
        let probe = nvidia(&[("XDG_SESSION_TYPE", "x11")]);
        assert_eq!(workarounds(&probe), vec![(DISABLE_DMABUF, "1")]);
    }

    #[test]
    fn nvidia_on_wayland_also_disables_explicit_sync() {
        for env in [
            [("XDG_SESSION_TYPE", "Wayland"), ("WAYLAND_DISPLAY", "")],
            [
                ("XDG_SESSION_TYPE", "tty"),
                ("WAYLAND_DISPLAY", "wayland-0"),
            ],
        ] {
            assert_eq!(
                workarounds(&nvidia(&env)),
                vec![(DISABLE_DMABUF, "1"), (NV_DISABLE_EXPLICIT_SYNC, "1")]
            );
        }
    }

    #[test]
    fn the_sysfs_module_also_counts_as_nvidia() {
        let probe = Fake {
            paths: vec!["/sys/module/nvidia"],
            ..Fake::default()
        };
        assert_eq!(workarounds(&probe), vec![(DISABLE_DMABUF, "1")]);
    }

    #[test]
    fn a_value_the_user_set_is_kept() {
        let probe = nvidia(&[
            ("XDG_SESSION_TYPE", "wayland"),
            (DISABLE_DMABUF, "0"),
            (NV_DISABLE_EXPLICIT_SYNC, ""),
        ]);
        assert!(workarounds(&probe).is_empty());
    }

    #[test]
    fn the_opt_out_turns_everything_off() {
        for value in ["off", "0", "FALSE"] {
            let probe = nvidia(&[(OPT_OUT, value), ("XDG_SESSION_TYPE", "wayland")]);
            assert!(workarounds(&probe).is_empty(), "{value}");
        }
        let kept_on = nvidia(&[(OPT_OUT, "on")]);
        assert_eq!(workarounds(&kept_on), vec![(DISABLE_DMABUF, "1")]);
    }
}
