//! How this copy of the app was installed, and the commands that upgrade
//! each kind of install. A package manager that owns the app keeps owning
//! it: only self-contained installs are updated in place.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Must match the cask token the app is published under in Homebrew.
pub const HOMEBREW_CASK: &str = "sshclient";
const OFFICIAL_PACKAGE: &str = "sshclient";
const BREW_BINS: [&str; 2] = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"];
const APT_SOURCES: &str = "/etc/apt/sources.list.d/vapourware-studios.sources";
const RPM_REPOS: [&str; 2] = [
    "/etc/yum.repos.d/vapourware-studios.repo",
    "/etc/zypp/repos.d/vapourware-studios.repo",
];
const REPO_MARKER: &str = "Vapourware-Studios/linux-packages/";
const ARCH_REPO_MARKER: &str =
    "github.com/Vapourware-Studios/linux-packages/releases/download/repo-arch-";

/// What the system looks like, injectable for tests.
pub trait Probe {
    fn env(&self, name: &str) -> Option<String>;
    /// Whether a program is on PATH.
    fn has(&self, bin: &str) -> bool;
    /// Trimmed stdout, or `None` if the program is missing, fails or says nothing.
    fn run(&self, bin: &str, args: &[&str]) -> Option<String>;
    fn read(&self, path: &str) -> Option<String>;
    /// Names of the visible subfolders of `path`.
    fn subdirs(&self, path: &Path) -> Option<Vec<String>>;
    fn exists(&self, path: &str) -> bool;
}

/// The real system.
pub struct SystemProbe;

impl Probe for SystemProbe {
    fn env(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn has(&self, bin: &str) -> bool {
        let path =
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin:/usr/local/bin".into());
        std::env::split_paths(&path).any(|dir| dir.join(bin).is_file())
    }

    fn run(&self, bin: &str, args: &[&str]) -> Option<String> {
        let out = std::process::Command::new(bin).args(args).output().ok()?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.status.success() && !stdout.is_empty()).then_some(stdout)
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    fn subdirs(&self, path: &Path) -> Option<Vec<String>> {
        let entries = std::fs::read_dir(path).ok()?;
        Some(
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| !name.starts_with('.'))
                .collect(),
        )
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkgKind {
    Deb,
    Rpm,
    Pacman,
}

impl PkgKind {
    pub fn name(self) -> &'static str {
        match self {
            PkgKind::Deb => "deb",
            PkgKind::Rpm => "rpm",
            PkgKind::Pacman => "pacman",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
    Homebrew {
        brew: PathBuf,
    },
    /// macOS app bundle or Windows installer: the updater plugin replaces it.
    Installer,
    AppImage,
    Aur {
        pkg: String,
        helper: String,
    },
    Package {
        kind: PkgKind,
        pkg: String,
    },
    Manual,
}

impl Install {
    pub fn channel(&self) -> &'static str {
        match self {
            Install::Homebrew { .. } => "homebrew",
            Install::Installer => "installer",
            Install::AppImage => "appimage",
            Install::Aur { .. } => "aur",
            Install::Package { kind, .. } => kind.name(),
            Install::Manual => "manual",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Install::Homebrew { .. } => "Homebrew cask",
            Install::Installer => "Installer (updates in place)",
            Install::AppImage => "AppImage (updates in place)",
            Install::Aur { .. } => "AUR helper",
            Install::Package {
                kind: PkgKind::Deb, ..
            } => "Debian package",
            Install::Package {
                kind: PkgKind::Rpm, ..
            } => "RPM package",
            Install::Package {
                kind: PkgKind::Pacman,
                ..
            } => "pacman package",
            Install::Manual => "Manual download",
        }
    }

    /// Updated by the updater plugin, in place.
    pub fn in_place(&self) -> bool {
        matches!(self, Install::Installer | Install::AppImage)
    }
}

/// `1.2.3` against `v1.10.0`, numerically; missing or odd parts count as 0.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let parts = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v')
            .split('.')
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    let (pa, pb) = (parts(a), parts(b));
    (0..3)
        .map(|i| pa.get(i).unwrap_or(&0).cmp(pb.get(i).unwrap_or(&0)))
        .find(|o| o.is_ne())
        .unwrap_or(Ordering::Equal)
}

pub fn describe_install(os: &str, probe: &dyn Probe, exe: &Path) -> Install {
    match os {
        "macos" => BREW_BINS
            .iter()
            .find(|bin| probe.exists(bin))
            .map(PathBuf::from)
            .filter(|brew| brew_version(probe, brew).is_some())
            .map_or(Install::Installer, |brew| Install::Homebrew { brew }),
        "linux" => describe_linux(probe, exe),
        _ => Install::Installer,
    }
}

/// The Caskroom is read first: shelling out to `brew` from a GUI app can
/// be slow enough to time out, and a failed call must not read as "not
/// installed with Homebrew".
pub fn brew_version(probe: &dyn Probe, brew: &Path) -> Option<String> {
    let prefix = brew.parent()?.parent()?;
    let versions = probe.subdirs(&prefix.join("Caskroom").join(HOMEBREW_CASK));
    if let Some(latest) = versions.and_then(|v| v.into_iter().max_by(|a, b| compare_versions(a, b)))
    {
        return Some(latest);
    }
    let brew = brew.to_str()?;
    let out = probe.run(brew, &["list", "--cask", HOMEBREW_CASK, "--versions"])?;
    out.split_whitespace().last().map(str::to_owned)
}

fn describe_linux(probe: &dyn Probe, exe: &Path) -> Install {
    // Set by the AppImage runtime itself.
    if probe.env("APPIMAGE").is_some_and(|v| !v.is_empty()) {
        return Install::AppImage;
    }
    let exe = exe.to_string_lossy();
    let first_line = |out: String| out.lines().next().unwrap_or_default().trim().to_owned();
    let owner = |bin: &str, args: &[&str]| probe.has(bin).then(|| probe.run(bin, args)).flatten();
    if let Some(pkg) = owner("pacman", &["-Qoq", &exe]).map(first_line) {
        return match aur_helper(probe, &pkg) {
            Some(helper) => Install::Aur { pkg, helper },
            None => Install::Package {
                kind: PkgKind::Pacman,
                pkg,
            },
        };
    }
    // `dpkg -S <path>` prints "package: /path".
    let deb = owner("dpkg", &["-S", &exe]).map(|o| {
        first_line(o)
            .split(':')
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned()
    });
    if let Some(pkg) = deb.filter(|p| !p.is_empty()) {
        return Install::Package {
            kind: PkgKind::Deb,
            pkg,
        };
    }
    match owner("rpm", &["-qf", "--queryformat", "%{NAME}", &exe]) {
        Some(pkg) if !pkg.contains("not owned") => Install::Package {
            kind: PkgKind::Rpm,
            pkg,
        },
        _ => Install::Manual,
    }
}

/// An AUR helper owns a package it built itself. A package named exactly
/// like the official artifact is that artifact, installed by hand.
fn aur_helper(probe: &dyn Probe, pkg: &str) -> Option<String> {
    if pkg.is_empty() || pkg == OFFICIAL_PACKAGE {
        return None;
    }
    if let Some(helper) = ["yay", "paru"].into_iter().find(|h| probe.has(h)) {
        return Some(format!("{helper} -S {pkg}"));
    }
    probe.has("pamac").then(|| "pamac upgrade -a".to_owned())
}

/// The upgrade through the project's signed package repository, when the
/// machine has it configured and enabled.
pub fn repository_upgrade_command(probe: &dyn Probe, kind: PkgKind, pkg: &str) -> Option<String> {
    if pkg != OFFICIAL_PACKAGE {
        return None;
    }
    if kind == PkgKind::Pacman {
        let server = probe.run("pacman-conf", &["--repo", "vapourware-studios", "Server"])?;
        return server
            .contains(ARCH_REPO_MARKER)
            .then(|| "sudo pacman -Syu -- sshclient".to_owned());
    }
    let configs: &[&str] = if kind == PkgKind::Deb {
        &[APT_SOURCES]
    } else {
        &RPM_REPOS
    };
    for path in configs {
        let Some(config) = probe.read(path) else {
            continue;
        };
        if !config.contains(REPO_MARKER) || repo_disabled(&config) {
            continue;
        }
        if kind == PkgKind::Deb {
            return Some(
                "sudo apt-get update && sudo apt-get install --only-upgrade -- sshclient".into(),
            );
        }
        return rpm_manager(probe).map(|m| match m {
            "dnf" => "sudo dnf upgrade --refresh -- sshclient".to_owned(),
            "zypper" => "sudo zypper refresh && sudo zypper update -- sshclient".to_owned(),
            _ => "sudo yum update -- sshclient".to_owned(),
        });
    }
    None
}

fn repo_disabled(config: &str) -> bool {
    config.lines().any(|line| {
        let compact: String = line
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("")
            .to_lowercase();
        compact == "enabled:no" || compact == "enabled=0"
    })
}

fn rpm_manager(probe: &dyn Probe) -> Option<&'static str> {
    ["dnf", "zypper", "yum"].into_iter().find(|m| probe.has(m))
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'"'"'"#))
}

/// The command that installs a downloaded package, resolving its
/// dependencies.
pub fn local_install_command(
    probe: &dyn Probe,
    kind: PkgKind,
    file: &Path,
) -> Result<String, String> {
    let quoted = shell_quote(&file.to_string_lossy());
    match kind {
        PkgKind::Pacman => Ok(format!("sudo pacman -U -- {quoted}")),
        PkgKind::Deb => Ok(format!("sudo apt-get install -- {quoted}")),
        PkgKind::Rpm => rpm_manager(probe)
            .map(|m| format!("sudo {m} install -- {quoted}"))
            .ok_or_else(|| {
                "No supported package manager found to install this update and its dependencies."
                    .into()
            }),
    }
}

/// The version the owning package manager reports, for watching an
/// upgrade land.
pub fn installed_version(probe: &dyn Probe, install: &Install) -> Option<String> {
    match install {
        Install::Homebrew { brew } => brew_version(probe, brew),
        Install::Aur { pkg, .. }
        | Install::Package {
            kind: PkgKind::Pacman,
            pkg,
        } => {
            // "sshclient 0.1.7-1" → "0.1.7"
            let out = probe.run("pacman", &["-Q", pkg])?;
            out.split_whitespace()
                .nth(1)
                .map(|v| v.split('-').next().unwrap_or(v).to_owned())
        }
        Install::Package {
            kind: PkgKind::Deb,
            pkg,
        } => {
            let out = probe.run("dpkg-query", &["-W", "-f", "${Version}", pkg])?;
            out.split('-').next().map(str::to_owned)
        }
        Install::Package {
            kind: PkgKind::Rpm,
            pkg,
        } => probe.run("rpm", &["-q", "--queryformat", "%{VERSION}", pkg]),
        _ => None,
    }
}

#[cfg(test)]
#[path = "install_tests.rs"]
pub(crate) mod tests;
