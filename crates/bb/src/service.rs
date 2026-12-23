//! `bb service install`: keep `bb run` going in the background and start it at login, so a desktop
//! (KeePassXC, game saves) is protected without anyone remembering to launch anything.

use crate::home::Home;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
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

/// What starts background programs on this machine.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Init {
    Systemd,
    /// Void Linux, Artix with runit, ...
    Runit,
    Other,
}

fn init() -> Init {
    let there = |p: &str| std::path::Path::new(p).exists();
    if runit_root().is_some() {
        Init::Runit
    } else if there("/run/systemd/system") {
        Init::Systemd
    } else if there("/run/runit")
        || std::fs::read_to_string("/proc/1/comm").is_ok_and(|c| c.trim() == "runit")
    {
        Init::Runit
    } else {
        Init::Other
    }
}

/// Tests: use runit's folders below this one instead of the real ones.
fn runit_root() -> Option<PathBuf> {
    std::env::var_os("BB_RUNIT_ROOT").map(PathBuf::from)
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

/// Who `bb run` should be when root installs the service for someone else's `~/.bb`
/// (`sudo bb --home ~/.bb service install`): the owner of that folder, never root, so their
/// files stay theirs.
struct RunAs {
    uid: u32,
    gid: u32,
    name: String,
    home: PathBuf,
    groups: Vec<u32>,
}

fn run_as(home: &Home) -> Result<Option<RunAs>> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata(&home.0)?.uid();
    if uid == 0 || (!is_root() && runit_root().is_none()) {
        return Ok(None);
    }
    let passwd = Command::new("getent")
        .args(["passwd", &uid.to_string()])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .or_else(|| std::fs::read_to_string("/etc/passwd").ok())
        .unwrap_or_default();
    let f: Vec<&str> = passwd
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .find(|f| f.len() >= 6 && f[2] == uid.to_string())
        .with_context(|| format!("{} belongs to an unknown user ({uid})", home.0.display()))?;
    let name = f[0].to_string();
    // Their other groups too (docker, say), as a login would have.
    let groups = Command::new("id")
        .args(["-G", &name])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .filter_map(|g| g.parse().ok())
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(RunAs {
        uid,
        gid: f[3].parse()?,
        home: PathBuf::from(f[5]),
        name,
        groups,
    }))
}

/// Quote for a shell script.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The runit `run` script. `who`: drop from root to this user first.
fn runit_script(exe: &str, bb_home: &str, home: &str, who: Option<&RunAs>) -> String {
    let drop = who.map_or(String::new(), |w| {
        // Numeric form: ":uid:gid:more groups".
        let mut ids = vec![w.gid];
        ids.extend(w.groups.iter().filter(|g| **g != w.gid));
        let ids: Vec<String> = ids.iter().map(|g| g.to_string()).collect();
        format!("chpst -u :{}:{} ", w.uid, ids.join(":"))
    });
    let user = who.map_or(String::new(), |w| {
        format!("export USER={0} LOGNAME={0}\n", sh_quote(&w.name))
    });
    format!(
        "#!/bin/sh\n# buddybackup (encrypted peer backups). Written by `bb service install`.\nexec 2>&1\nexport HOME={}\n{user}cd \"$HOME\" || exit 1\nexec {drop}{} --home {} run\n",
        sh_quote(home),
        sh_quote(exe),
        sh_quote(bb_home),
    )
}

const RUNIT_LOG: &str = "#!/bin/sh\n# To the system log where there is one (Void), else to /var/log/buddybackup.\nif command -v vlogger >/dev/null 2>&1; then exec vlogger -t buddybackup -p daemon; fi\nmkdir -p /var/log/buddybackup && exec svlogd -tt /var/log/buddybackup\n";

fn write_exec(p: &Path, text: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(p, text).with_context(|| format!("writing {}", p.display()))?;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// Where runit keeps service definitions and which folder it watches: Void has /etc/sv and
/// /var/service, Artix /etc/runit/sv and /run/runit/service.
fn runit_dirs() -> Result<(PathBuf, PathBuf)> {
    let r = runit_root().unwrap_or_else(|| "/".into());
    let first = |v: &[&str]| v.iter().map(|p| r.join(p)).find(|p| p.is_dir());
    let sv = first(&["etc/runit/sv", "etc/sv"]).unwrap_or_else(|| r.join("etc/sv"));
    let live = first(&[
        "var/service",
        "run/runit/service",
        "service",
        "etc/service",
    ])
    .context("couldn't find the folder runit watches (looked for /var/service, /run/runit/service, /service)")?;
    Ok((sv, live))
}

/// Link a service definition into a watched folder and wait until runit has picked it up.
fn runit_enable(def: &Path, live: &Path) -> Result<()> {
    let link = live.join("buddybackup");
    let had = link.symlink_metadata().is_ok();
    if link.read_link().ok().as_deref() != Some(def) {
        if had {
            std::fs::remove_file(&link)
                .with_context(|| format!("{} is in the way", link.display()))?;
        }
        std::os::unix::fs::symlink(def, &link)
            .with_context(|| format!("linking {}", link.display()))?;
    }
    let sv = |cmd: &str| {
        Command::new("sv")
            .args(["-w", "20", cmd])
            .arg(&link)
            .stdin(std::process::Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success())
    };
    if had && sv("status") {
        // Already running: take the new script (and program).
        if sv("restart") {
            return Ok(());
        }
        bail!("`sv restart {}` failed", link.display());
    }
    // runit looks for new services every five seconds.
    for _ in 0..60 {
        if def.join("supervise/ok").exists() && sv("status") {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    bail!(
        "linked {} but runit hasn't started it; check with: sv status {}",
        link.display(),
        link.display()
    )
}

/// The folder watched by this user's own `runsvdir`, if they run one (a common Void setup).
fn user_runsvdir() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let me = std::fs::metadata("/proc/self").ok()?.uid();
    for e in std::fs::read_dir("/proc").ok()?.flatten() {
        let p = e.path();
        if std::fs::metadata(&p).is_ok_and(|m| m.uid() == me)
            && std::fs::read_to_string(p.join("comm")).is_ok_and(|c| c.trim() == "runsvdir")
        {
            let cmd = std::fs::read(p.join("cmdline")).ok()?;
            // runsvdir [-P] dir [log]
            let dir = cmd
                .split(|b| *b == 0)
                .skip(1)
                .map(|a| PathBuf::from(String::from_utf8_lossy(a).to_string()))
                .find(|a| a.is_absolute() && a.is_dir());
            if dir.is_some() {
                return dir;
            }
        }
    }
    None
}

fn install_runit(home: &Home, exe: &Path) -> Result<Installed> {
    let (exe_s, home_s) = (exe.to_string_lossy(), home.0.to_string_lossy());
    if is_root() || runit_root().is_some() {
        let who = run_as(home)?;
        let user_home = match &who {
            Some(w) => w.home.clone(),
            None => home_dir().unwrap_or_else(|_| "/root".into()),
        };
        let (sv, live) = runit_dirs()?;
        let def = sv.join("buddybackup");
        write_exec(
            &def.join("run"),
            &runit_script(&exe_s, &home_s, &user_home.to_string_lossy(), who.as_ref()),
        )?;
        write_exec(&def.join("log/run"), RUNIT_LOG)?;
        // This replaces whatever that user started by hand or at login.
        let _ = std::fs::remove_file(user_home.join(AUTOSTART));
        stop_running(home);
        runit_enable(&def, &live)?;
        let _ = std::fs::remove_file(home.0.join(NOTE));
        return done(format!(
            "buddybackup now runs in the background and starts at boot ({}). Check it with: sudo sv status buddybackup",
            def.display()
        ));
    }
    if let Some(live) = user_runsvdir() {
        let def = home.0.join("sv");
        write_exec(
            &def.join("run"),
            &runit_script(&exe_s, &home_s, &home_dir()?.to_string_lossy(), None),
        )?;
        stop_running(home);
        runit_enable(&def, &live)?;
        return done(format!(
            "buddybackup now runs in the background, started by your own runit services ({}).",
            live.display()
        ));
    }
    at_login(home, exe)
}

const AUTOSTART: &str = ".config/autostart/buddybackup-run.desktop";
/// What the person still has to do, for the app to show.
pub const NOTE: &str = "service-note.txt";

/// No service manager we can use as this user: start it now, and at each desktop login, and say
/// how to have it start at boot.
fn at_login(home: &Home, exe: &Path) -> Result<Installed> {
    let entry = home_dir()?.join(AUTOSTART);
    std::fs::create_dir_all(entry.parent().unwrap())?;
    let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    std::fs::write(
        &entry,
        format!(
            "[Desktop Entry]\nType=Application\nName=Buddybackup (background)\nExec={} --home {} run\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
            q(&exe.to_string_lossy()),
            q(&home.0.to_string_lossy())
        ),
    )?;
    if running_pid(home).is_none() {
        use std::os::unix::process::CommandExt;
        let log = std::fs::File::create(home.0.join("run.log"))?;
        Command::new(exe)
            .arg("--home")
            .arg(&home.0)
            .arg("run")
            .stdin(std::process::Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0)
            .spawn()
            .context("starting it in the background")?;
    }
    let cmd = format!(
        "sudo {} --home {} service install",
        sh_quote(&exe.to_string_lossy()),
        sh_quote(&home.0.to_string_lossy())
    );
    let _ = crate::home::write_private(&home.0.join(NOTE), &cmd);
    Ok(Installed {
        msg: format!(
            "buddybackup runs in the background now, and starts when you log in to your desktop.\nTo have it start with the computer instead (recommended, and needed on a server or with a plain window manager), run once:\n    {cmd}"
        ),
        warn: true,
    })
}

/// The `bb run` that holds this folder, if one does. Its ID is in the lock file.
fn running_pid(home: &Home) -> Option<u32> {
    let p = home.0.join("run.lock");
    let f = std::fs::File::open(&p).ok()?;
    if f.try_lock_shared().is_ok() {
        return None; // nobody holds it
    }
    std::fs::read_to_string(&p).ok()?.trim().parse().ok()
}

fn stop_running(home: &Home) {
    if let Some(pid) = running_pid(home) {
        let _ = Command::new("kill").arg(pid.to_string()).status();
        for _ in 0..50 {
            if running_pid(home).is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

/// Only one `bb run` per folder: started at login *and* as a service, the second waits quietly
/// and takes over if the first ever stops. Keep the result for as long as it runs.
pub fn only_one(home: &Home) -> Result<std::fs::File> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.0.join("run.lock"))?;
    if f.try_lock().is_err() {
        eprintln!(
            "buddybackup is already running for {}; waiting to take over if it stops",
            home.0.display()
        );
        f.lock()?;
    }
    f.set_len(0)?;
    write!(f, "{}", std::process::id())?;
    Ok(f)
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
    match init() {
        Init::Systemd => {}
        Init::Runit => return install_runit(home, &exe),
        // OpenRC, s6, dinit ...: a desktop can at least start it at login.
        Init::Other if !root && graphical() => return at_login(home, &exe),
        Init::Other => bail!("this machine runs neither systemd nor runit (some minimal containers don't), so there's nothing to install. Start it yourself with: {} --home {} run   (in Docker, make that the container's command)", exe.display(), home.0.display()),
    }
    let who = run_as(home)?;
    let path = unit_path()?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    let wanted = if root {
        "multi-user.target"
    } else {
        "default.target"
    };
    let unit = format!(
        "[Unit]\nDescription=buddybackup (encrypted peer backups)\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\n{}ExecStart={} --home {} run\nRestart=always\nRestartSec=10\n\n[Install]\nWantedBy={}\n",
        who.map_or(String::new(), |w| format!("User={}\n", w.name)),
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

pub fn uninstall(home: &Home) -> Result<String> {
    match init() {
        Init::Systemd => {
            systemctl(&["disable", "--now", "buddybackup.service"]);
            let _ = std::fs::remove_file(unit_path()?);
            systemctl(&["daemon-reload"]);
        }
        Init::Runit => {
            let mut live: Vec<(PathBuf, PathBuf)> = vec![];
            if is_root() || runit_root().is_some() {
                let (sv, l) = runit_dirs()?;
                live.push((sv.join("buddybackup"), l));
            } else if let Some(l) = user_runsvdir() {
                live.push((home.0.join("sv"), l));
            }
            for (def, l) in live {
                let link = l.join("buddybackup");
                let sv = |args: &[&str], p: &Path| {
                    Command::new("sv")
                        .args(args)
                        .arg(p)
                        .output()
                        .is_ok_and(|o| o.status.success())
                };
                sv(&["-w", "20", "stop"], &link);
                let _ = std::fs::remove_file(&link);
                // Its supervisor still has files open in there: let it go first.
                sv(&["exit"], &def);
                for _ in 0..40 {
                    if !sv(&["status"], &def) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                let _ = std::fs::remove_dir_all(&def);
            }
        }
        Init::Other => {}
    }
    if let Ok(h) = home_dir() {
        if std::fs::remove_file(h.join(AUTOSTART)).is_ok() {
            stop_running(home);
        }
    }
    let _ = std::fs::remove_file(home.0.join(NOTE));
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
/// Start at boot, for a server that was just set up; says what to do if that isn't possible.
pub fn keep_running(home: &Home) {
    install_and_tell(home, Kind::Server);
}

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

/// Why the app couldn't be used last time (the page in the browser shows it).
pub const APP_NOTE: &str = "app-note.txt";

fn app_path(home: &Home) -> PathBuf {
    home.0
        .join("app")
        .join(crate::version::current())
        .join("bb-app")
}

/// Download the app made with exactly this version. Signed like `bb` itself, under its own name
/// ("app_x86_64"), so neither can be passed off as the other.
fn fetch_app(home: &Home) -> Result<()> {
    let ver = crate::version::current();
    let got = tokio::runtime::Runtime::new()?.block_on(crate::update::fetch_release_binary(
        home,
        &format!("v{ver}"),
        &format!("app_{}", std::env::consts::ARCH),
    ))?;
    let here = app_path(home);
    let all = home.0.join("app");
    let _ = std::fs::remove_dir_all(&all); // older versions
    std::fs::create_dir_all(here.parent().context("odd path")?)?;
    let tmp = here.with_extension(format!("part{}", std::process::id()));
    std::fs::copy(&got, &tmp)?;
    std::fs::rename(&tmp, &here)?;
    Ok(())
}

/// After an update of `bb`, have the matching app ready before it is next opened. Only on
/// computers that have it in their app menu; a failure is retried when it is opened.
pub fn prefetch_app(home: &Home) {
    if std::env::var_os("BB_NO_SERVICE").is_some()
        || crate::version::current() == "0.1.0"
        || app_path(home).is_file()
        || !desktop_paths().is_some_and(|(e, _)| e.is_file())
    {
        return;
    }
    let home = Home(home.0.clone());
    std::thread::spawn(move || {
        let _ = fetch_app(&home);
    });
}

/// The desktop app, if it is here and works: beside this program, or downloaded earlier for
/// exactly this version. `None` with a reason when it can't be used on this computer.
fn find_app(home: &Home) -> std::result::Result<PathBuf, String> {
    let works = |p: &Path| -> std::result::Result<(), String> {
        // Only checks that its libraries load; opens no window.
        match Command::new(p)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .output()
        {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => {
                let e = String::from_utf8_lossy(&o.stderr).to_string();
                Err(
                    if e.contains("libadwaita") || e.contains("libgtk-4") || e.contains("GTK 4") {
                        "the app needs GTK 4 and libadwaita (1.5 or newer). Install the package called libadwaita (Arch, Fedora, Void) or libadwaita-1-0 (Debian, Ubuntu), then open Buddybackup again".into()
                    } else {
                        format!(
                            "the app doesn't run on this system ({})",
                            e.lines().next().unwrap_or("no reason given")
                        )
                    },
                )
            }
            // A glibc program on a musl system: the loader itself is missing.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && p.exists() => {
                Err("the app isn't built for this system's C library (musl)".into())
            }
            Err(e) => Err(format!("{e}")),
        }
    };
    if let Some(p) = std::env::var_os("BB_APP").map(PathBuf::from) {
        return works(&p).map(|_| p);
    }
    let ver = crate::version::current();
    // Beside this program (built from source, or packaged by a distribution), if it's from the
    // same version.
    let beside = crate::update::own_binary()
        .map_err(|e| format!("{e:#}"))?
        .with_file_name("bb-app");
    if beside.is_file()
        && Command::new(&beside)
            .arg("--version")
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == format!("bb-app {ver}"))
    {
        return Ok(beside);
    }
    let here = app_path(home);
    if !here.is_file() {
        if ver == "0.1.0" {
            return Err("this is a development build without the app beside it".into());
        }
        println!("Getting the Buddybackup app (once per version)...");
        fetch_app(home).map_err(|e| format!("couldn't get the app: {e:#}"))?;
    }
    works(&here).map(|_| here)
}

/// `bb open`: show the app. Where it can't run (no GTK 4, a musl system), the same controls
/// open as a page in the browser instead, after saying why.
pub fn open_ui(home: &Home) -> Result<()> {
    if graphical() && std::env::var_os("BB_NO_OPEN").is_none() {
        match find_app(home) {
            Ok(app) => {
                use std::os::unix::process::CommandExt;
                let mut c = Command::new(app);
                c.env("BB_BIN", crate::update::own_binary()?)
                    .env("BB_HOME", &home.0)
                    .stdin(std::process::Stdio::null())
                    .process_group(0);
                c.spawn().context("starting the app")?;
                let _ = std::fs::remove_file(home.0.join(APP_NOTE));
                return Ok(());
            }
            Err(why) => {
                eprintln!("Opening in your browser instead: {why}.");
                let _ = crate::home::write_private(&home.0.join(APP_NOTE), &why);
            }
        }
    }
    open_page(home)
}

/// The control page in the browser, started first if it isn't running.
fn open_page(home: &Home) -> Result<()> {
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
        "[Desktop Entry]\nType=Application\nName=Buddybackup\nComment=Encrypted backups kept by your friends\nExec={} --home {} open\nIcon=buddybackup\nTerminal=false\nCategories=Utility;\nStartupNotify=true\nStartupWMClass=io.github._20plays.Buddybackup\n",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runit_script_quotes_and_drops_to_the_owner() {
        let w = RunAs {
            uid: 1000,
            gid: 100,
            name: "kim".into(),
            home: "/home/kim".into(),
            groups: vec![100, 998],
        };
        let t = runit_script(
            "/home/kim/it's here/bb",
            "/home/kim/.bb",
            "/home/kim",
            Some(&w),
        );
        assert!(t.contains("exec chpst -u :1000:100:998 '/home/kim/it'\\''s here/bb' --home '/home/kim/.bb' run\n"), "{t}");
        assert!(t.contains("export HOME='/home/kim'\n"));
        let t = runit_script("/usr/local/bin/bb", "/root/.bb", "/root", None);
        assert!(!t.contains("chpst"));
        for t in [t.as_str(), RUNIT_LOG] {
            let ok = Command::new("sh").args(["-n", "-c", t]).status().unwrap();
            assert!(ok.success());
        }
    }

    #[test]
    fn a_second_run_can_tell_who_is_running() {
        let d = tempfile::tempdir().unwrap();
        let h = Home(d.path().to_path_buf());
        assert_eq!(running_pid(&h), None);
        let l = only_one(&h).unwrap();
        assert_eq!(running_pid(&h), Some(std::process::id()));
        drop(l);
        assert_eq!(running_pid(&h), None);
    }
}
