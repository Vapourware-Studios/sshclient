//! Running one remote command and collecting what it printed.

use russh::ChannelMsg;
use russh::client::Handle;

use crate::client::ClientHandler;
use crate::error::Result;

#[derive(Debug, Default)]
pub(crate) struct ExecOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<u32>,
}

const STDERR: u32 = 1;

pub(crate) async fn exec(
    handle: &Handle<ClientHandler>,
    command: &str,
    stdin: Option<&[u8]>,
) -> Result<ExecOutput> {
    let mut channel = handle.channel_open_session().await?;
    channel.exec(true, command).await?;
    if let Some(input) = stdin {
        channel.data(input).await?;
    }
    channel.eof().await?;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_code = None;
    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, ext: STDERR } => stderr.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => exit_code = Some(exit_status),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    Ok(ExecOutput {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        exit_code,
    })
}
