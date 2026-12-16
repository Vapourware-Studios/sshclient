//! Installing a public key in the remote `~/.ssh/authorized_keys`. Port of
//! `installPublicKeyAsync`.
//!
//! The key goes in on stdin, never in the command line, so nothing in it is
//! ever interpreted by the remote shell.

use russh::client::Handle;

use crate::client::ClientHandler;
use crate::error::{Result, SshError};
use crate::exec::exec;

pub const INSTALL_KEY_COMMAND: &str = "umask 077; KEY_LINE=$(cat); mkdir -p ~/.ssh && chmod 700 ~/.ssh && \
touch ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys && \
grep -qxF \"$KEY_LINE\" ~/.ssh/authorized_keys || echo \"$KEY_LINE\" >> ~/.ssh/authorized_keys";

/// One line, non-empty: anything else would add more than one key, or none.
pub fn validate_public_key_line(public_key: &str) -> Result<&str> {
    let line = public_key.trim();
    if line.is_empty() || line.contains('\n') || line.contains('\r') {
        return Err(SshError::invalid("Public key has an unexpected format"));
    }
    Ok(line)
}

pub(crate) async fn install_public_key(
    handle: &Handle<ClientHandler>,
    public_key: &str,
) -> Result<()> {
    let line = validate_public_key_line(public_key)?;
    let out = exec(
        handle,
        INSTALL_KEY_COMMAND,
        Some(format!("{line}\n").as_bytes()),
    )
    .await?;
    if out.exit_code == Some(0) {
        return Ok(());
    }
    let stderr = out.stderr.trim();
    Err(SshError::Remote(if stderr.is_empty() {
        let code = out
            .exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".into());
        format!("authorized_keys install exited with code {code}")
    } else {
        stderr.to_string()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_one_key_line_and_trims_it() {
        assert_eq!(
            validate_public_key_line("ssh-ed25519 AAAAtest comment\n").unwrap(),
            "ssh-ed25519 AAAAtest comment"
        );
    }

    #[test]
    fn rejects_empty_and_multi_line_keys() {
        for bad in ["   ", "ssh-ed25519 AAAAtest\nssh-ed25519 AAAAother", "a\rb"] {
            assert!(
                validate_public_key_line(bad)
                    .unwrap_err()
                    .to_string()
                    .contains("unexpected format")
            );
        }
    }

    #[test]
    fn command_reads_the_key_from_stdin() {
        assert!(INSTALL_KEY_COMMAND.contains("KEY_LINE=$(cat)"));
        assert!(INSTALL_KEY_COMMAND.contains("mkdir -p ~/.ssh"));
        assert!(INSTALL_KEY_COMMAND.contains("authorized_keys"));
    }
}
