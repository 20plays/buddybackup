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
    println!("\nAll set. Open the control page with:  bb ui\nThere, choose \"Protect something\" and pick KeePassXC, your files, or whatever you want kept safe.");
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
