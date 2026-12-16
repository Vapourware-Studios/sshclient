//! The connect deadline ("ConnectTimeout"), paused while the user is answering
//! a prompt. A person reading a host-key warning or typing a password should
//! not lose the connection because they took longer than the timeout.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use crate::error::{Result, SshError};

const PAUSED_POLL: Duration = Duration::from_millis(100);

#[derive(Debug)]
struct State {
    deadline: Instant,
    paused_since: Option<Instant>,
}

#[derive(Debug, Clone)]
pub(crate) struct ReadyTimer {
    state: Arc<Mutex<State>>,
}

pub(crate) struct PauseGuard {
    timer: ReadyTimer,
}

impl Drop for PauseGuard {
    fn drop(&mut self) {
        let mut state = self.timer.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(since) = state.paused_since.take() {
            state.deadline += since.elapsed();
        }
    }
}

impl ReadyTimer {
    pub fn new(timeout: Duration) -> Self {
        let state = State {
            deadline: Instant::now() + timeout,
            paused_since: None,
        };
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    /// Stops the clock until the guard is dropped.
    pub fn pause(&self) -> PauseGuard {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.paused_since.get_or_insert_with(Instant::now);
        PauseGuard {
            timer: self.clone(),
        }
    }

    async fn expired(&self) {
        loop {
            let (deadline, paused) = {
                let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                (state.deadline, state.paused_since.is_some())
            };
            if paused {
                tokio::time::sleep(PAUSED_POLL).await;
            } else if Instant::now() >= deadline {
                return;
            } else {
                tokio::time::sleep_until(deadline).await;
            }
        }
    }

    /// Runs `fut`, failing with [`SshError::Timeout`] if the deadline passes.
    pub async fn run<T>(&self, fut: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            out = fut => out,
            () = self.expired() => Err(SshError::Timeout),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn times_out_when_the_work_outlasts_the_deadline() {
        let timer = ReadyTimer::new(Duration::from_secs(5));
        let out = timer.run(async {
            tokio::time::sleep(Duration::from_secs(6)).await;
            Ok(())
        });
        assert!(matches!(out.await, Err(SshError::Timeout)));
    }

    #[tokio::test(start_paused = true)]
    async fn time_spent_on_a_prompt_does_not_count() {
        let timer = ReadyTimer::new(Duration::from_secs(5));
        let t = timer.clone();
        let out = timer.run(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            {
                let _prompt = t.pause();
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            Ok(42)
        });
        assert_eq!(out.await.unwrap(), 42);
    }
}
