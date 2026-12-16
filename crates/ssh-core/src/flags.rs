//! The "SSH Flags" field on a connection, parsed. Port of `src/main/sshFlags.js`.
//!
//! The field takes OpenSSH-style `Key=value` pairs, but only the fixed set named
//! here does anything. Anything else is reported back as unsupported rather than
//! silently dropped. The connection's identity and credentials can never be set
//! from here: they come from the saved host.

use std::path::PathBuf;
use std::time::Duration;

const MAX_SECONDS: u64 = 86_400;
const MAX_MS: u64 = MAX_SECONDS * 1000;
const MAX_COUNT: u64 = 1000;

/// The flag names to offer in the UI, in their conventional spelling.
pub const SUPPORTED_FLAGS: &[&str] = &[
    "ServerAliveInterval",
    "ServerAliveCountMax",
    "ConnectTimeout",
    "Compression",
    "ForwardAgent",
];

const RESERVED: &[&str] = &[
    "host",
    "hostname",
    "port",
    "user",
    "username",
    "password",
    "passphrase",
    "privatekey",
    "privatekeypath",
    "identityfile",
    "agent",
];

const TRUE_VALUES: &[&str] = &["yes", "true", "1", "on"];
const FALSE_VALUES: &[&str] = &["no", "false", "0", "off"];

/// Where the local SSH agent lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSocket {
    /// A Unix socket, from `SSH_AUTH_SOCK`.
    Unix(PathBuf),
    /// Windows: the OpenSSH agent pipe, falling back to Pageant.
    WindowsSystem,
}

/// The local agent, if one is reachable. Unix-likes advertise it in the
/// environment; Windows always has a well-known place to try.
pub fn default_agent_socket() -> Option<AgentSocket> {
    if let Some(sock) = std::env::var_os("SSH_AUTH_SOCK").filter(|s| !s.is_empty()) {
        return Some(AgentSocket::Unix(PathBuf::from(sock)));
    }
    cfg!(windows).then_some(AgentSocket::WindowsSystem)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlagOptions {
    pub keepalive_interval: Option<Duration>,
    pub keepalive_count_max: Option<usize>,
    pub compress: Option<bool>,
    pub ready_timeout: Option<Duration>,
    pub agent_forward: Option<bool>,
    pub agent: Option<AgentSocket>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedFlags {
    pub options: FlagOptions,
    /// Every problem found, not just the first, so a typo fix does not
    /// immediately send the user back for the next one.
    pub errors: Vec<String>,
}

#[derive(Clone, Copy)]
enum Field {
    KeepaliveInterval,
    KeepaliveCountMax,
    Compress,
    ReadyTimeout,
    AgentForward,
}

#[derive(Clone, Copy)]
enum Kind {
    Seconds { min: u64, max: u64 },
    Ms { min: u64, max: u64 },
    Int { min: u64, max: u64 },
    Bool,
}

fn spec(lower_name: &str) -> Option<(Field, Kind)> {
    let seconds = Kind::Seconds {
        min: 1,
        max: MAX_SECONDS,
    };
    let ms = Kind::Ms {
        min: 1000,
        max: MAX_MS,
    };
    let count = Kind::Int {
        min: 1,
        max: MAX_COUNT,
    };
    Some(match lower_name {
        "serveraliveinterval" => (Field::KeepaliveInterval, seconds),
        "keepaliveinterval" => (Field::KeepaliveInterval, ms),
        "serveralivecountmax" | "keepalivecountmax" => (Field::KeepaliveCountMax, count),
        "compression" | "compress" => (Field::Compress, Kind::Bool),
        "connecttimeout" => (Field::ReadyTimeout, seconds),
        "readytimeout" => (Field::ReadyTimeout, ms),
        "forwardagent" | "agentforwarding" => (Field::AgentForward, Kind::Bool),
        _ => return None,
    })
}

enum Value {
    Bool(bool),
    Number(u64),
    Millis(u64),
}

fn coerce(kind: Kind, name: &str, raw: &str) -> Result<Value, String> {
    let (min, max) = match kind {
        Kind::Bool => {
            let lower = raw.to_ascii_lowercase();
            if TRUE_VALUES.contains(&lower.as_str()) {
                return Ok(Value::Bool(true));
            }
            if FALSE_VALUES.contains(&lower.as_str()) {
                return Ok(Value::Bool(false));
            }
            return Err(format!("{name} must be yes or no (got \"{raw}\")"));
        }
        Kind::Seconds { min, max } | Kind::Ms { min, max } | Kind::Int { min, max } => (min, max),
    };
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{name} must be a whole number (got \"{raw}\")"));
    }
    let out_of_range = || format!("{name} must be between {min} and {max} (got \"{raw}\")");
    let num: u64 = raw.parse().map_err(|_| out_of_range())?;
    if num < min || num > max {
        return Err(out_of_range());
    }
    Ok(match kind {
        Kind::Seconds { .. } => Value::Millis(num * 1000),
        Kind::Ms { .. } => Value::Millis(num),
        _ => Value::Number(num),
    })
}

fn apply(options: FlagOptions, field: Field, value: Value) -> FlagOptions {
    match (field, value) {
        (Field::KeepaliveInterval, Value::Millis(ms)) => FlagOptions {
            keepalive_interval: Some(Duration::from_millis(ms)),
            ..options
        },
        (Field::ReadyTimeout, Value::Millis(ms)) => FlagOptions {
            ready_timeout: Some(Duration::from_millis(ms)),
            ..options
        },
        (Field::KeepaliveCountMax, Value::Number(n)) => FlagOptions {
            keepalive_count_max: usize::try_from(n).ok(),
            ..options
        },
        (Field::Compress, Value::Bool(b)) => FlagOptions {
            compress: Some(b),
            ..options
        },
        (Field::AgentForward, Value::Bool(b)) => FlagOptions {
            agent_forward: Some(b),
            ..options
        },
        _ => options,
    }
}

fn parse_token(token: &str) -> Result<(Field, Value), String> {
    let Some(eq) = token.find('=').filter(|&i| i > 0) else {
        return Err(format!(
            "Invalid flag format: \"{token}\" (expected Key=value)"
        ));
    };
    let name = token[..eq].trim();
    let raw = token[eq + 1..].trim();
    let lower = name.to_ascii_lowercase();
    if raw.is_empty() {
        return Err(format!("{name} needs a value"));
    }
    if RESERVED.contains(&lower.as_str()) {
        return Err(format!(
            "{name} cannot be set here — it comes from the saved host"
        ));
    }
    let Some((field, kind)) = spec(&lower) else {
        return Err(format!(
            "Unsupported flag: \"{name}\". Supported: {}",
            SUPPORTED_FLAGS.join(", ")
        ));
    };
    Ok((field, coerce(kind, name, raw)?))
}

/// Turns the flags field into the options it stands for. `agent_socket` says
/// where the local agent is; production passes [`default_agent_socket`].
pub fn parse_flags(input: &str, agent_socket: impl Fn() -> Option<AgentSocket>) -> ParsedFlags {
    let mut errors = Vec::new();
    let mut options = FlagOptions::default();

    for token in input.split_whitespace() {
        match parse_token(token) {
            Ok((field, value)) => options = apply(options, field, value),
            Err(message) => errors.push(message),
        }
    }

    // The switch alone is not enough: without a real agent behind it the
    // connect would fail with an error naming neither the flag nor the socket.
    if options.agent_forward == Some(true) {
        match agent_socket() {
            Some(socket) => options.agent = Some(socket),
            None => {
                errors.push(if cfg!(windows) {
                    "ForwardAgent needs Pageant or the OpenSSH agent service running".into()
                } else {
                    "ForwardAgent needs a running SSH agent (SSH_AUTH_SOCK is not set)".into()
                });
                options.agent_forward = None;
            }
        }
    }

    ParsedFlags { options, errors }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_agent() -> Option<AgentSocket> {
        None
    }
    fn parse(input: &str) -> ParsedFlags {
        parse_flags(input, no_agent)
    }

    #[test]
    fn empty_input_is_not_an_error() {
        for input in ["", "   "] {
            assert_eq!(parse(input), ParsedFlags::default());
        }
    }

    #[test]
    fn openssh_names_map_onto_the_options() {
        let parsed = parse("ServerAliveInterval=30 ServerAliveCountMax=4 ConnectTimeout=15");
        assert!(parsed.errors.is_empty());
        assert_eq!(
            parsed.options.keepalive_interval,
            Some(Duration::from_secs(30))
        );
        assert_eq!(parsed.options.keepalive_count_max, Some(4));
        assert_eq!(parsed.options.ready_timeout, Some(Duration::from_secs(15)));
    }

    #[test]
    fn names_are_case_insensitive_and_ms_aliases_stay_in_ms() {
        assert_eq!(parse("compression=YES").options.compress, Some(true));
        assert_eq!(
            parse("keepaliveInterval=30000").options.keepalive_interval,
            Some(Duration::from_millis(30000))
        );
        assert_eq!(
            parse("readytimeout=20000").options.ready_timeout,
            Some(Duration::from_millis(20000))
        );
    }

    #[test]
    fn every_boolean_spelling_is_accepted_and_nothing_else() {
        for yes in ["yes", "true", "1", "on", "YES"] {
            assert_eq!(
                parse(&format!("Compression={yes}")).options.compress,
                Some(true),
                "{yes}"
            );
        }
        for no in ["no", "false", "0", "off"] {
            assert_eq!(
                parse(&format!("Compression={no}")).options.compress,
                Some(false),
                "{no}"
            );
        }
        let parsed = parse("Compression=maybe");
        assert_eq!(parsed.options, FlagOptions::default());
        assert!(parsed.errors[0].contains("must be yes or no"));
    }

    #[test]
    fn unsupported_flags_are_reported_never_passed_through() {
        let parsed = parse("StrictHostKeyChecking=no");
        assert_eq!(parsed.options, FlagOptions::default());
        assert_eq!(parsed.errors.len(), 1);
        assert!(parsed.errors[0].contains("Unsupported flag: \"StrictHostKeyChecking\""));
        for name in SUPPORTED_FLAGS {
            assert!(parsed.errors[0].contains(name));
        }
    }

    #[test]
    fn identity_and_credentials_cannot_be_set_through_flags() {
        for token in [
            "host=other.example",
            "hostname=other.example",
            "port=2222",
            "username=root",
            "password=hunter2",
            "privateKey=whatever",
            "identityFile=/tmp/id",
            "agent=/tmp/evil.sock",
        ] {
            let parsed = parse(token);
            assert_eq!(parsed.options, FlagOptions::default(), "{token}");
            assert!(
                parsed.errors[0].contains("comes from the saved host"),
                "{token}"
            );
        }
    }

    #[test]
    fn numeric_flags_reject_anything_not_a_number_in_range() {
        for token in [
            "ServerAliveInterval=abc",
            "ServerAliveInterval=1.5",
            "ServerAliveInterval=-5",
        ] {
            let parsed = parse(token);
            assert_eq!(parsed.options, FlagOptions::default(), "{token}");
            assert!(parsed.errors[0].contains("whole number"), "{token}");
        }
        for token in [
            "ServerAliveInterval=0",
            "ServerAliveInterval=99999999",
            "ServerAliveInterval=99999999999999999999999",
        ] {
            let parsed = parse(token);
            assert_eq!(parsed.options, FlagOptions::default(), "{token}");
            assert!(parsed.errors[0].contains("between 1 and 86400"), "{token}");
        }
    }

    #[test]
    fn malformed_tokens_are_reported_without_stopping_the_rest() {
        let parsed = parse("nonsense Compression=yes =30 ServerAliveInterval=");
        assert_eq!(parsed.options.compress, Some(true));
        assert_eq!(parsed.errors.len(), 3);
        assert!(parsed.errors[0].contains("Invalid flag format: \"nonsense\""));
        assert!(parsed.errors[1].contains("Invalid flag format: \"=30\""));
        assert!(parsed.errors[2].contains("ServerAliveInterval needs a value"));
    }

    #[test]
    fn agent_forwarding_carries_the_socket_not_just_the_switch() {
        let sock = AgentSocket::Unix(PathBuf::from("/tmp/agent.sock"));
        let parsed = parse_flags("ForwardAgent=yes", || Some(sock.clone()));
        assert!(parsed.errors.is_empty());
        assert_eq!(parsed.options.agent_forward, Some(true));
        assert_eq!(parsed.options.agent, Some(sock));

        let off = parse_flags("ForwardAgent=no", || panic!("off never needs an agent"));
        assert_eq!(off.options.agent_forward, Some(false));
        assert_eq!(off.options.agent, None);
    }

    #[test]
    fn agent_forwarding_is_refused_not_half_configured_without_an_agent() {
        let parsed = parse("ForwardAgent=yes");
        assert!(parsed.errors[0].contains("ForwardAgent needs"));
        assert_eq!(parsed.options.agent_forward, None);
        assert_eq!(parsed.options.agent, None);
    }
}
