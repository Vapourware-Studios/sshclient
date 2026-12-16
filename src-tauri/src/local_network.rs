//! macOS asks before an app may reach the local network, and a refusal looks
//! exactly like a machine that is switched off. Sending one mDNS query at
//! startup makes macOS ask then, and tells connect errors what happened.
//! The Rust side of src/main/localNetwork.js.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use ssh_core::net_hint::LocalNetworkStatus;

const MDNS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;
const UNKNOWN: u8 = 0;
const GRANTED: u8 = 1;
const DENIED: u8 = 2;

/// A well-formed query for `_services._dns-sd._udp.local` PTR, the same
/// thing any Bonjour browser opens with.
pub fn service_query() -> Vec<u8> {
    let mut packet = vec![0u8; 12];
    packet[5] = 1; // one question; mDNS queries go unnumbered
    for label in ["_services", "_dns-sd", "_udp", "local"] {
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.push(0);
    packet.extend_from_slice(&[0, 12, 0, 1]); // PTR, IN
    packet
}

pub fn status_from(raw: u8) -> LocalNetworkStatus {
    match raw {
        GRANTED => LocalNetworkStatus::Granted,
        DENIED => LocalNetworkStatus::Denied,
        _ => LocalNetworkStatus::Unknown,
    }
}

fn classify(err: &std::io::Error) -> u8 {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::PermissionDenied
        | ErrorKind::HostUnreachable
        | ErrorKind::NetworkUnreachable => DENIED,
        _ => UNKNOWN,
    }
}

fn probe() -> u8 {
    let send = || -> std::io::Result<()> {
        let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))?;
        socket.send_to(&service_query(), SocketAddrV4::new(MDNS_GROUP, MDNS_PORT))?;
        Ok(())
    };
    match send() {
        Ok(()) => GRANTED,
        Err(err) => {
            eprintln!("[local-network] probe failed: {err}");
            classify(&err)
        }
    }
}

/// Starts the probe on macOS; elsewhere the status stays unknown, which
/// leaves connect errors as they are.
pub fn start_probe(status: Arc<AtomicU8>) {
    if !cfg!(target_os = "macos") {
        return;
    }
    std::thread::spawn(move || status.store(probe(), Ordering::Relaxed));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_matches_the_javascript_packet() {
        let packet = service_query();
        assert_eq!(&packet[..12], &[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&packet[12..22], b"\x09_services");
        assert_eq!(&packet[packet.len() - 5..], &[0, 0, 12, 0, 1]);
        assert_eq!(packet.len(), 12 + 1 + 9 + 1 + 7 + 1 + 4 + 1 + 5 + 1 + 4);
    }

    #[test]
    fn statuses_round_trip() {
        assert_eq!(status_from(GRANTED), LocalNetworkStatus::Granted);
        assert_eq!(status_from(DENIED), LocalNetworkStatus::Denied);
        assert_eq!(status_from(UNKNOWN), LocalNetworkStatus::Unknown);
        assert_eq!(
            classify(&std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            DENIED
        );
    }
}
