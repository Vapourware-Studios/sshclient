//! Host-key and password questions waiting on the user. A question only
//! lives as long as the connection waiting on it: close the tab, lose the
//! session or close the window and it is settled as a refusal, so the
//! connection stops waiting.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;

#[derive(Default)]
pub struct Prompts {
    host_keys: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    passwords: Mutex<HashMap<String, oneshot::Sender<Option<String>>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Prompts {
    pub fn ask_host_key(&self, session: &str) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        lock(&self.host_keys).insert(session.to_owned(), tx);
        rx
    }

    pub fn answer_host_key(&self, session: &str, trust: bool) {
        if let Some(tx) = lock(&self.host_keys).remove(session) {
            let _ = tx.send(trust);
        }
    }

    pub fn ask_password(&self, session: &str) -> oneshot::Receiver<Option<String>> {
        let (tx, rx) = oneshot::channel();
        lock(&self.passwords).insert(session.to_owned(), tx);
        rx
    }

    pub fn answer_password(&self, session: &str, password: Option<String>) {
        if let Some(tx) = lock(&self.passwords).remove(session) {
            let _ = tx.send(password);
        }
    }

    /// Dropping the senders resolves both questions as "no".
    pub fn settle(&self, session: &str) {
        lock(&self.host_keys).remove(session);
        lock(&self.passwords).remove(session);
    }

    pub fn settle_all(&self) {
        lock(&self.host_keys).clear();
        lock(&self.passwords).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn answers_reach_the_waiting_connection() {
        let prompts = Prompts::default();
        let trust = prompts.ask_host_key("s1");
        let password = prompts.ask_password("s1");
        prompts.answer_host_key("s1", true);
        prompts.answer_password("s1", Some("pw".into()));
        assert_eq!(trust.await, Ok(true));
        assert_eq!(password.await, Ok(Some("pw".into())));
    }

    #[tokio::test]
    async fn settling_refuses_what_is_still_open() {
        let prompts = Prompts::default();
        let trust = prompts.ask_host_key("s1");
        let other = prompts.ask_password("s2");
        prompts.settle("s1");
        assert!(trust.await.is_err());
        prompts.settle_all();
        assert!(other.await.is_err());
    }

    #[test]
    fn answers_for_unknown_sessions_are_ignored() {
        let prompts = Prompts::default();
        prompts.answer_host_key("nobody", true);
        prompts.answer_password("nobody", None);
    }
}
