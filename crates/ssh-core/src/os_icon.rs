//! Guessing a host's OS for its icon, from one probe command run after login.

use std::sync::LazyLock;

use regex::Regex;

/// Runs on the remote; output feeds [`detect_os_icon`].
pub const OS_PROBE_COMMAND: &str = "cat /etc/os-release 2>/dev/null; \
grep -qi raspberry /proc/device-tree/model 2>/dev/null && echo RASPBERRY_PI_MODEL; \
uname -s 2>/dev/null";

const OS_ID_TO_ICON: &[(&str, &str)] = &[
    ("ubuntu", "ubuntu"),
    ("debian", "debian"),
    ("raspbian", "raspberrypi"),
    ("fedora", "fedora"),
    ("centos", "centos"),
    ("rhel", "redhat"),
    ("rocky", "rockylinux"),
    ("almalinux", "almalinux"),
    ("arch", "archlinux"),
    ("opensuse", "opensuse"),
    ("sles", "opensuse"),
    ("alpine", "alpinelinux"),
    ("freebsd", "freebsd"),
];

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?im)^ID=["']?([\w.-]+)"#).unwrap());
static ID_LIKE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?im)^ID_LIKE=["']?([\w.\- ]+)"#).unwrap());
static DARWIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)^Darwin").unwrap());
static FREEBSD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)^FreeBSD").unwrap());
static LINUX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?im)^Linux").unwrap());

pub fn detect_os_icon(probe_output: &str) -> Option<&'static str> {
    if probe_output.contains("RASPBERRY_PI_MODEL") {
        return Some("raspberrypi");
    }

    let id = ID.captures(probe_output).map(|c| c[1].to_string());
    let like = ID_LIKE
        .captures(probe_output)
        .map(|c| {
            c[1].split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let hit = id.into_iter().chain(like).find_map(|candidate| {
        let lower = candidate.to_lowercase();
        OS_ID_TO_ICON
            .iter()
            .find(|(os, _)| *os == lower)
            .map(|(_, icon)| *icon)
    });
    if hit.is_some() {
        return hit;
    }

    [
        (&*DARWIN, "apple"),
        (&*FREEBSD, "freebsd"),
        (&*LINUX, "linux"),
    ]
    .into_iter()
    .find_map(|(re, icon)| re.is_match(probe_output).then_some(icon))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_release(id: &str, id_like: Option<&str>) -> String {
        let like = id_like
            .map(|l| format!("ID_LIKE={l}\n"))
            .unwrap_or_default();
        format!("NAME=\"whatever\"\nID={id}\n{like}VERSION_ID=\"1\"\n")
    }

    #[test]
    fn matches_known_distro_ids() {
        for (id, icon) in [
            ("ubuntu", "ubuntu"),
            ("debian", "debian"),
            ("fedora", "fedora"),
            ("centos", "centos"),
            ("rhel", "redhat"),
            ("arch", "archlinux"),
            ("alpine", "alpinelinux"),
        ] {
            assert_eq!(detect_os_icon(&os_release(id, None)), Some(icon), "{id}");
        }
    }

    #[test]
    fn falls_back_to_id_like_for_derivatives() {
        assert_eq!(
            detect_os_icon(&os_release("linuxmint", Some("ubuntu debian"))),
            Some("ubuntu")
        );
        assert_eq!(
            detect_os_icon(&os_release("pop", Some("ubuntu debian"))),
            Some("ubuntu")
        );
    }

    #[test]
    fn raspberry_pi_marker_wins_regardless_of_distro() {
        let probe = format!("{}RASPBERRY_PI_MODEL\nLinux\n", os_release("debian", None));
        assert_eq!(detect_os_icon(&probe), Some("raspberrypi"));
    }

    #[test]
    fn falls_back_to_uname_without_os_release() {
        assert_eq!(detect_os_icon("Darwin\n"), Some("apple"));
        assert_eq!(detect_os_icon("FreeBSD\n"), Some("freebsd"));
        assert_eq!(detect_os_icon("Linux\n"), Some("linux"));
    }

    #[test]
    fn returns_none_when_nothing_is_recognizable() {
        assert_eq!(detect_os_icon(""), None);
        assert_eq!(
            detect_os_icon("bash: os-release: command not found\n"),
            None
        );
    }
}
