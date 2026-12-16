//! Tests for `install.rs`: install detection and upgrade commands
//! against a fake system.

use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub struct FakeProbe {
    pub env: HashMap<String, String>,
    pub bins: HashSet<String>,
    pub runs: HashMap<String, String>,
    pub files: HashMap<String, String>,
    pub dirs: HashMap<PathBuf, Vec<String>>,
}

impl Probe for FakeProbe {
    fn env(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }
    fn has(&self, bin: &str) -> bool {
        self.bins.contains(bin)
    }
    fn run(&self, bin: &str, args: &[&str]) -> Option<String> {
        self.runs.get(&format!("{bin} {}", args.join(" "))).cloned()
    }
    fn read(&self, path: &str) -> Option<String> {
        self.files.get(path).cloned()
    }
    fn subdirs(&self, path: &Path) -> Option<Vec<String>> {
        self.dirs.get(path).cloned()
    }
    fn exists(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }
}

fn probe(bins: &[&str], runs: &[(&str, &str)]) -> FakeProbe {
    FakeProbe {
        bins: bins.iter().map(|b| (*b).to_owned()).collect(),
        runs: runs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        ..FakeProbe::default()
    }
}

const EXE: &str = "/usr/bin/sshclient";

#[test]
fn versions_compare_numerically() {
    assert_eq!(compare_versions("0.1.8", "0.1.7"), Ordering::Greater);
    assert_eq!(compare_versions("v0.2.0", "0.10.0"), Ordering::Less);
    assert_eq!(compare_versions("1.2.3", "v1.2.3"), Ordering::Equal);
    assert_eq!(compare_versions("1.2", "1.2.0"), Ordering::Equal);
}

#[test]
fn homebrew_is_found_through_the_caskroom_before_asking_brew() {
    let mut p = FakeProbe::default();
    p.files
        .insert("/opt/homebrew/bin/brew".into(), String::new());
    p.dirs.insert(
        "/opt/homebrew/Caskroom/sshclient".into(),
        vec!["0.1.9".into(), "0.1.10".into()],
    );
    let install = describe_install("macos", &p, Path::new(EXE));
    assert_eq!(
        install,
        Install::Homebrew {
            brew: "/opt/homebrew/bin/brew".into()
        }
    );
    assert_eq!(installed_version(&p, &install).as_deref(), Some("0.1.10"));

    let mut listed = probe(
        &[],
        &[(
            "/usr/local/bin/brew list --cask sshclient --versions",
            "sshclient 0.2.0",
        )],
    );
    listed
        .files
        .insert("/usr/local/bin/brew".into(), String::new());
    assert_eq!(
        brew_version(&listed, Path::new("/usr/local/bin/brew")).as_deref(),
        Some("0.2.0")
    );
}

#[test]
fn a_mac_with_brew_but_no_cask_updates_in_place() {
    let mut p = FakeProbe::default();
    p.files
        .insert("/opt/homebrew/bin/brew".into(), String::new());
    assert_eq!(
        describe_install("macos", &p, Path::new(EXE)),
        Install::Installer
    );
    assert_eq!(
        describe_install("windows", &p, Path::new(EXE)),
        Install::Installer
    );
}

#[test]
fn linux_installs_are_told_apart_by_who_owns_the_binary() {
    let mut appimage = FakeProbe::default();
    appimage
        .env
        .insert("APPIMAGE".into(), "/opt/demo/app.AppImage".into());
    assert_eq!(
        describe_install("linux", &appimage, Path::new(EXE)),
        Install::AppImage
    );

    let pacman = probe(
        &["pacman"],
        &[("pacman -Qoq /usr/bin/sshclient", "sshclient\n")],
    );
    assert_eq!(
        describe_install("linux", &pacman, Path::new(EXE)),
        Install::Package {
            kind: PkgKind::Pacman,
            pkg: "sshclient".into()
        }
    );

    let aur = probe(
        &["pacman", "paru"],
        &[("pacman -Qoq /usr/bin/sshclient", "sshclient-bin")],
    );
    assert_eq!(
        describe_install("linux", &aur, Path::new(EXE)),
        Install::Aur {
            pkg: "sshclient-bin".into(),
            helper: "paru -S sshclient-bin".into()
        }
    );

    let deb = probe(
        &["dpkg"],
        &[(
            "dpkg -S /usr/bin/sshclient",
            "sshclient: /usr/bin/sshclient",
        )],
    );
    assert_eq!(
        describe_install("linux", &deb, Path::new(EXE)).channel(),
        "deb"
    );

    let rpm = probe(
        &["rpm"],
        &[(
            "rpm -qf --queryformat %{NAME} /usr/bin/sshclient",
            "file /usr/bin/sshclient is not owned by any package",
        )],
    );
    assert_eq!(
        describe_install("linux", &rpm, Path::new(EXE)),
        Install::Manual
    );
}

#[test]
fn repository_installs_upgrade_through_the_repository() {
    let mut p = probe(&["dnf"], &[]);
    p.files.insert(
        APT_SOURCES.into(),
        format!("URIs: https://github.com/{REPO_MARKER}releases/download/repo-apt/"),
    );
    assert_eq!(
        repository_upgrade_command(&p, PkgKind::Deb, "sshclient").as_deref(),
        Some("sudo apt-get update && sudo apt-get install --only-upgrade -- sshclient")
    );
    assert_eq!(repository_upgrade_command(&p, PkgKind::Deb, "demo"), None);
    p.files.insert(
        RPM_REPOS[0].into(),
        format!("baseurl=https://github.com/{REPO_MARKER}\nenabled = 0"),
    );
    assert_eq!(
        repository_upgrade_command(&p, PkgKind::Rpm, "sshclient"),
        None
    );
    p.files.insert(
        RPM_REPOS[1].into(),
        format!("baseurl=https://github.com/{REPO_MARKER}"),
    );
    assert_eq!(
        repository_upgrade_command(&p, PkgKind::Rpm, "sshclient").as_deref(),
        Some("sudo dnf upgrade --refresh -- sshclient")
    );

    let arch = probe(
        &[],
        &[(
            "pacman-conf --repo vapourware-studios Server",
            "https://github.com/Vapourware-Studios/linux-packages/releases/download/repo-arch-x86_64",
        )],
    );
    assert_eq!(
        repository_upgrade_command(&arch, PkgKind::Pacman, "sshclient").as_deref(),
        Some("sudo pacman -Syu -- sshclient")
    );
    assert_eq!(
        repository_upgrade_command(&FakeProbe::default(), PkgKind::Pacman, "sshclient"),
        None
    );
}

#[test]
fn downloaded_packages_install_with_quoted_literal_paths() {
    let p = probe(&["zypper"], &[]);
    assert_eq!(
        local_install_command(&p, PkgKind::Deb, Path::new("/tmp/demo.deb")).unwrap(),
        "sudo apt-get install -- '/tmp/demo.deb'"
    );
    assert_eq!(
        local_install_command(&p, PkgKind::Rpm, Path::new("/tmp/demo.rpm")).unwrap(),
        "sudo zypper install -- '/tmp/demo.rpm'"
    );
    assert!(
        local_install_command(
            &FakeProbe::default(),
            PkgKind::Rpm,
            Path::new("/tmp/demo.rpm")
        )
        .unwrap_err()
        .contains("package manager")
    );
    assert_eq!(
        local_install_command(&p, PkgKind::Deb, Path::new("/tmp/demo's $(touch demo).deb"))
            .unwrap(),
        r#"sudo apt-get install -- '/tmp/demo'"'"'s $(touch demo).deb'"#
    );
}

#[test]
fn installed_versions_drop_the_package_release() {
    let p = probe(
        &[],
        &[
            ("pacman -Q sshclient", "sshclient 0.1.7-1"),
            ("dpkg-query -W -f ${Version} sshclient", "0.2.0-1"),
        ],
    );
    let pacman = Install::Package {
        kind: PkgKind::Pacman,
        pkg: "sshclient".into(),
    };
    let deb = Install::Package {
        kind: PkgKind::Deb,
        pkg: "sshclient".into(),
    };
    assert_eq!(installed_version(&p, &pacman).as_deref(), Some("0.1.7"));
    assert_eq!(installed_version(&p, &deb).as_deref(), Some("0.2.0"));
}
