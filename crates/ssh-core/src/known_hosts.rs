//! Trust-on-first-use host keys. Port of `verifyHostKey` in `src/main/ssh.js`.

use crate::events::{HostKeyPrompt, KnownHosts, SessionEvents};

/// Whether to go ahead with this host key. Asks the user when the key is new
/// or has changed, and remembers a yes. A failed write counts as a no: better
/// to ask again next time than to trust a key we could not record.
pub(crate) async fn verify_host_key(
    session: &str,
    host: &str,
    port: u16,
    fingerprint: &str,
    known: &dyn KnownHosts,
    events: &dyn SessionEvents,
) -> bool {
    let previous = known.get(host, port);
    if previous.as_deref() == Some(fingerprint) {
        return true;
    }
    let prompt = HostKeyPrompt {
        host: host.to_string(),
        port,
        fingerprint: fingerprint.to_string(),
        changed: previous.is_some(),
        previous_fingerprint: previous,
    };
    if !events.confirm_host_key(session, prompt).await {
        return false;
    }
    match known.trust(host, port, fingerprint) {
        Ok(()) => true,
        Err(message) => {
            events.log(
                session,
                &format!("Could not save host key: {message}"),
                crate::events::LogLevel::Error,
            );
            false
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;
    use crate::events::*;

    #[derive(Default)]
    pub struct MemoryHosts {
        pub keys: Mutex<HashMap<(String, u16), String>>,
        pub fail_writes: bool,
    }
    impl KnownHosts for MemoryHosts {
        fn get(&self, host: &str, port: u16) -> Option<String> {
            self.keys
                .lock()
                .unwrap()
                .get(&(host.to_string(), port))
                .cloned()
        }
        fn trust(&self, host: &str, port: u16, fp: &str) -> Result<(), String> {
            if self.fail_writes {
                return Err("disk full".into());
            }
            self.keys
                .lock()
                .unwrap()
                .insert((host.to_string(), port), fp.to_string());
            Ok(())
        }
    }

    #[derive(Default)]
    struct Answers {
        trust: bool,
        asked: Mutex<Vec<HostKeyPrompt>>,
    }
    impl SessionEvents for Answers {
        fn progress(&self, _: &str, _: Stage) {}
        fn log(&self, _: &str, _: &str, _: LogLevel) {}
        fn ready(&self, _: &str) {}
        fn data(&self, _: &str, _: &str, _: u64) {}
        fn closed(&self, _: &str, _: CloseInfo) {}
        fn error(&self, _: &str, _: &str) {}
        fn recording(&self, _: &str, _: Recording) {}
        fn confirm_host_key(&self, _: &str, prompt: HostKeyPrompt) -> BoxFuture<bool> {
            self.asked.lock().unwrap().push(prompt);
            let trust = self.trust;
            Box::pin(async move { trust })
        }
        fn request_password(&self, _: &str, _: PasswordPrompt) -> BoxFuture<Option<String>> {
            Box::pin(async { None })
        }
    }

    #[tokio::test]
    async fn a_known_key_passes_without_asking() {
        let hosts = MemoryHosts::default();
        hosts.trust("h", 22, "aa").unwrap();
        let events = Answers::default();
        assert!(verify_host_key("s", "h", 22, "aa", &hosts, &events).await);
        assert!(events.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_new_key_is_asked_about_and_remembered() {
        let hosts = MemoryHosts::default();
        let events = Answers {
            trust: true,
            ..Default::default()
        };
        assert!(verify_host_key("s", "h", 22, "aa", &hosts, &events).await);
        assert_eq!(hosts.get("h", 22).as_deref(), Some("aa"));
        assert!(!events.asked.lock().unwrap()[0].changed);
    }

    #[tokio::test]
    async fn a_changed_key_says_so_and_a_no_is_not_remembered() {
        let hosts = MemoryHosts::default();
        hosts.trust("h", 22, "old").unwrap();
        let events = Answers {
            trust: false,
            ..Default::default()
        };
        assert!(!verify_host_key("s", "h", 22, "new", &hosts, &events).await);
        let asked = events.asked.lock().unwrap();
        assert!(asked[0].changed);
        assert_eq!(asked[0].previous_fingerprint.as_deref(), Some("old"));
        assert_eq!(hosts.get("h", 22).as_deref(), Some("old"));
    }

    #[tokio::test]
    async fn a_key_that_cannot_be_saved_is_not_trusted() {
        let hosts = MemoryHosts {
            fail_writes: true,
            ..Default::default()
        };
        let events = Answers {
            trust: true,
            ..Default::default()
        };
        assert!(!verify_host_key("s", "h", 22, "aa", &hosts, &events).await);
    }
}
