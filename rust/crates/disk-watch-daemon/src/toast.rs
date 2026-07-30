//! Native WinRT toast under AUMID "ACDF.App" so Action Center shows **ACDF**, not PowerShell.
//! No AppLogo. Actions: 加白 (by name) + 杀进程 (pid + expected name).

#![cfg(windows)]

use std::sync::Once;
use tracing::warn;
use windows::core::HSTRING;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

const AUMID: &str = "ACDF.App";

static INIT: Once = Once::new();

fn ensure_aumid_registered() {
    INIT.call_once(|| {
        let id = HSTRING::from(AUMID);
        unsafe {
            let _ = SetCurrentProcessExplicitAppUserModelID(&id);
        }
        register_display_name_hkcu();
    });
}

fn register_display_name_hkcu() {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("reg")
        .args([
            "add",
            r"HKCU\Software\Classes\AppUserModelId\ACDF.App",
            "/v",
            "DisplayName",
            "/t",
            "REG_SZ",
            "/d",
            "ACDF",
            "/f",
        ])
        .creation_flags(0x08000000)
        .output();
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn sanitize_proc_name(proc: &str) -> String {
    proc.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect()
}

/// Show toast: left-aligned text (no logo).
/// - whitelist: process names → 加白 buttons
/// - kill: (name, pid) → 杀进程 buttons (PID only, never by name)
pub fn show(title: &str, body: &str, whitelist: &[String], kill: &[(String, u32)]) {
    ensure_aumid_registered();

    let title = xml_escape(title);
    let mut lines: Vec<String> = body
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .take(2)
        .map(xml_escape)
        .collect();
    while lines.len() < 2 {
        lines.push(String::new());
    }

    let mut actions = String::new();
    // Toast max ~5 actions; use 1 whitelist + 1 kill for top offender (clear UX)
    if let Some(proc) = whitelist.first() {
        let safe = sanitize_proc_name(proc);
        if !safe.is_empty() {
            let arg = format!("diskwatch://whitelist?proc={safe}");
            actions.push_str(&format!(
                r#"<action content="加白: {safe}" arguments="{arg}" activationType="protocol"/>"#
            ));
        }
    }
    if let Some((name, pid)) = kill.first() {
        if *pid > 0 {
            let safe = sanitize_proc_name(name);
            let label = if safe.is_empty() {
                format!("杀进程: {pid}")
            } else {
                format!("杀进程: {safe}")
            };
            // Include expected process name so handler can re-verify before kill
            let arg = format!(
                "diskwatch://kill?pid={pid}&name={}",
                urlencoding_lite(&safe)
            );
            actions.push_str(&format!(
                r#"<action content="{}" arguments="{arg}" activationType="protocol"/>"#,
                xml_escape(&label)
            ));
        }
    }
    let actions_xml = if actions.is_empty() {
        String::new()
    } else {
        format!("<actions>{actions}</actions>")
    };

    let xml = format!(
        r#"<?xml version="1.0"?>
<toast activationType="protocol">
  <visual>
    <binding template="ToastGeneric">
      <text>{title}</text>
      <text>{line0}</text>
      <text>{line1}</text>
    </binding>
  </visual>
  {actions_xml}
</toast>"#,
        line0 = lines[0],
        line1 = lines[1],
    );

    if let Err(e) = show_xml(&xml) {
        // Elevated session / Focus Assist / quiet hours often surface here
        warn!("native toast failed (AUMID={AUMID}): {e}");
        tracing::error!(
            target: "acdf_toast",
            "toast Show failed: {e} — check Focus Assist, elev. session, AUMID registration"
        );
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let p = std::path::PathBuf::from(local)
                .join("ACDF")
                .join("acdf.log");
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&p)
            {
                use std::io::Write;
                let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
                let _ = writeln!(f, "[{ts}][toast] Show failed: {e}");
            }
        }
    }
}

fn urlencoding_lite(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' => c.to_string(),
            _ => format!("%{:02X}", c as u8),
        })
        .collect()
}

fn show_xml(xml: &str) -> windows::core::Result<()> {
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?;
    notifier.Show(&toast)?;
    Ok(())
}
