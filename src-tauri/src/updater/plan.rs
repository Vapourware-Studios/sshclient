//! The release on offer (from the signed-updates manifest, `latest.json`)
//! and what installing it would do for a given install. The automatic check
//! and the Settings button both go through `build_plan`, so they can only
//! ever offer the same upgrade.

use std::cmp::Ordering;
use std::path::Path;

use serde_json::Value;

use super::install::{Install, PkgKind, Probe, compare_versions, repository_upgrade_command};

pub const REPO_URL: &str = "https://github.com/Vapourware-Studios/sshclient";
/// A static file on the release, not api.github.com: no rate limit.
pub const MANIFEST_URL: &str =
    "https://github.com/Vapourware-Studios/sshclient/releases/latest/download/latest.json";
/// Release notes are shown in a scrolling panel; a runaway changelog would
/// only bloat the reply.
const MAX_NOTES_CHARS: usize = 8000;

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    pub name: String,
    pub url: String,
    pub published_at: Option<String>,
    pub notes: String,
    /// The updater targets the manifest has signed artifacts for.
    pub platforms: Vec<String>,
}

pub fn parse_manifest(json: &Value) -> Option<Release> {
    let version = json
        .get("version")?
        .as_str()?
        .trim_start_matches('v')
        .to_owned();
    if version.is_empty() {
        return None;
    }
    let text = |key: &str| json.get(key).and_then(Value::as_str).map(str::to_owned);
    let platforms = json
        .get("platforms")
        .and_then(Value::as_object)
        .map(|p| p.keys().cloned().collect())
        .unwrap_or_default();
    Some(Release {
        name: format!("v{version}"),
        url: format!("{REPO_URL}/releases/tag/v{version}"),
        published_at: text("pub_date"),
        notes: text("notes")
            .unwrap_or_default()
            .chars()
            .take(MAX_NOTES_CHARS)
            .collect(),
        platforms,
        version,
    })
}

pub fn is_newer(release: &Release, current: &str) -> bool {
    compare_versions(&release.version, current) == Ordering::Greater
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Downloaded, verified and applied by the updater plugin; ends in a restart.
    InApp,
    /// Run in the background (Homebrew needs no root); `fallback` is the
    /// command offered in a terminal if that fails.
    Auto { fallback: String },
    /// A command for the user to run in the in-app terminal.
    Terminal {
        command: String,
        needs_root: bool,
        uses_repository: bool,
    },
    /// Download the signed package for `target` first, then hand over the
    /// install command.
    Download { kind: PkgKind, target: String },
    /// Nothing automatic: open the release page.
    Page,
}

impl Plan {
    /// How the UI describes it: `in-app`, `auto`, `terminal` or `page`.
    pub fn kind(&self) -> &'static str {
        match self {
            Plan::InApp => "in-app",
            Plan::Auto { .. } => "auto",
            Plan::Terminal { .. } | Plan::Download { .. } => "terminal",
            Plan::Page => "page",
        }
    }

    pub fn needs_root(&self) -> bool {
        matches!(
            self,
            Plan::Download { .. }
                | Plan::Terminal {
                    needs_root: true,
                    ..
                }
        )
    }

    /// The automatic check's dialog text for this plan.
    pub fn prompt_detail(&self, current: &str) -> String {
        let how = match self {
            Plan::Auto { .. } => {
                "This installs it for you in the background; you'll be asked to restart when it's done."
            }
            Plan::Terminal {
                uses_repository: true,
                ..
            } => {
                "This opens an in-app terminal to update through your configured package repository. Press Enter to run the command; your package manager may ask for your password."
            }
            Plan::Download { .. } => {
                "This downloads the new package and opens an in-app terminal with the install command ready — press Enter to run it. It asks for your password because replacing a system package needs root."
            }
            _ => {
                "This opens an in-app terminal with the upgrade command ready — press Enter to run it."
            }
        };
        format!("You're on {current}. {how}")
    }
}

pub fn build_plan(install: &Install, release: &Release, arch: &str, probe: &dyn Probe) -> Plan {
    match install {
        Install::Installer | Install::AppImage => Plan::InApp,
        Install::Homebrew { .. } => Plan::Auto {
            fallback: format!(
                "brew update && brew upgrade --greedy --cask {}",
                super::install::HOMEBREW_CASK
            ),
        },
        // Handing an AUR helper a downloaded file would leave two copies of
        // the app in the package database.
        Install::Aur { helper, .. } => Plan::Terminal {
            command: helper.clone(),
            needs_root: false,
            uses_repository: false,
        },
        Install::Package { kind, pkg } => package_plan(*kind, pkg, release, arch, probe),
        Install::Manual => Plan::Page,
    }
}

fn package_plan(
    kind: PkgKind,
    pkg: &str,
    release: &Release,
    arch: &str,
    probe: &dyn Probe,
) -> Plan {
    if let Some(command) = repository_upgrade_command(probe, kind, pkg) {
        return Plan::Terminal {
            command,
            needs_root: true,
            uses_repository: true,
        };
    }
    let target = format!("linux-{arch}-{}", kind.name());
    if release.platforms.contains(&target) {
        Plan::Download { kind, target }
    } else {
        Plan::Page
    }
}

/// Where a downloaded package is staged: its own name, so the terminal
/// command says what it installs.
pub fn package_file_name(kind: PkgKind, version: &str, arch: &str) -> String {
    let ext = match kind {
        PkgKind::Deb => "deb",
        PkgKind::Rpm => "rpm",
        PkgKind::Pacman => "pkg.tar.zst",
    };
    let name = format!("sshclient_{version}_{arch}.{ext}");
    // Never a path: the version comes from the manifest.
    Path::new(&name).file_name().map_or_else(
        || "sshclient-update".into(),
        |n| n.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::install::tests::FakeProbe;
    use serde_json::json;

    fn manifest() -> Value {
        json!({
            "version": "v0.3.0",
            "notes": "Fixes",
            "pub_date": "2026-12-01T10:00:00Z",
            "platforms": {
                "darwin-aarch64": { "url": "https://example.com/a.tar.gz", "signature": "sig" },
                "linux-x86_64-deb": { "url": "https://example.com/a.deb", "signature": "sig" }
            }
        })
    }

    #[test]
    fn the_manifest_gives_version_notes_and_targets() {
        let release = parse_manifest(&manifest()).unwrap();
        assert_eq!(release.version, "0.3.0");
        assert_eq!(
            release.url,
            "https://github.com/Vapourware-Studios/sshclient/releases/tag/v0.3.0"
        );
        assert_eq!(
            release.published_at.as_deref(),
            Some("2026-12-01T10:00:00Z")
        );
        assert_eq!(release.notes, "Fixes");
        assert!(release.platforms.contains(&"linux-x86_64-deb".to_owned()));
        assert!(is_newer(&release, "0.2.0"));
        assert!(!is_newer(&release, "0.3.0"));
        assert_eq!(parse_manifest(&json!({ "notes": "x" })), None);
        let long =
            parse_manifest(&json!({ "version": "1.0.0", "notes": "n".repeat(9000) })).unwrap();
        assert_eq!(long.notes.len(), MAX_NOTES_CHARS);
    }

    #[test]
    fn each_install_gets_its_own_plan() {
        let release = parse_manifest(&manifest()).unwrap();
        let p = FakeProbe::default();
        let plan = |install: Install| build_plan(&install, &release, "x86_64", &p);
        assert_eq!(plan(Install::Installer), Plan::InApp);
        assert_eq!(plan(Install::AppImage).kind(), "in-app");
        assert_eq!(
            plan(Install::Homebrew {
                brew: "/opt/homebrew/bin/brew".into()
            }),
            Plan::Auto {
                fallback: "brew update && brew upgrade --greedy --cask sshclient".into()
            }
        );
        assert_eq!(
            plan(Install::Aur {
                pkg: "sshclient-bin".into(),
                helper: "yay -S sshclient-bin".into()
            })
            .kind(),
            "terminal"
        );
        let deb = plan(Install::Package {
            kind: PkgKind::Deb,
            pkg: "sshclient".into(),
        });
        assert_eq!(
            deb,
            Plan::Download {
                kind: PkgKind::Deb,
                target: "linux-x86_64-deb".into()
            }
        );
        assert!(deb.needs_root());
        assert_eq!(
            plan(Install::Package {
                kind: PkgKind::Rpm,
                pkg: "sshclient".into()
            }),
            Plan::Page,
            "no signed rpm in this release"
        );
        assert_eq!(plan(Install::Manual), Plan::Page);
    }

    #[test]
    fn staged_packages_are_named_for_what_they_install() {
        assert_eq!(
            package_file_name(PkgKind::Deb, "0.3.0", "x86_64"),
            "sshclient_0.3.0_x86_64.deb"
        );
        assert_eq!(
            package_file_name(PkgKind::Pacman, "0.3.0", "aarch64"),
            "sshclient_0.3.0_aarch64.pkg.tar.zst"
        );
        assert_eq!(
            package_file_name(PkgKind::Rpm, "../../x", "x86_64"),
            "x_x86_64.rpm"
        );
    }
}
