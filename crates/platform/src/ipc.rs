use crate::error::{PlatformError, Result};
use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{GenericFilePath, GenericNamespaced, ListenerOptions, Name, Stream};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcCommand {
    SampleNow,
    TogglePause,
    PauseMinutes(u64),
    Resume,
    ShowSettings,
    Quit,
}

fn socket_name_string() -> String {
    #[cfg(target_os = "windows")]
    {
        "io.auto-brightness.daemon".to_string()
    }
    #[cfg(not(target_os = "windows"))]
    {
        if GenericNamespaced::is_supported() {
            let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
            format!("io.auto-brightness.daemon.{user}.sock")
        } else {
            let base = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            base.join("auto-brightness-daemon.sock")
                .to_string_lossy()
                .into_owned()
        }
    }
}

fn resolve_socket_name<'a>(raw: &'a str) -> Result<Name<'a>> {
    if GenericNamespaced::is_supported() {
        raw.to_ns_name::<GenericNamespaced>()
            .map_err(|e| PlatformError::Ipc(e.to_string()))
    } else {
        raw.to_fs_name::<GenericFilePath>()
            .map_err(|e| PlatformError::Ipc(e.to_string()))
    }
}

/// Send an IPC command to an already-running daemon instance.
pub fn try_send_command(cmd: &IpcCommand) -> Result<String> {
    let raw = socket_name_string();
    let name = resolve_socket_name(&raw)?;
    let stream = Stream::connect(name).map_err(|e| PlatformError::Ipc(e.to_string()))?;
    let mut reader = BufReader::new(stream);
    let mut line = serde_json::to_string(cmd).map_err(|e| PlatformError::Ipc(e.to_string()))?;
    line.push('\n');
    reader
        .get_mut()
        .write_all(line.as_bytes())
        .map_err(|e| PlatformError::Ipc(e.to_string()))?;
    reader
        .get_mut()
        .flush()
        .map_err(|e| PlatformError::Ipc(e.to_string()))?;

    let mut resp = String::new();
    let _ = reader.read_line(&mut resp);
    Ok(resp.trim().to_string())
}

/// Start single-instance local socket listener forwarding commands to `tx`.
pub fn start_ipc_server(tx: Sender<IpcCommand>) -> Result<()> {
    let raw = socket_name_string();
    let name = resolve_socket_name(&raw)?;
    let listener = ListenerOptions::new()
        .name(name)
        .try_overwrite(true)
        .create_sync()
        .map_err(|e| PlatformError::Ipc(e.to_string()))?;

    thread::Builder::new()
        .name("ab-ipc-listener".to_string())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let mut reader = BufReader::new(conn);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok()
                    && let Ok(cmd) = serde_json::from_str::<IpcCommand>(line.trim())
                {
                    let _ = tx.send(cmd);
                    let _ = reader.get_mut().write_all(b"ok\n");
                } else {
                    let _ = reader.get_mut().write_all(b"err\n");
                }
            }
        })
        .map_err(|e| PlatformError::Ipc(e.to_string()))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_command_json_roundtrip() {
        let cmd = IpcCommand::PauseMinutes(30);
        let json = serde_json::to_string(&cmd).unwrap();
        let parsed: IpcCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, parsed);
    }
}
