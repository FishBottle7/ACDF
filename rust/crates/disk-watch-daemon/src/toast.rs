//! Native WinRT toast under AUMID "ACDF.App" so Action Center shows **ACDF**, not PowerShell.
//! No AppLogo. The only action is 加白 (by process name).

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
    // This process can be elevated for ETW.  Do not let CreateProcess search
    // the current directory/PATH for a user-supplied `reg.exe`.
    let reg = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("reg.exe");
    if !reg.is_file() {
        warn!(path = %reg.display(), "system reg.exe not found; skipping AUMID registration");
        return;
    }
    let _ = std::process::Command::new(reg)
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
fn build_xml(title: &str, body: &str, whitelist: &[String]) -> String {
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
    // Keep one bounded, reversible action in the notification.
    if let Some(proc) = whitelist.first() {
        let safe = sanitize_proc_name(proc);
        if !safe.is_empty() {
            let arg = format!("diskwatch://whitelist?proc={safe}");
            actions.push_str(&format!(
                r#"<action content="加白：{safe}" arguments="{arg}" activationType="protocol"/>"#
            ));
        }
    }
    let actions_xml = if actions.is_empty() {
        String::new()
    } else {
        format!("<actions>{actions}</actions>")
    };

    format!(
        r#"<?xml version="1.0"?>
<toast>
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
    )
}

pub fn show(title: &str, body: &str, whitelist: &[String]) {
    ensure_aumid_registered();
    let xml = build_xml(title, body, whitelist);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_action_produces_valid_toast_xml() {
        let xml = build_xml(
            "单应用扫盘",
            "ETW确认 rustc(43)=42.0MB/s\n持续 3s",
            &["rustc".into()],
        );
        let doc = XmlDocument::new().unwrap();
        doc.LoadXml(&HSTRING::from(xml)).unwrap();
        ToastNotification::CreateToastNotification(&doc).unwrap();
    }
}

fn show_xml(xml: &str) -> windows::core::Result<()> {
    let doc = XmlDocument::new()?;
    doc.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?;
    notifier.Show(&toast)?;
    Ok(())
}
