//! ACDF CLI — talks to daemon over loopback IPC when possible.

use anyhow::{Context, Result};
use disk_watch_core::{read_ipc_line, Config, Request, Response, Whitelist, IPC_ADDR};
use std::env;
use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::process::ExitCode;
use std::time::Duration;

fn rpc(req: Request) -> Result<Response> {
    let mut stream = TcpStream::connect_timeout(&IPC_ADDR.parse()?, Duration::from_secs(2))
        .with_context(|| format!("connect {IPC_ADDR} (is disk-watch-daemon running?)"))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let line = serde_json::to_string(&req)?;
    writeln!(stream, "{line}")?;
    let mut reader = BufReader::new(stream);
    let resp_line = read_ipc_line(&mut reader)?
        .ok_or_else(|| anyhow::anyhow!("daemon closed IPC connection"))?;
    let resp: Response = serde_json::from_str(resp_line.trim())?;
    Ok(resp)
}

fn print_resp(r: &Response) -> Result<()> {
    if !r.ok {
        anyhow::bail!(
            "{}",
            r.error.as_deref().unwrap_or("daemon rejected request")
        );
    }
    if let Some(v) = &r.pong {
        println!("pong {v}");
    }
    if let Some(m) = &r.message {
        println!("{m}");
    }
    if let Some(names) = &r.whitelist {
        for n in names {
            println!("{n}");
        }
    }
    if let Some(s) = &r.status {
        println!("running: {}", s.running);
        println!("uptime_sec: {}", s.uptime_sec);
        println!(
            "write: {:.2} MB/s  read: {:.2} MB/s  iops: {:.0}",
            s.write_bps / (1024.0 * 1024.0),
            s.read_bps / (1024.0 * 1024.0),
            s.write_iops
        );
        println!(
            "alerts today: write={} read={}",
            s.alert_write_today, s.alert_read_today
        );
        println!(
            "persist_stats: {}  codex_notify: {}  silent_mode: {}",
            s.persist_stats, s.codex_notify, s.silent_mode
        );
        println!(
            "etw: configured={} active={} events={}",
            s.etw_disk, s.etw_active, s.etw_events
        );
        if let Some(error) = &s.etw_error {
            println!("etw_error: {error}");
        }
        println!(
            "guardian: enabled={} running={} trigger={} observer={} covered={}/{} pid={}",
            s.guardian.enabled,
            s.guardian.running,
            s.guardian.trigger_active,
            s.guardian.observer_ready,
            s.guardian.attached_pids.len(),
            s.guardian.codex_pids.len(),
            s.guardian.worker_pid,
        );
        println!(
            "guardian_stats: observed_entries={} logical_mib={:.2} trigger_installs={} checkpoints={}",
            s.guardian.observed_log_entries,
            s.guardian.observed_log_bytes as f64 / (1024.0 * 1024.0),
            s.guardian.trigger_installs,
            s.guardian.checkpoint_writes,
        );
        println!(
            "guardian_log_io: tracked_handles={} discoveries={} nt_write_calls={} submitted_mib={:.3} flush_calls={} mapped_views={}",
            s.guardian.tracked_log_handles,
            s.guardian.observed_log_handle_discoveries,
            s.guardian.observed_log_write_calls,
            s.guardian.observed_log_write_bytes as f64 / (1024.0 * 1024.0),
            s.guardian.observed_log_flush_calls,
            s.guardian.observed_log_mapped_views,
        );
        if let Some(path) = &s.guardian.protected_database {
            println!("guardian_database: {path}");
        }
        if s.guardian.dropped_write_calls > 0 {
            println!(
                "guardian_legacy_unsafe: calls={} mib={:.2}",
                s.guardian.dropped_write_calls,
                s.guardian.dropped_bytes as f64 / (1024.0 * 1024.0),
            );
        }
        if let Some(error) = &s.guardian.last_error {
            println!("guardian_error: {error}");
        }
        if let Some(a) = &s.last_alert {
            println!("last_alert: {a}");
        }
        println!("whitelist: {:?}", s.whitelist);
        if !s.top_writers.is_empty() {
            println!("top_writers:");
            for t in &s.top_writers {
                println!("  {} pid={}  {:.2} MB/s w", t.name, t.pid, t.write_mb_s);
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let cmd = args.next().unwrap_or_else(|| "help".into());
    match cmd.as_str() {
        "ping" => {
            print_resp(&rpc(Request::Ping)?)?;
        }
        "status" => {
            match rpc(Request::Status) {
                Ok(r) => print_resp(&r)?,
                Err(e) => {
                    // offline fallback: local config only
                    eprintln!("daemon offline; local config:");
                    let cfg = Config::load().unwrap_or_default();
                    println!("data_dir: {}", cfg.data_dir.display());
                    println!("persist_stats: {}", cfg.persist_stats);
                    println!("codex_notify: {}", cfg.codex_notify);
                    println!("silent_mode: {}", cfg.silent_mode);
                    let wl = Whitelist::load(&cfg.whitelist_path());
                    println!("whitelist: {:?}", wl.list());
                    return Err(e.context("daemon offline"));
                }
            }
        }
        "whitelist" => {
            let sub = args.next().unwrap_or_else(|| "list".into());
            match sub.as_str() {
                "list" => {
                    if let Ok(r) = rpc(Request::WhitelistList) {
                        print_resp(&r)?;
                    } else {
                        let cfg = Config::load().unwrap_or_default();
                        for n in Whitelist::load(&cfg.whitelist_path()).list() {
                            println!("{n}");
                        }
                    }
                }
                "add" => {
                    let name = args
                        .next()
                        .ok_or_else(|| anyhow::anyhow!("usage: disk-watch whitelist add NAME"))?;
                    match rpc(Request::WhitelistAdd { name: name.clone() }) {
                        Ok(r) => print_resp(&r)?,
                        Err(_) => {
                            let cfg = Config::load().unwrap_or_default();
                            cfg.ensure_dirs()?;
                            let mut wl = Whitelist::load(&cfg.whitelist_path());
                            wl.add(&name, &cfg.whitelist_path())?;
                            println!("added {name} (local file; start daemon to live-apply)");
                        }
                    }
                }
                "remove" => {
                    let name = args.next().ok_or_else(|| {
                        anyhow::anyhow!("usage: disk-watch whitelist remove NAME")
                    })?;
                    match rpc(Request::WhitelistRemove { name: name.clone() }) {
                        Ok(r) => print_resp(&r)?,
                        Err(_) => {
                            let cfg = Config::load().unwrap_or_default();
                            let mut wl = Whitelist::load(&cfg.whitelist_path());
                            wl.remove(&name, &cfg.whitelist_path())?;
                            println!("removed {name} (local)");
                        }
                    }
                }
                "reload" => print_resp(&rpc(Request::ReloadWhitelist)?)?,
                _ => anyhow::bail!("whitelist list|add|remove|reload"),
            }
        }
        "reload-config" => print_resp(&rpc(Request::ReloadConfig)?)?,
        "guardian" => {
            let sub = args.next().unwrap_or_else(|| "status".into());
            match sub.as_str() {
                "on" => {
                    let response = rpc(Request::SetGuardian { enabled: true })?;
                    if !response.ok {
                        anyhow::bail!(
                            "{}",
                            response
                                .error
                                .as_deref()
                                .unwrap_or("guardian enable rejected")
                        );
                    }
                    print_resp(&response)?;
                }
                "off" => print_resp(&rpc(Request::SetGuardian { enabled: false })?)?,
                "status" => print_resp(&rpc(Request::Status)?)?,
                _ => anyhow::bail!("guardian on|off|status"),
            }
        }
        "help" | "-h" | "--help" => {
            println!(
                "ACDF (Anti Codex Disk Fxxk) CLI\n\n\
                 ping | status | reload-config\n\
                 guardian on|off|status\n\
                 whitelist list|add NAME|remove NAME|reload\n\n\
                 Daemon: disk-watch-daemon (IPC {IPC_ADDR})\n\
                  No process kill. No codex hard shield."
            );
        }
        other => anyhow::bail!("unknown: {other}"),
    }
    Ok(())
}
