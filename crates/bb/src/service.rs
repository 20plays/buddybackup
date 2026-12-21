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
        eprintln!(
            "note: this program lives at {s}; if you move it, run `bb service install` again."
        );
    }
    Ok(p)
}

fn home_dir() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("HOME").context("no home folder")?,
    ))
}

/// This computer's name, for the name friends see.
pub fn machine_name() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|h| h.trim().to_string())
        })
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "server".into())
}

/// Quote a value for a systemd unit's ExecStart line.
fn unit_quote(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .map(|m| m.uid() == 0)
        .unwrap_or(false)
}

/// Root (a server or container) gets a system service: it starts at boot and needs no login
/// session or "linger". Anyone else gets a per-user service.
fn unit_path() -> Result<PathBuf> {
    if is_root() {
        return Ok(PathBuf::from("/etc/systemd/system/buddybackup.service"));
    }
    Ok(home_dir()?.join(".config/systemd/user/buddybackup.service"))
}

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

/// Keep this user's services running without a login session, so a server started by a
/// normal user still runs after a reboot or logout. Returns whether it is on.
fn enable_linger() -> bool {
    let user = std::env::var("USER").unwrap_or_default();
    if user.is_empty() {
        return false;
    }
    let on = || {
        Command::new("loginctl")
            .args(["show-user", &user, "--property=Linger"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("Linger=yes"))
            .unwrap_or(false)
    };
    on() || (Command::new("loginctl")
        .args(["enable-linger", &user])
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
        && on())
}

/// What kind of machine the service is for: a server must keep running with nobody logged in.
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Desktop,
    Server,
}

pub fn install(home: &Home) -> Result<String> {
    install_as(home, Kind::Desktop).map(|i| i.msg)
}

/// What installing the service did.
pub struct Installed {
    pub msg: String,
    /// Something the person must do (a server that won't survive a reboot).
    pub warn: bool,
}

fn done(msg: String) -> Result<Installed> {
    Ok(Installed { msg, warn: false })
}

pub fn install_as(home: &Home, kind: Kind) -> Result<Installed> {
    if std::env::var_os("BB_NO_SERVICE").is_some() {
        return done("(background service skipped: BB_NO_SERVICE is set)".into());
    }
    let exe = exe()?;
    let root = is_root();
    if !has_systemd() {
        bail!("this machine doesn't run systemd (some minimal containers don't), so there's nothing to install. Start it yourself with: {} --home {} run   (in Docker, make that the container's command)", exe.display(), home.0.display());
    }
    let path = unit_path()?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    let wanted = if root {
        "multi-user.target"
    } else {
        "default.target"
    };
    let unit = format!(
        "[Unit]\nDescription=buddybackup (encrypted peer backups)\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nExecStart={} --home {} run\nRestart=always\nRestartSec=10\n\n[Install]\nWantedBy={}\n",
        unit_quote(&exe.to_string_lossy()),
        unit_quote(&home.0.to_string_lossy()),
        wanted
    );
    std::fs::write(&path, unit)?;
    if !systemctl(&["daemon-reload"])
        || !systemctl(&["enable", "buddybackup.service"])
        || !systemctl(&["restart", "buddybackup.service"])
    {
        bail!("wrote {} but couldn't start it with systemctl. Try by hand: systemctl{} enable --now buddybackup", path.display(), if root { "" } else { " --user" });
    }
    if root {
        return done(format!(
            "buddybackup now runs in the background and starts at boot ({}).",
            path.display()
        ));
    }
    if kind == Kind::Server {
        if enable_linger() {
            return done(format!(
                "buddybackup now runs in the background and starts at boot ({}).",
                path.display()
            ));
        }
        return Ok(Installed {
            msg: format!(
                "buddybackup runs in the background now ({}), but only while you are logged in.\nIMPORTANT for a server: to keep it running after a reboot or logout, run once (it may ask for your password):\n    sudo loginctl enable-linger $USER",
                path.display()
            ),
            warn: true,
        });
    }
    done(format!(
        "buddybackup now runs in the background and starts when you log in ({}).\nTo keep it running while you're logged out (a laptop with the lid closed), also run: loginctl enable-linger $USER",
        path.display()
    ))
}

pub fn uninstall() -> Result<String> {
    systemctl(&["disable", "--now", "buddybackup.service"]);
    let _ = std::fs::remove_file(unit_path()?);
    systemctl(&["daemon-reload"]);
    if let Some((e, i)) = desktop_paths() {
        let _ = std::fs::remove_file(e);
        let _ = std::fs::remove_file(i);
    }
    Ok("buddybackup no longer starts by itself. Your backups and keys are untouched.".into())
}

/// Install the service, staying quiet unless the person has to do something about it (an
/// error, or a server that won't survive a reboot). Never hides that advice.
fn install_and_tell(home: &Home, kind: Kind) {
    match install_as(home, kind) {
        Ok(i) if i.warn => println!("{}", i.msg),
        Ok(_) => {}
        Err(e) => eprintln!("Couldn't start the background service: {e:#}"),
    }
}

fn quiet_runner(home: &Home) -> Result<impl Fn(&[&str]) -> Result<()>> {
    let me = std::env::current_exe()?;
    let h = home.0.clone();
    Ok(move |args: &[&str]| -> Result<()> {
        let out = Command::new(&me)
            .arg("--home")
            .arg(&h)
            .args(args)
            .output()?;
        if !out.status.success() {
            eprint!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            bail!("`bb {}` failed", args.first().copied().unwrap_or(""));
        }
        Ok(())
    })
}

/// A desktop: it protects what you choose and manages your server and containers. It keeps no
/// keys and stores nothing for friends; the page connects it to your server.
pub fn setup(home: &Home) -> Result<()> {
    std::fs::create_dir_all(&home.0)?;
    install_and_tell(home, Kind::Desktop);
    desktop_entry(home);
    if std::env::var_os("BB_NO_OPEN").is_some() {
    } else if graphical() {
        let _ = open_ui(home);
    } else {
        println!("Done. Run `bb open` for the control page.");
    }
    Ok(())
}

/// Your always-on server: keys, storage, boot service, and the code that connects your desktop.
/// Safe to run again: it only prints a fresh code.
pub fn server(home: &Home, name: Option<String>, store: Option<PathBuf>) -> Result<()> {
    let run = quiet_runner(home)?;
    let ident = home.0.join("identity.txt");
    let name = name.unwrap_or_else(machine_name);
    std::fs::create_dir_all(&home.0)?;
    if !ident.exists() {
        run(&[
            "keygen",
            "--phrase",
            "--out",
            &ident.to_string_lossy(),
            "--save-phrase",
            &home.0.join("recovery-phrase.txt").to_string_lossy(),
        ])?;
    }
    if home.config()?.node.is_none() {
        let store = store.unwrap_or_else(|| home.0.join("store"));
        run(&[
            "node",
            "init",
            "--store",
            &store.to_string_lossy(),
            "--name",
            &name,
            "--identity",
            &ident.to_string_lossy(),
        ])?;
    }
    if let Err(e) = install_as(home, Kind::Server).map(|i| println!("{}", i.msg)) {
        eprintln!("Couldn't start the background service: {e:#}");
        eprintln!("Start it yourself with `bb run`, then run this again for the code.");
    }
    // Give a just-started service a moment before handing out tickets it must answer.
    std::thread::sleep(std::time::Duration::from_millis(800));
    println!(
        "Your server is ready. In the Buddybackup app on your desktop, paste this code:\n\n{}\n",
        crate::net::make_pair_code(home)?
    );
    Ok(())
}

/// `bb connect`: turn this server or container into a machine your controller manages. It protects
/// whatever you choose on the controller's page, and sends the encrypted copies to your node.
pub fn connect(
    home: &Home,
    key: String,
    node_ticket: Option<String>,
    addr: Option<String>,
) -> Result<()> {
    let run = quiet_runner(home)?;
    if home.config()?.agent.is_none() {
        run(&[
            "agent",
            "init",
            "--store",
            &home.0.join("unused").to_string_lossy(),
            "--recipient",
            &key,
        ])?;
    }
    // Made first so linking can leave it on the node: the page that made this command picks it
    // up from there and finishes by itself. The printed copy is for when it can't.
    let ticket = crate::net::make_ticket(home, crate::net::TicketFor::Controller)?;
    let mut handed = false;
    if home.config()?.agent.and_then(|a| a.node).is_none() {
        let t = node_ticket.context(
            "this machine isn't linked to your storage yet: add --node <code> from the page",
        )?;
        let mut a = vec!["agent", "link-node", t.as_str(), "--back", ticket.as_str()];
        if let Some(x) = addr.as_deref() {
            a.extend(["--addr", x]);
        }
        run(&a)?;
        handed = true;
    }
    install_and_tell(home, Kind::Server);
    if handed {
        println!("Done. The Buddybackup page adds this computer by itself within a few seconds.\nIf it doesn't, paste this code there:\n\n{ticket}\n");
    } else {
        println!("Paste this on the Buddybackup page:\n\n{ticket}\n");
    }
    Ok(())
}

fn graphical() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
}

/// Is a control page already listening for this URL?
fn page_alive(url: &str) -> bool {
    use std::io::{Read, Write};
    let Some((hostport, token)) = url.strip_prefix("http://").and_then(|r| r.split_once("/#"))
    else {
        return false;
    };
    let Ok(addr) = hostport.parse::<std::net::SocketAddr>() else {
        return false;
    };
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(1))
    else {
        return false;
    };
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
    let running = || {
        std::fs::read_to_string(&file)
            .ok()
            .map(|u| u.trim().to_string())
            .filter(|u| page_alive(u))
    };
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
    let ok = Command::new("xdg-open")
        .arg(&url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok();
    if !ok {
        println!("Open this in your browser: {url}");
    }
    Ok(())
}

const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64"><rect width="64" height="64" rx="14" fill="#1f3a34"/><circle cx="23" cy="32" r="9" fill="none" stroke="#f1ede4" stroke-width="5"/><circle cx="41" cy="32" r="9" fill="none" stroke="#e8a33d" stroke-width="5"/></svg>"##;

fn desktop_paths() -> Option<(PathBuf, PathBuf)> {
    let h = home_dir().ok()?;
    Some((
        h.join(".local/share/applications/buddybackup.desktop"),
        h.join(".local/share/icons/hicolor/scalable/apps/buddybackup.svg"),
    ))
}

/// Put "Buddybackup" in the app menu so the control page opens with a click. Returns whether it did.
pub fn desktop_entry(home: &Home) -> bool {
    if is_root() || !(graphical() || std::env::var_os("BB_FORCE_DESKTOP").is_some()) {
        return false;
    }
    let (Some((entry, icon)), Ok(exe)) = (desktop_paths(), std::env::current_exe()) else {
        return false;
    };
    let q = |p: &std::path::Path| {
        format!(
            "\"{}\"",
            p.display()
                .to_string()
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
        )
    };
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
