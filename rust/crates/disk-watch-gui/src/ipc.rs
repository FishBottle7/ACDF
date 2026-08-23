//! Line-delimited JSON RPC against the daemon on `127.0.0.1:17865`.

use disk_watch_core::{read_ipc_line, tr, Config, Request, Response, IPC_ADDR};
use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

pub fn rpc(req: Request) -> Result<Response, String> {
    rpc_timeout(req, Duration::from_secs(2), Duration::from_secs(3))
}

/// Long ops (deploy winget / RAM disk) need a multi-minute read timeout.
pub fn rpc_timeout(req: Request, connect: Duration, read: Duration) -> Result<Response, String> {
    let mut s = TcpStream::connect_timeout(
        &IPC_ADDR
            .parse::<std::net::SocketAddr>()
            .map_err(|e| e.to_string())?,
        connect,
    )
    .map_err(|e| format!("offline: {e}"))?;
    let _ = s.set_read_timeout(Some(read));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    writeln!(
        s,
        "{}",
        serde_json::to_string(&req).map_err(|e| e.to_string())?
    )
    .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(s);
    let line = read_ipc_line(&mut reader)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "daemon closed IPC connection".to_string())?;
    serde_json::from_str(line.trim()).map_err(|e| e.to_string())
}

/// Flip silent mode through the daemon, falling back to a direct config write
/// so the tray toggle still works while the daemon is down.
pub fn persist_silent_mode(enabled: bool) -> Result<Config, String> {
    let mut cfg = match rpc(Request::GetConfig) {
        Ok(response) if response.ok => response
            .config
            .unwrap_or_else(|| Config::load().unwrap_or_default()),
        _ => Config::load().unwrap_or_default(),
    };
    cfg.silent_mode = enabled;
    match rpc(Request::SaveConfigV2 {
        config: cfg.clone(),
    }) {
        Ok(response) if response.ok => Ok(cfg),
        Ok(response) => Err(response
            .error
            .unwrap_or_else(|| tr!("保存静默模式失败", "Could not save silent mode").into())),
        Err(_) => cfg.save().map(|_| cfg).map_err(|e| {
            tr!(
                format!("保存静默模式失败: {e}"),
                format!("Could not save silent mode: {e}")
            )
        }),
    }
}
