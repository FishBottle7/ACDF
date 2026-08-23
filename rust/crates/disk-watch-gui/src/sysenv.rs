//! Host integration: locating sibling binaries, launching the daemon, and
//! reconciling the two logon scheduled tasks. Behaviour is unchanged from the
//! single-file version; only the location moved.

use disk_watch_core::tr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

pub const MONITOR_TASK_NAME: &str = "ACDF-Monitor";
pub const TRAY_TASK_NAME: &str = "ACDF-Tray";

fn decode_command_text(bytes: &[u8]) -> String {
    let (utf16, little_endian) = if bytes.starts_with(&[0xff, 0xfe]) {
        (&bytes[2..], true)
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        (&bytes[2..], false)
    } else if bytes.len() >= 2 && bytes[1] == 0 {
        (bytes, true)
    } else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    let units = utf16.chunks_exact(2).map(|pair| {
        if little_endian {
            u16::from_le_bytes([pair[0], pair[1]])
        } else {
            u16::from_be_bytes([pair[0], pair[1]])
        }
    });
    String::from_utf16_lossy(&units.collect::<Vec<_>>())
}

fn normalize_task_xml(xml: &str) -> String {
    xml.replace("&amp;", "&").to_ascii_lowercase()
}

fn task_xml(task_name: &str) -> Option<String> {
    let output = Command::new("schtasks.exe")
        .args(["/Query", "/TN", task_name, "/XML"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| normalize_task_xml(&decode_command_text(&output.stdout)))
}

fn task_definitions_need_reconcile(
    daemon: &Path,
    gui: &Path,
    etw: bool,
    tray: bool,
    monitor: Option<&str>,
    tray_task: Option<&str>,
) -> bool {
    let daemon_s = daemon.display().to_string().to_ascii_lowercase();
    let gui_s = gui.display().to_string().to_ascii_lowercase();
    let monitor_xml = monitor.unwrap_or_default();
    let task_is_highest = [
        "<runlevel>highest</runlevel>",
        "<runlevel>highestavailable</runlevel>",
    ]
    .iter()
    .any(|level| monitor_xml.contains(level));
    if monitor.is_none()
        || !monitor_xml.contains(&daemon_s)
        || !monitor_xml.contains("<logontrigger")
        || task_is_highest != etw
    {
        return true;
    }
    match (tray, tray_task) {
        (true, Some(xml)) => {
            !xml.contains(&gui_s) || !xml.contains("--tray") || !xml.contains("<logontrigger")
        }
        (true, None) => true,
        (false, Some(_)) => true,
        (false, None) => false,
    }
}

/// True when the saved startup intent is not represented by the current tasks.
/// This is read-only; the caller decides whether reconciliation is needed.
pub fn startup_tasks_need_reconcile(daemon: &Path, gui: &Path, etw: bool, tray: bool) -> bool {
    let monitor = task_xml(MONITOR_TASK_NAME);
    let tray_task = task_xml(TRAY_TASK_NAME);
    task_definitions_need_reconcile(
        daemon,
        gui,
        etw,
        tray,
        monitor.as_deref(),
        tray_task.as_deref(),
    )
}

/// Probe for a RAM-disk tool the same way the daemon does, so the Codex page
/// still shows the truth while the daemon is offline.
pub fn detect_ram_tool_local() -> (String, bool) {
    let osf = [
        r"C:\Program Files\OSFMount\OSFMount.com",
        r"C:\Program Files (x86)\OSFMount\OSFMount.com",
    ]
    .iter()
    .any(|p| PathBuf::from(p).is_file());
    let imdisk = std::env::var("PATH")
        .unwrap_or_default()
        .split(';')
        .any(|d| {
            !d.is_empty()
                && (PathBuf::from(d).join("imdisk.exe").is_file()
                    || PathBuf::from(d).join("imdisk").is_file())
        });
    let tool = if osf {
        "OSFMount".into()
    } else if imdisk {
        "ImDisk".into()
    } else {
        String::new()
    };
    (tool, PathBuf::from(r"R:\").exists())
}

pub fn find_daemon() -> Option<PathBuf> {
    let mut v = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            v.push(d.join("acdf-daemon.exe"));
            v.push(d.join("disk-watch-daemon.exe")); // legacy build name
        }
    }
    let m = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for name in ["acdf-daemon.exe", "disk-watch-daemon.exe"] {
        v.push(m.join("../../target/release").join(name));
        v.push(m.join("../../target/debug").join(name));
    }
    v.into_iter().find(|p| p.is_file())
}

/// `tools/exp-write-hook` scripts (repo tree or next to the release binary).
pub fn find_exp_hook_dir() -> Option<PathBuf> {
    let mut cands = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("tools").join("exp-write-hook"));
            cands.push(d.join("exp-write-hook"));
            cands.push(
                d.join("..")
                    .join("..")
                    .join("..")
                    .join("tools")
                    .join("exp-write-hook"),
            );
        }
    }
    let m = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    cands.push(
        m.join("..")
            .join("..")
            .join("..")
            .join("tools")
            .join("exp-write-hook"),
    );
    cands.push(m.join("..").join("..").join("tools").join("exp-write-hook"));
    cands
        .into_iter()
        .find(|p| p.join("observe_log_inserts.js").is_file())
}

pub fn which_pwsh() -> String {
    for c in [
        r"C:\Program Files\PowerShell\7\pwsh.exe",
        r"C:\Program Files\PowerShell\7-preview\pwsh.exe",
    ] {
        if Path::new(c).is_file() {
            return c.to_string();
        }
    }
    "pwsh.exe".into()
}

pub fn spawn_daemon_process() -> Result<Child, String> {
    let exe = find_daemon()
        .ok_or_else(|| tr!("未找到 acdf-daemon.exe", "acdf-daemon.exe not found").to_string())?;
    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map_err(|e| tr!(format!("启动失败: {e}"), format!("start failed: {e}")))
}

/// With ETW on we must go through the elevated task; spawning a normal-user
/// daemon would win the global mutex and permanently break the ETW session.
pub fn start_daemon_for_mode(etw_enabled: bool) -> Result<Option<Child>, String> {
    if etw_enabled {
        start_scheduled_daemon_task()?;
        Ok(None)
    } else {
        spawn_daemon_process().map(Some)
    }
}

pub fn start_scheduled_daemon_task() -> Result<(), String> {
    let mut command = Command::new("schtasks.exe");
    command.args(["/Run", "/TN", MONITOR_TASK_NAME]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command.output().map_err(|error| {
        tr!(
            format!("无法调用任务计划程序: {error}"),
            format!("cannot invoke the task scheduler: {error}")
        )
    })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = if stderr.is_empty() { stdout } else { stderr };
    Err(if detail.is_empty() {
        tr!(
            format!("启动计划任务 {MONITOR_TASK_NAME} 失败"),
            format!("could not start the {MONITOR_TASK_NAME} scheduled task")
        )
    } else {
        detail
    })
}

/// Start an elevated process without a console and retain its process handle.
#[cfg(windows)]
fn shell_execute_runas_wait(file: &Path, args: &str, work_dir: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let file_w: Vec<u16> = file
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dir_w: Vec<u16> = work_dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let args_w: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();
    let op: Vec<u16> = "runas\0".encode_utf16().collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: PCWSTR(op.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(args_w.as_ptr()),
        lpDirectory: PCWSTR(dir_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|error| {
        tr!(
            format!("UAC 启动失败或已取消: {error}"),
            format!("the UAC prompt failed or was cancelled: {error}")
        )
    })?;
    if info.hProcess.is_invalid() {
        return Err(tr!(
            "提升进程未返回有效句柄",
            "the elevated process returned no valid handle"
        )
        .into());
    }

    let result = match unsafe { WaitForSingleObject(info.hProcess, 45_000) } {
        WAIT_OBJECT_0 => {
            let mut exit_code = 0;
            match unsafe { GetExitCodeProcess(info.hProcess, &mut exit_code) } {
                Ok(()) if exit_code == 0 => Ok(()),
                Ok(()) => Err(tr!(
                    format!("配置脚本执行失败（退出码 {exit_code}）"),
                    format!("the setup script failed (exit code {exit_code})")
                )),
                Err(error) => Err(tr!(
                    format!("读取配置进程退出码失败: {error}"),
                    format!("cannot read the setup process exit code: {error}")
                )),
            }
        }
        WAIT_TIMEOUT => Err(tr!("配置脚本执行超时", "the setup script timed out").into()),
        other => Err(tr!(
            format!("等待配置进程失败: {}", other.0),
            format!("waiting for the setup process failed: {}", other.0)
        )),
    };
    let _ = unsafe { CloseHandle(info.hProcess) };
    result
}

fn find_powershell_host() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files\PowerShell\7\pwsh.exe",
        r"C:\Program Files\PowerShell\7-preview\pwsh.exe",
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for d in path.split(';') {
            if d.is_empty() {
                continue;
            }
            for name in ["pwsh.exe", "powershell.exe"] {
                let p = PathBuf::from(d).join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

pub fn startup_setup_script(
    etw_enabled: bool,
    tray_enabled: bool,
    require_elevation: bool,
    daemon: &Path,
    gui: &Path,
) -> String {
    let daemon_s = daemon.display().to_string().replace('\'', "''");
    let gui_s = gui.display().to_string().replace('\'', "''");
    let wd = daemon
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".".into())
        .replace('\'', "''");
    let tray = if tray_enabled { "$true" } else { "$false" };
    let need_admin = if require_elevation { "$true" } else { "$false" };
    let run_level = if etw_enabled { "Highest" } else { "Limited" };
    format!(
        r#"$ErrorActionPreference = 'Stop'
try {{
  $id = [Security.Principal.WindowsIdentity]::GetCurrent()
  $p = [Security.Principal.WindowsPrincipal]::new($id)
  if ({need_admin} -and -not $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {{
    throw 'not elevated'
  }}
  $daemon = '{daemon_s}'
  $gui = '{gui_s}'
  $wd = '{wd}'
  $taskName = 'ACDF-Monitor'
  $trayTaskName = 'ACDF-Tray'
  $account = $id.Name
  $action = New-ScheduledTaskAction -Execute $daemon -WorkingDirectory $wd
  $trigger = New-ScheduledTaskTrigger -AtLogOn -User $account
  $trigger.Delay = 'PT5S'
  $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
  $principal = New-ScheduledTaskPrincipal -UserId $account -LogonType Interactive -RunLevel {run_level}
  Register-ScheduledTask -TaskName $taskName -Description 'ACDF monitoring daemon' -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force | Out-Null

  if ({tray}) {{
    $trayAction = New-ScheduledTaskAction -Execute $gui -Argument '--tray' -WorkingDirectory (Split-Path $gui -Parent)
    $trayTrigger = New-ScheduledTaskTrigger -AtLogOn -User $account
    $trayTrigger.Delay = 'PT8S'
    $traySettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
    $trayPrincipal = New-ScheduledTaskPrincipal -UserId $account -LogonType Interactive -RunLevel Limited
    Register-ScheduledTask -TaskName $trayTaskName -Description 'ACDF notification area GUI' -Action $trayAction -Trigger $trayTrigger -Settings $traySettings -Principal $trayPrincipal -Force | Out-Null
  }} elseif (Get-ScheduledTask -TaskName $trayTaskName -EA SilentlyContinue) {{
    Unregister-ScheduledTask -TaskName $trayTaskName -Confirm:$false
  }}

  $daemonFull = [IO.Path]::GetFullPath($daemon)
  foreach ($candidate in @(Get-Process -Name 'acdf-daemon' -EA SilentlyContinue)) {{
    try {{
      if ([IO.Path]::GetFullPath($candidate.Path) -eq $daemonFull) {{
        Stop-Process -Id $candidate.Id -Force -EA SilentlyContinue
      }}
    }} catch {{}}
  }}
  Start-Sleep -Milliseconds 700
  Start-ScheduledTask -TaskName $taskName -EA SilentlyContinue
  Start-Sleep -Milliseconds 1000
  $t = Get-ScheduledTask -TaskName $taskName -EA SilentlyContinue
  if (-not $t) {{ throw 'task missing' }}
  exit 0
}} catch {{
  exit 1
}}
"#
    )
}

pub fn powershell_encoded_command(script: &str) -> String {
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    base64_encode(&bytes)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        encoded.push(TABLE[(first >> 2) as usize] as char);
        encoded.push(TABLE[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        encoded.push(if chunk.len() > 1 {
            TABLE[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            TABLE[(third & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    encoded
}

#[cfg(windows)]
pub fn run_powershell_encoded_elevated(
    encoded_command: &str,
    work_dir: &Path,
) -> Result<(), String> {
    // Prefer WindowsPowerShell for runas: -WindowStyle Hidden is reliable.
    // pwsh sometimes still flashes a console under UAC elevation.
    let host = PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
    let host = if host.is_file() {
        host
    } else if let Some(h) = find_powershell_host() {
        h
    } else {
        return Err(tr!("未找到 PowerShell", "PowerShell not found").into());
    };
    let args = format!(
        "-WindowStyle Hidden -NoProfile -ExecutionPolicy Bypass -EncodedCommand {encoded_command}"
    );
    shell_execute_runas_wait(&host, &args, work_dir)
}

#[cfg(windows)]
pub fn run_powershell_encoded_hidden(encoded_command: &str, work_dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    let Some(host) = find_powershell_host() else {
        return Err(tr!("未找到 PowerShell", "PowerShell not found").into());
    };
    let mut child = Command::new(host)
        .current_dir(work_dir)
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
        ])
        .arg(encoded_command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|error| {
            tr!(
                format!("无法启动配置脚本: {error}"),
                format!("cannot start the setup script: {error}")
            )
        })?;
    for _ in 0..450 {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(-1);
                return Err(tr!(
                    format!("配置脚本执行失败（退出码 {code}）"),
                    format!("the setup script failed (exit code {code})")
                ));
            }
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(error) => {
                return Err(tr!(
                    format!("等待配置脚本失败: {error}"),
                    format!("waiting for the setup script failed: {error}")
                ))
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(tr!("配置脚本执行超时", "the setup script timed out").into())
}

#[cfg(not(windows))]
pub fn run_powershell_encoded_elevated(
    _encoded_command: &str,
    _work_dir: &Path,
) -> Result<(), String> {
    Err(tr!(
        "当前平台不支持 PowerShell 提权",
        "PowerShell elevation is not supported on this platform"
    )
    .into())
}

#[cfg(not(windows))]
pub fn run_powershell_encoded_hidden(
    _encoded_command: &str,
    _work_dir: &Path,
) -> Result<(), String> {
    Err(tr!(
        "当前平台不支持 PowerShell 启动项配置",
        "PowerShell autostart configuration is not supported on this platform"
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::{
        decode_command_text, normalize_task_xml, powershell_encoded_command, startup_setup_script,
        task_definitions_need_reconcile,
    };
    use std::path::Path;

    #[test]
    fn generated_script_registers_daemon_and_hidden_tray_tasks() {
        let raw = startup_setup_script(
            true,
            true,
            true,
            Path::new(r"C:\ACDF\acdf-daemon.exe"),
            Path::new(r"C:\ACDF\acdf-gui.exe"),
        );

        assert!(raw.contains("$taskName = 'ACDF-Monitor'"));
        assert!(raw.contains("$trayTaskName = 'ACDF-Tray'"));
        assert!(raw.contains("-Argument '--tray'"));
        assert!(raw.contains("-RunLevel Highest"));
        assert!(raw.contains("-ExecutionTimeLimit ([TimeSpan]::Zero)"));
        assert!(raw.contains("$trigger.Delay = 'PT5S'"));
        assert!(raw.contains("$trayTrigger.Delay = 'PT8S'"));
        assert!(!raw.contains("Set-Content"));

        let encoded = powershell_encoded_command(&raw);
        assert!(!encoded.is_empty());
        assert!(encoded
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')));

        #[cfg(windows)]
        {
            let parsed = std::process::Command::new("powershell.exe")
                .env("ACDF_STARTUP_SCRIPT_UNDER_TEST", &encoded)
                .args([
                    "-NoProfile",
                    "-Command",
                    "$raw = [Text.Encoding]::Unicode.GetString([Convert]::FromBase64String($env:ACDF_STARTUP_SCRIPT_UNDER_TEST)); $null = [scriptblock]::Create($raw)",
                ])
                .output()
                .unwrap();
            assert!(
                parsed.status.success(),
                "generated startup script is invalid: {}",
                String::from_utf8_lossy(&parsed.stderr)
            );
        }
    }

    #[test]
    fn encoded_command_uses_utf16le() {
        assert_eq!(powershell_encoded_command("A"), "QQA=");
    }

    #[test]
    fn task_xml_decodes_utf16_and_matches_saved_intent() {
        let source = r#"<Task><Triggers><LogonTrigger /></Triggers><Principals><RunLevel>HighestAvailable</RunLevel></Principals><Actions><Exec><Command>C:\ACDF\acdf-daemon.exe</Command></Exec></Actions></Task>"#;
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend(source.encode_utf16().flat_map(u16::to_le_bytes));
        let monitor = normalize_task_xml(&decode_command_text(&utf16));
        let tray = normalize_task_xml(
            r#"<Task><Triggers><LogonTrigger /></Triggers><Actions><Exec><Command>C:\ACDF\acdf-gui.exe</Command><Arguments>--tray</Arguments></Exec></Actions></Task>"#,
        );

        assert!(!task_definitions_need_reconcile(
            Path::new(r"C:\ACDF\acdf-daemon.exe"),
            Path::new(r"C:\ACDF\acdf-gui.exe"),
            true,
            true,
            Some(&monitor),
            Some(&tray),
        ));
    }

    #[test]
    fn task_drift_is_not_mistaken_for_saved_settings() {
        let monitor = normalize_task_xml(
            r#"<Task><Triggers><LogonTrigger /></Triggers><Principals><RunLevel>HighestAvailable</RunLevel></Principals><Actions><Exec><Command>C:\ACDF\old-daemon.exe</Command></Exec></Actions></Task>"#,
        );

        assert!(task_definitions_need_reconcile(
            Path::new(r"C:\ACDF\acdf-daemon.exe"),
            Path::new(r"C:\ACDF\acdf-gui.exe"),
            true,
            true,
            Some(&monitor),
            None,
        ));
        assert!(task_definitions_need_reconcile(
            Path::new(r"C:\ACDF\old-daemon.exe"),
            Path::new(r"C:\ACDF\acdf-gui.exe"),
            false,
            false,
            Some(&monitor),
            None,
        ));
    }
}
