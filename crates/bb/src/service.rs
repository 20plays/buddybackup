//! `bb service install`: keep `bb run` going in the background and start it at login, so a desktop
//! (KeePassXC, game saves) is protected without anyone remembering to launch anything.

use crate::home::Home;
use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::process::Command;

fn exe() -> Result<PathBuf> {
    let p = std::env::current_exe().context("finding this program")?;
    let s = p.to_string_lossy();
    if s.contains("/target/") || s.starts_with("/tmp") {
        eprintln!("note: this program lives at {s}; if you move it, run `bb service install` again.");
    }
    Ok(p)
}

fn home_dir() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).context("no home folder")?))
}

#[cfg(target_os = "linux")]
fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").map(|m| m.uid() == 0).unwrap_or(false)
}

/// Root (a server or container) gets a system service: it starts at boot and needs no login
/// session or "linger". Anyone else gets a per-user service.
#[cfg(target_os = "linux")]
fn unit_path() -> Result<PathBuf> {
    if is_root() {
        return Ok(PathBuf::from("/etc/systemd/system/buddybackup.service"));
    }
    Ok(home_dir()?.join(".config/systemd/user/buddybackup.service"))
}

#[cfg(target_os = "linux")]
fn systemctl(args: &[&str]) -> bool {
    let mut c = Command::new("systemctl");
    if !is_root() {
        c.arg("--user");
    }
    c.args(args).status().map(|s| s.success()).unwrap_or(false)
}

fn has_systemd() -> bool {
    std::path::Path::new("/run/systemd/system").exists()
}

pub fn install(home: &Home) -> Result<String> {
    if std::env::var_os("BB_NO_SERVICE").is_some() {
        return Ok("(background service skipped: BB_NO_SERVICE is set)".into());
    }
    let exe = exe()?;
    #[cfg(target_os = "linux")]
    {
        let root = is_root();
        if !has_systemd() {
            bail!("this machine doesn't run systemd (some minimal containers don't), so there's nothing to install. Start it yourself with: {} --home {} run   (in Docker, make that the container's command)", exe.display(), home.0.display());
        }
        let path = unit_path()?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let wanted = if root { "multi-user.target" } else { "default.target" };
        let unit = format!(
            "[Unit]\nDescription=buddybackup (encrypted peer backups)\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nExecStart={} --home {} run\nRestart=always\nRestartSec=10\n\n[Install]\nWantedBy={}\n",
            exe.display(),
            home.0.display(),
            wanted
        );
        std::fs::write(&path, unit)?;
        if !systemctl(&["daemon-reload"]) || !systemctl(&["enable", "--now", "buddybackup.service"]) {
            bail!("wrote {} but couldn't start it with systemctl. Try by hand: systemctl{} enable --now buddybackup", path.display(), if root { "" } else { " --user" });
        }
        return Ok(if root {
            format!("buddybackup now runs in the background and starts at boot ({}).", path.display())
        } else {
            format!(
                "buddybackup now runs in the background and starts when you log in ({}).\nTo keep it running while you're logged out (a laptop with the lid closed), also run: loginctl enable-linger $USER",
                path.display()
            )
        });
    }
    #[allow(unreachable_code)]
    {
        let _ = (home, exe);
        bail!("`bb service` supports Linux (systemd); run `bb run` yourself on this system")
    }
}

pub fn uninstall() -> Result<String> {
    #[cfg(target_os = "linux")]
    {
        systemctl(&["disable", "--now", "buddybackup.service"]);
        let _ = std::fs::remove_file(unit_path()?);
        systemctl(&["daemon-reload"]);
        if let Some((e, i)) = desktop_paths() {
            let _ = std::fs::remove_file(e);
            let _ = std::fs::remove_file(i);
        }
        return Ok("buddybackup no longer starts by itself. Your backups and keys are untouched.".into());
    }
    #[cfg(not(target_os = "linux"))]
    bail!("`bb service` supports Linux (systemd); run `bb run` yourself on this system")
}

/// One-step setup of a desktop that does it all: its own backups, a place for friends' copies,
/// the controller page, and starting at login. Safe to run again: it skips what's already done.
pub fn setup(home: &Home, name: Option<String>, invite: Option<String>, store: Option<PathBuf>) -> Result<()> {
    let me = std::env::current_exe()?;
    let run = |args: &[&str]| -> Result<()> {
        let st = Command::new(&me).arg("--home").arg(&home.0).args(args).status()?;
        anyhow::ensure!(st.success(), "`bb {}` failed", args.join(" "));
        Ok(())
    };
    let cfg = home.config()?;
    let ident = home.0.join("identity.txt");
    let name = name.unwrap_or_else(|| std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")).unwrap_or_else(|_| "my-computer".into()));
    if !ident.exists() {
        println!("Step 1 of 4: making your keys. Write the 24 words down; they are the only way back if this computer is lost.\n");
        run(&["keygen", "--phrase", "--out", &ident.to_string_lossy()])?;
    }
    let store = store.unwrap_or_else(|| home.0.join("store"));
    if cfg.node.is_none() {
        println!("Step 2 of 4: setting up storage for your friends' encrypted copies.");
        run(&["node", "init", "--store", &store.to_string_lossy(), "--name", &name, "--identity", &ident.to_string_lossy()])?;
    }
    let cfg = home.config()?;
    if cfg.agent.is_none() {
        run(&["agent", "init", "--store", &home.0.join("local-store").to_string_lossy(), "--identity", &ident.to_string_lossy()])?;
    }
    if home.config()?.agent.and_then(|a| a.node).is_none() {
        run(&["agent", "link-node", "--local"])?;
    }
    if let Some(inv) = invite {
        println!("Step 3 of 4: joining your friend's group.");
        run(&["node", "join", &inv, "--name", &name])?;
    }
    println!("Step 4 of 4: starting in the background.");
    println!("{}", install(home)?);
    let entry = desktop_entry(home);
    println!("\nAll set.{}", if entry { " Find \"Buddybackup\" in your app menu any time to open the control page." } else { " Open the control page with: bb open" });
    println!("There, choose \"Protect something\" and pick KeePassXC, your files, or whatever you want kept safe.");
    if std::env::var_os("BB_NO_OPEN").is_none() && graphical() {
        let _ = open_ui(home);
    }
    Ok(())
}

/// `bb connect`: turn this server or container into a machine your controller manages. It protects
/// whatever you choose on the controller's page, and sends the encrypted copies to your node.
pub fn connect(home: &Home, key: String, node_ticket: Option<String>, addr: Option<String>) -> Result<()> {
    let me = std::env::current_exe()?;
    let run = |args: &[&str]| -> Result<()> {
        let st = Command::new(&me).arg("--home").arg(&home.0).args(args).status()?;
        anyhow::ensure!(st.success(), "`bb {}` failed", args.join(" "));
        Ok(())
    };
    if home.config()?.agent.is_none() {
        println!("Step 1 of 3: getting ready to protect things here.");
        run(&["agent", "init", "--store", &home.0.join("unused").to_string_lossy(), "--recipient", &key])?;
    }
    if home.config()?.agent.and_then(|a| a.node).is_none() {
        let t = node_ticket.context("this machine isn't linked to your storage yet: add --node <code> from the page")?;
        println!("Step 2 of 3: linking to your storage.");
        let mut a = vec!["agent", "link-node", t.as_str()];
        if let Some(x) = addr.as_deref() {
            a.extend(["--addr", x]);
        }
        run(&a)?;
    }
    println!("Step 3 of 3: starting in the background.");
    match install(home) {
        Ok(m) => println!("{m}"),
        Err(e) => println!("Couldn't set up the background service: {e:#}"),
    }
    let ticket = crate::net::make_ticket(home)?;
    println!("\nNow paste this on your controller's page (Computers > Add a computer). It works once and expires in 24 hours:\n\n{ticket}\n");
    Ok(())
}

fn graphical() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"].iter().any(|v| std::env::var_os(v).is_some())
}

/// Is a control page already listening for this URL?
fn page_alive(url: &str) -> bool {
    use std::io::{Read, Write};
    let Some((hostport, token)) = url.strip_prefix("http://").and_then(|r| r.split_once("/#")) else { return false };
    let Ok(addr) = hostport.parse::<std::net::SocketAddr>() else { return false };
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(1)) else { return false };
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    if s.write_all(format!("GET /api/overview HTTP/1.1\r\nHost: {hostport}\r\nx-bb-token: {token}\r\nConnection: close\r\n\r\n").as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 16];
    let n = s.read(&mut buf).unwrap_or(0);
    buf[..n].starts_with(b"HTTP/1.1 200")
}

/// `bb open`: show the control page in the browser, starting it first if it isn't running.
pub fn open_ui(home: &Home) -> Result<()> {
    let file = home.0.join("ui-url");
    let running = || std::fs::read_to_string(&file).ok().map(|u| u.trim().to_string()).filter(|u| page_alive(u));
    let url = match running() {
        Some(u) => u,
        None => {
            let _ = std::fs::remove_file(&file);
            let me = std::env::current_exe()?;
            {
                use std::os::unix::process::CommandExt;
                Command::new(&me)
                    .arg("--home")
                    .arg(&home.0)
                    .args(["ui", "--port", "0"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .process_group(0)
                    .spawn()
                    .context("starting the control page")?;
            }
            let mut found = None;
            for _ in 0..80 {
                if let Some(u) = running() {
                    found = Some(u);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(125));
            }
            found.context("the control page didn't start; try `bb ui` in a terminal to see why")?
        }
    };
    if std::env::var_os("BB_NO_OPEN").is_some() || !graphical() {
        println!("Control page: {url}");
        return Ok(());
    }
    let ok = Command::new("xdg-open").arg(&url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().is_ok();
    if !ok {
        println!("Open this in your browser: {url}");
    }
    Ok(())
}

const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#1f3a34"/><circle cx="23" cy="32" r="9" fill="none" stroke="#f1ede4" stroke-width="5"/><circle cx="41" cy="32" r="9" fill="none" stroke="#e8a33d" stroke-width="5"/></svg>"##;

fn desktop_paths() -> Option<(PathBuf, PathBuf)> {
    let h = home_dir().ok()?;
    Some((h.join(".local/share/applications/buddybackup.desktop"), h.join(".local/share/icons/hicolor/scalable/apps/buddybackup.svg")))
}

/// Put "Buddybackup" in the app menu so the control page opens with a click. Returns whether it did.
pub fn desktop_entry(home: &Home) -> bool {
    #[cfg(target_os = "linux")]
    if is_root() || !(graphical() || std::env::var_os("BB_FORCE_DESKTOP").is_some()) {
        return false;
    }
    let (Some((entry, icon)), Ok(exe)) = (desktop_paths(), std::env::current_exe()) else { return false };
    let q = |p: &std::path::Path| format!("\"{}\"", p.display().to_string().replace('\\', "\\\\").replace('"', "\\\""));
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Buddybackup\nComment=Encrypted backups kept by your friends\nExec={} --home {} open\nIcon=buddybackup\nTerminal=false\nCategories=Utility;\nStartupNotify=false\n",
        q(&exe),
        q(&home.0)
    );
    (|| -> Result<()> {
        std::fs::create_dir_all(entry.parent().unwrap())?;
        std::fs::create_dir_all(icon.parent().unwrap())?;
        std::fs::write(&icon, ICON)?;
        std::fs::write(&entry, text)?;
        Ok(())
    })()
    .is_ok()
}
