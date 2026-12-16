//! macOS asks each app separately before it may talk to the local network, and
//! a refused app sees the same "host unreachable" as a machine that is off. For
//! local addresses on macOS, say that the permission might be the cause.

use std::io;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LocalNetworkStatus {
    Granted,
    Denied,
    Unknown,
}

static PRIVATE_IPV4: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(10\.|127\.|169\.254\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)").unwrap()
});
static LOCAL_IPV6: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(fe[89ab][0-9a-f]:|f[cd][0-9a-f]{2}:)").unwrap());

/// Addresses that only exist on the network this machine is attached to.
pub fn is_local_network_host(host: &str) -> bool {
    let lower = host.to_lowercase();
    let name = lower.trim_start_matches('[').trim_end_matches(']');
    if name.is_empty() {
        return false;
    }
    PRIVATE_IPV4.is_match(name) || name.ends_with(".local") || LOCAL_IPV6.is_match(name)
}

/// The message to show for a failed TCP connect.
pub fn describe_connect_error(
    err: &io::Error,
    host: &str,
    is_macos: bool,
    status: LocalNetworkStatus,
) -> String {
    let message = err.to_string();
    if !(is_macos && err.kind() == io::ErrorKind::HostUnreachable && is_local_network_host(host)) {
        return message;
    }
    let verb = if status == LocalNetworkStatus::Denied {
        "is"
    } else {
        "may be"
    };
    format!(
        "{message}\n\nmacOS {verb} denying this app access to your local network. \
Check System Settings → Privacy & Security → Local Network."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_addresses_on_the_attached_network() {
        for host in [
            "192.168.1.1",
            "10.0.0.5",
            "172.16.4.2",
            "172.31.0.1",
            "169.254.1.1",
            "nas.local",
            "fe80::1",
            "[fd00::1]",
        ] {
            assert!(is_local_network_host(host), "{host}");
        }
    }

    #[test]
    fn leaves_routable_addresses_alone() {
        for host in [
            "203.0.113.4",
            "2001:470:811::1",
            "example.com",
            "172.32.0.1",
            "8.8.8.8",
            "",
        ] {
            assert!(!is_local_network_host(host), "{host}");
        }
    }

    fn unreachable() -> io::Error {
        io::Error::new(
            io::ErrorKind::HostUnreachable,
            "connect EHOSTUNREACH 192.168.1.1:22",
        )
    }

    #[test]
    fn points_at_the_macos_local_network_setting() {
        let msg = describe_connect_error(
            &unreachable(),
            "192.168.1.1",
            true,
            LocalNetworkStatus::Unknown,
        );
        assert!(msg.contains("Local Network") && msg.contains("may be"));
        let denied = describe_connect_error(
            &unreachable(),
            "192.168.1.1",
            true,
            LocalNetworkStatus::Denied,
        );
        assert!(denied.contains("macOS is denying"));

        // A routable host keeps its own message, and so does a different failure.
        assert_eq!(
            describe_connect_error(
                &unreachable(),
                "203.0.113.4",
                true,
                LocalNetworkStatus::Unknown
            ),
            "connect EHOSTUNREACH 192.168.1.1:22"
        );
        let refused = io::Error::new(io::ErrorKind::ConnectionRefused, "connect ECONNREFUSED");
        assert_eq!(
            describe_connect_error(&refused, "192.168.1.1", true, LocalNetworkStatus::Unknown),
            "connect ECONNREFUSED"
        );
    }

    #[test]
    fn stays_quiet_off_macos() {
        assert_eq!(
            describe_connect_error(
                &unreachable(),
                "192.168.1.1",
                false,
                LocalNetworkStatus::Denied
            ),
            "connect EHOSTUNREACH 192.168.1.1:22"
        );
    }
}
