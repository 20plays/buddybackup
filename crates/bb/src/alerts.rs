//! Alerts: tell the owner when something goes wrong that nobody would otherwise see until
//! they needed a restore. Sent to the address set on the Settings page (an ntfy topic such as
//! https://ntfy.sh/your-topic, or any URL that takes a POSTed message), and shown as a desktop
//! notification where there is a desktop. Each problem is announced once when it starts and
//! once when it is over, never on every retry.

use crate::home::Home;
use anyhow::{ensure, Context, Result};
use std::io::Write;

/// A header-safe one-line title.
fn header_text(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                ' '
            }
        })
        .take(120)
        .collect::<String>()
        .trim()
        .to_string()
}

/// POST one message to `url`. The body goes through stdin, so it never shows in a process list.
pub fn send(url: &str, title: &str, body: &str, urgent: bool) -> Result<()> {
    ensure!(
        url.starts_with("https://")
            || url.starts_with("http://")
            || (cfg!(debug_assertions) && url.starts_with("file://")),
        "the alert address should start with https://"
    );
    let mut cmd = std::process::Command::new("curl");
    cmd.args(["-fsS", "--max-time", "20", "-X", "POST"])
        .arg("-H")
        .arg(format!("Title: {}", header_text(title)))
        .arg("-H")
        .arg(if urgent {
            "Priority: high"
        } else {
            "Priority: default"
        })
        .arg("-H")
        .arg(if urgent {
            "Tags: warning"
        } else {
            "Tags: white_check_mark"
        })
        .args(["--data-binary", "@-"])
        .arg(url)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().context("running curl (is it installed?)")?;
    child
        .stdin
        .take()
        .context("no stdin")?
        .write_all(body.as_bytes())?;
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        "the alert couldn't be sent: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

/// A desktop notification, when this runs inside a desktop session that can show one.
fn desktop(title: &str, body: &str) {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    let _ = std::process::Command::new("notify-send")
        .args(["--app-name=Buddybackup", title, body])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Tell the owner, in the background (never holds up a backup). Failures are only logged.
pub fn notify(home: &Home, title: &str, body: &str, urgent: bool) {
    let url = home.config().ok().and_then(|c| c.alert_url);
    let (title, body) = (title.to_string(), body.to_string());
    eprintln!("alert: {title}: {body}");
    std::thread::spawn(move || {
        desktop(&title, &body);
        if let Some(u) = url {
            if let Err(e) = send(&u, &title, &body, urgent) {
                eprintln!("{e:#}");
            }
        }
    });
}

/// This machine's name for messages ("Backup of x on <name> ...").
pub fn machine() -> String {
    crate::service::machine_name()
}

#[cfg(test)]
mod tests {
    #[test]
    fn titles_are_safe_headers() {
        assert_eq!(super::header_text("a\r\nInjected: 1"), "a  Injected: 1");
        assert_eq!(super::header_text("ok · fine"), "ok   fine");
    }
}
