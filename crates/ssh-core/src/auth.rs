//! Which authentication to try next. Pure, so the order is testable without a
//! server.
//!
//! The order a person would try: `none` (to learn what the server accepts),
//! then whatever the host was saved with. Only when all of that is turned down,
//! and the server says it takes a password, do we stop and ask for one.

use std::collections::VecDeque;

pub const MAX_PASSWORD_PROMPTS: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    None,
    PublicKey,
    Agent,
    Password,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    Password,
    KeyboardInteractive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStep {
    Try(AuthMethod),
    /// Ask the user. `retry` is true when an earlier prompted password failed.
    Prompt {
        kind: PromptKind,
        retry: bool,
    },
    GiveUp,
}

#[derive(Debug)]
pub struct AuthPlan {
    queue: VecDeque<AuthMethod>,
    prompts: u8,
    can_prompt: bool,
}

impl AuthPlan {
    pub fn new(has_key: bool, has_agent: bool, has_password: bool, can_prompt: bool) -> Self {
        let queue = [
            (true, AuthMethod::None),
            (has_key, AuthMethod::PublicKey),
            (has_agent, AuthMethod::Agent),
            (has_password, AuthMethod::Password),
        ]
        .into_iter()
        .filter_map(|(present, method)| present.then_some(method))
        .collect();
        Self {
            queue,
            prompts: 0,
            can_prompt,
        }
    }

    /// `methods_left` is `None` until the server has said what it accepts.
    pub fn next(&mut self, methods_left: Option<&[&str]>) -> AuthStep {
        let accepts = |name: &str| methods_left.is_none_or(|m| m.contains(&name));
        while let Some(method) = self.queue.pop_front() {
            let wire_name = match method {
                AuthMethod::None => "none",
                AuthMethod::PublicKey | AuthMethod::Agent => "publickey",
                AuthMethod::Password => "password",
            };
            // `none` is how we find out what is accepted, so always send it.
            if method == AuthMethod::None || accepts(wire_name) {
                return AuthStep::Try(method);
            }
        }

        let Some(methods) = methods_left else {
            return AuthStep::GiveUp;
        };
        let kind = if methods.contains(&"password") {
            PromptKind::Password
        } else if methods.contains(&"keyboard-interactive") {
            PromptKind::KeyboardInteractive
        } else {
            return AuthStep::GiveUp;
        };
        if !self.can_prompt || self.prompts >= MAX_PASSWORD_PROMPTS {
            return AuthStep::GiveUp;
        }
        let retry = self.prompts > 0;
        self.prompts += 1;
        AuthStep::Prompt { kind, retry }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AuthMethod::{Agent, Password, PublicKey};

    #[test]
    fn tries_none_then_saved_credentials_in_order() {
        let mut plan = AuthPlan::new(true, true, true, true);
        assert_eq!(plan.next(None), AuthStep::Try(AuthMethod::None));
        let all = ["publickey", "password"];
        assert_eq!(plan.next(Some(&all)), AuthStep::Try(PublicKey));
        assert_eq!(plan.next(Some(&all)), AuthStep::Try(Agent));
        assert_eq!(plan.next(Some(&all)), AuthStep::Try(Password));
    }

    #[test]
    fn skips_methods_the_server_does_not_accept() {
        let mut plan = AuthPlan::new(true, true, true, false);
        plan.next(None);
        assert_eq!(plan.next(Some(&["password"])), AuthStep::Try(Password));
        assert_eq!(plan.next(Some(&["password"])), AuthStep::GiveUp);
    }

    #[test]
    fn prompts_for_a_password_only_after_saved_methods_run_out() {
        let mut plan = AuthPlan::new(true, false, false, true);
        plan.next(None);
        assert_eq!(
            plan.next(Some(&["publickey", "password"])),
            AuthStep::Try(PublicKey)
        );
        assert_eq!(
            plan.next(Some(&["publickey", "password"])),
            AuthStep::Prompt {
                kind: PromptKind::Password,
                retry: false
            }
        );
        assert_eq!(
            plan.next(Some(&["password"])),
            AuthStep::Prompt {
                kind: PromptKind::Password,
                retry: true
            }
        );
    }

    #[test]
    fn falls_back_to_keyboard_interactive_when_password_is_not_offered() {
        let mut plan = AuthPlan::new(false, false, false, true);
        plan.next(None);
        assert_eq!(
            plan.next(Some(&["keyboard-interactive"])),
            AuthStep::Prompt {
                kind: PromptKind::KeyboardInteractive,
                retry: false
            }
        );
    }

    #[test]
    fn stops_asking_after_three_prompts() {
        let mut plan = AuthPlan::new(false, false, false, true);
        plan.next(None);
        for _ in 0..MAX_PASSWORD_PROMPTS {
            assert!(matches!(
                plan.next(Some(&["password"])),
                AuthStep::Prompt { .. }
            ));
        }
        assert_eq!(plan.next(Some(&["password"])), AuthStep::GiveUp);
    }

    #[test]
    fn never_prompts_when_the_server_takes_only_keys() {
        let mut plan = AuthPlan::new(false, false, false, true);
        plan.next(None);
        assert_eq!(plan.next(Some(&["publickey"])), AuthStep::GiveUp);
    }
}
