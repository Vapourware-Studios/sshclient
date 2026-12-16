//! `serial:*`: serial consoles. The Rust side of src/main/serial.js.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serialport::{DataBits, Parity, SerialPort, SerialPortType, StopBits};
use tauri::{AppHandle, State};

use crate::local_term::Sink;
use crate::ssh_events::{emit, session_payload};
use crate::state::{AppState, error_reply};
use crate::term_buffer::TermBuffer;

const DEFAULT_BAUD: u32 = 9600;
const READ_TIMEOUT: Duration = Duration::from_millis(100);
const READ_CHUNK: usize = 4096;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SerialConfig {
    path: String,
    baud_rate: Option<Value>,
    data_bits: Option<Value>,
    stop_bits: Option<Value>,
    parity: Option<String>,
}

/// Port details in the field names node-serialport used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortInfo {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    manufacturer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    serial_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vendor_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    product_id: Option<String>,
}

fn port_info(port: serialport::SerialPortInfo) -> PortInfo {
    let mut info = PortInfo {
        path: port.port_name,
        manufacturer: None,
        serial_number: None,
        vendor_id: None,
        product_id: None,
    };
    if let SerialPortType::UsbPort(usb) = port.port_type {
        info.manufacturer = usb.manufacturer;
        info.serial_number = usb.serial_number;
        info.vendor_id = Some(format!("{:04x}", usb.vid));
        info.product_id = Some(format!("{:04x}", usb.pid));
    }
    info
}

/// `Number(value) || fallback`.
fn number(value: Option<&Value>, fallback: u32) -> u32 {
    let parsed = match value {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    };
    parsed
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n != 0)
        .unwrap_or(fallback)
}

fn settings(config: &SerialConfig) -> Result<(u32, DataBits, StopBits, Parity), String> {
    let data_bits = match number(config.data_bits.as_ref(), 8) {
        5 => DataBits::Five,
        6 => DataBits::Six,
        7 => DataBits::Seven,
        8 => DataBits::Eight,
        other => return Err(format!("Unsupported data bits: {other}")),
    };
    let stop_bits = match number(config.stop_bits.as_ref(), 1) {
        1 => StopBits::One,
        2 => StopBits::Two,
        other => return Err(format!("Unsupported stop bits: {other}")),
    };
    let parity = match config.parity.as_deref().unwrap_or("none") {
        "" | "none" => Parity::None,
        "odd" => Parity::Odd,
        "even" => Parity::Even,
        other => return Err(format!("Unsupported parity: {other}")),
    };
    Ok((
        number(config.baud_rate.as_ref(), DEFAULT_BAUD),
        data_bits,
        stop_bits,
        parity,
    ))
}

/// On Linux a serial device belongs to a group the user may not be in yet;
/// say which one and how to join it.
fn open_error(err: serialport::Error, device: &str) -> String {
    let denied = matches!(
        err.kind(),
        serialport::ErrorKind::Io(std::io::ErrorKind::PermissionDenied)
    ) || err.to_string().to_lowercase().contains("permission denied");
    if !cfg!(target_os = "linux") || !denied {
        return err.to_string();
    }
    let fix = match device_group(device).as_deref() {
        Some(group @ ("dialout" | "uucp")) => format!(
            "Run sudo usermod -aG {group} \"$(id -un)\", then log out of your desktop and log back in."
        ),
        _ => "Ask your administrator to grant your account access to this serial device.".into(),
    };
    format!("Permission denied opening {device}. {fix}")
}

#[cfg(unix)]
fn device_group(device: &str) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let gid = std::fs::metadata(device).ok()?.gid();
    let out = std::process::Command::new("getent")
        .args(["group", &gid.to_string()])
        .output()
        .ok()?;
    String::from_utf8(out.stdout)
        .ok()?
        .split(':')
        .next()
        .map(str::to_owned)
}

#[cfg(not(unix))]
fn device_group(_device: &str) -> Option<String> {
    None
}

struct SerialSession {
    writer: Mutex<Box<dyn SerialPort>>,
    buffer: Mutex<TermBuffer>,
    intentional: AtomicBool,
}

#[derive(Default, Clone)]
pub struct SerialSessions {
    sessions: Arc<Mutex<HashMap<String, Arc<SerialSession>>>>,
}

impl SerialSessions {
    pub fn connect(&self, sink: Sink, config: SerialConfig) -> Result<String, String> {
        if config.path.trim().is_empty() {
            return Err("A serial port is required".into());
        }
        let (baud, data_bits, stop_bits, parity) = settings(&config)?;
        let port = serialport::new(&config.path, baud)
            .data_bits(data_bits)
            .stop_bits(stop_bits)
            .parity(parity)
            .timeout(READ_TIMEOUT)
            .open()
            .map_err(|err| open_error(err, &config.path))?;
        let reader = port.try_clone().map_err(|e| e.to_string())?;

        let id = uuid::Uuid::new_v4().to_string();
        let session = Arc::new(SerialSession {
            writer: Mutex::new(port),
            buffer: Mutex::new(TermBuffer::default()),
            intentional: AtomicBool::new(false),
        });
        lock(&self.sessions).insert(id.clone(), session.clone());

        let sessions = self.sessions.clone();
        let session_id = id.clone();
        std::thread::spawn(move || {
            let failure = pump(&sink, &session_id, &session, reader);
            lock(&sessions).remove(&session_id);
            let intentional = session.intentional.load(Ordering::Relaxed);
            if let (Some(message), false) = (failure, intentional) {
                sink(
                    "serial:error",
                    session_payload(&session_id, json!({ "message": message })),
                );
            }
            let reason = if intentional { "closed" } else { "lost" };
            sink(
                "serial:closed",
                session_payload(&session_id, json!({ "reason": reason })),
            );
        });
        Ok(id)
    }

    fn get(&self, id: &str) -> Option<Arc<SerialSession>> {
        lock(&self.sessions).get(id).cloned()
    }

    pub fn write(&self, id: &str, data: &str) {
        if let Some(session) = self.get(id)
            && let Err(err) = lock(&session.writer).write_all(data.as_bytes())
        {
            eprintln!("[serial] write failed: {err}");
        }
    }

    pub fn attach(&self, id: &str) -> Value {
        match self.get(id) {
            Some(session) => {
                let (backlog, last_seq) = lock(&session.buffer).attach();
                json!({ "backlog": backlog, "lastSeq": last_seq })
            }
            None => json!({ "backlog": "", "lastSeq": 0 }),
        }
    }

    /// The reader notices within one read timeout and closes the port.
    pub fn disconnect(&self, id: &str) {
        if let Some(session) = lock(&self.sessions).remove(id) {
            session.intentional.store(true, Ordering::Relaxed);
        }
    }
}

/// Reads until the port fails or the session is closed. Returns the
/// failure, if there was one.
fn pump(
    sink: &Sink,
    id: &str,
    session: &SerialSession,
    mut reader: Box<dyn SerialPort>,
) -> Option<String> {
    let mut chunk = vec![0u8; READ_CHUNK];
    while !session.intentional.load(Ordering::Relaxed) {
        match reader.read(&mut chunk) {
            Ok(0) => {}
            Ok(read) => {
                if let Some((text, seq)) = lock(&session.buffer).push(&chunk[..read]) {
                    sink(
                        "serial:data",
                        session_payload(id, json!({ "data": text, "seq": seq })),
                    );
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Some(err.to_string()),
        }
    }
    None
}

fn app_sink(app: AppHandle) -> Sink {
    Arc::new(move |event, payload| emit(&app, event, payload))
}

#[tauri::command]
pub async fn serial_list() -> Result<Value, String> {
    let ports = tauri::async_runtime::spawn_blocking(serialport::available_ports)
        .await
        .map_err(|e| e.to_string())?;
    Ok(match ports {
        Ok(ports) => json!({ "ports": ports.into_iter().map(port_info).collect::<Vec<_>>() }),
        Err(err) => error_reply(err),
    })
}

#[tauri::command]
pub async fn serial_connect(
    app: AppHandle,
    state: State<'_, AppState>,
    config: SerialConfig,
) -> Result<Value, String> {
    let serial = state.serial.clone();
    let opened =
        tauri::async_runtime::spawn_blocking(move || serial.connect(app_sink(app), config))
            .await
            .map_err(|e| e.to_string())?;
    Ok(match opened {
        Ok(session_id) => json!({ "sessionId": session_id }),
        Err(err) => error_reply(err),
    })
}

#[tauri::command]
pub fn serial_write(state: State<'_, AppState>, session_id: String, data: String) {
    state.serial.write(&session_id, &data);
}

#[tauri::command]
pub fn serial_disconnect(state: State<'_, AppState>, session_id: String) {
    state.serial.disconnect(&session_id);
}

#[tauri::command]
pub fn serial_attach(state: State<'_, AppState>, session_id: String) -> Value {
    state.serial.attach(&session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_like_node_serialport() {
        let (baud, data, stop, parity) = settings(&SerialConfig::default()).unwrap();
        assert_eq!(baud, 9600);
        assert_eq!(
            (data, stop, parity),
            (DataBits::Eight, StopBits::One, Parity::None)
        );
    }

    #[test]
    fn settings_accept_strings_and_reject_the_unsupported() {
        let config = SerialConfig {
            baud_rate: Some(json!("115200")),
            data_bits: Some(json!(7)),
            stop_bits: Some(json!("2")),
            parity: Some("even".into()),
            ..SerialConfig::default()
        };
        assert_eq!(
            settings(&config).unwrap(),
            (115_200, DataBits::Seven, StopBits::Two, Parity::Even)
        );
        let bad = SerialConfig {
            parity: Some("mark".into()),
            ..SerialConfig::default()
        };
        assert_eq!(settings(&bad).unwrap_err(), "Unsupported parity: mark");
    }

    #[test]
    fn a_port_path_is_required() {
        let sink: Sink = Arc::new(|_, _| {});
        let err = SerialSessions::default()
            .connect(sink, SerialConfig::default())
            .unwrap_err();
        assert_eq!(err, "A serial port is required");
    }

    #[test]
    fn usb_ids_are_lowercase_hex() {
        let info = port_info(serialport::SerialPortInfo {
            port_name: "/dev/tty.usbmodem1".into(),
            port_type: SerialPortType::UsbPort(serialport::UsbPortInfo {
                vid: 0x2341,
                pid: 0x43,
                serial_number: None,
                manufacturer: Some("Demo".into()),
                product: None,
            }),
        });
        assert_eq!(info.vendor_id.as_deref(), Some("2341"));
        assert_eq!(info.product_id.as_deref(), Some("0043"));
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            json!({ "path": "/dev/tty.usbmodem1", "manufacturer": "Demo", "vendorId": "2341", "productId": "0043" })
        );
    }
}
