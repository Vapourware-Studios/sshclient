//! One WebSocket to the share relay: connect with the device token, then
//! pump frames both ways until either side closes.

use std::sync::{Arc, OnceLock};

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

pub type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// What the app wants written to the socket.
#[derive(Debug)]
pub enum Outbound {
    Text(String),
    Binary(Vec<u8>),
    /// Flush everything queued before it, then close with this reason.
    Close(String),
}

/// How a connection ended. `code` is 1006 when no close frame came.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    pub code: u16,
    pub reason: String,
}

const ABNORMAL_CLOSE: u16 = 1006;

#[derive(Debug)]
pub enum ConnectError {
    /// The relay answered the upgrade with an HTTP status instead.
    Refused(u16),
    Other(String),
}

fn tls_connector() -> Result<Connector, String> {
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    let config = CONFIG.get_or_init(|| {
        use rustls_platform_verifier::BuilderVerifierExt;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_platform_verifier()
            .map_err(|e| e.to_string())
            .map(|builder| Arc::new(builder.with_no_client_auth()))
    });
    config.clone().map(Connector::Rustls)
}

pub async fn connect(url: &str, token: &str) -> Result<Socket, ConnectError> {
    let mut request = url
        .into_client_request()
        .map_err(|e| ConnectError::Other(e.to_string()))?;
    let auth = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|e| ConnectError::Other(e.to_string()))?;
    request.headers_mut().insert("Authorization", auth);
    let connector = tls_connector().map_err(ConnectError::Other)?;
    match tokio_tungstenite::connect_async_tls_with_config(request, None, false, Some(connector))
        .await
    {
        Ok((socket, _)) => Ok(socket),
        Err(WsError::Http(response)) => Err(ConnectError::Refused(response.status().as_u16())),
        Err(err) => Err(ConnectError::Other(err.to_string())),
    }
}

/// Pumps the socket until it closes. Incoming text and binary messages go
/// to `on_message(is_binary, bytes)`.
pub async fn pump(
    mut socket: Socket,
    mut outbound: UnboundedReceiver<Outbound>,
    mut on_message: impl FnMut(bool, Vec<u8>),
) -> Closed {
    loop {
        tokio::select! {
            incoming = socket.next() => match incoming {
                Some(Ok(Message::Text(text))) => on_message(false, text.as_bytes().to_vec()),
                Some(Ok(Message::Binary(bytes))) => on_message(true, bytes.to_vec()),
                Some(Ok(Message::Close(frame))) => {
                    return frame.map_or(
                        Closed { code: ABNORMAL_CLOSE, reason: String::new() },
                        |f| Closed { code: f.code.into(), reason: f.reason.to_string() },
                    );
                }
                Some(Ok(_)) => {
                    // Ping: tungstenite queues the pong; push it out.
                    let _ = socket.flush().await;
                }
                Some(Err(_)) | None => {
                    return Closed { code: ABNORMAL_CLOSE, reason: String::new() };
                }
            },
            queued = outbound.recv() => match queued {
                Some(Outbound::Text(text)) => {
                    let _ = socket.send(Message::text(text)).await;
                }
                Some(Outbound::Binary(bytes)) => {
                    let _ = socket.send(Message::binary(bytes)).await;
                }
                Some(Outbound::Close(reason)) => {
                    let frame = CloseFrame { code: CloseCode::Normal, reason: reason.clone().into() };
                    let _ = socket.close(Some(frame)).await;
                    return Closed { code: 1000, reason };
                }
                None => {
                    let _ = socket.close(None).await;
                    return Closed { code: 1000, reason: String::new() };
                }
            },
        }
    }
}
