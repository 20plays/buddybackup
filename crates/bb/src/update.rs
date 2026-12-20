//! Update management. The controller pushes a new `bb` binary to an agent or node over iroh;
//! the receiver checks it, swaps it in, keeps the old one for rollback, and restarts itself.
//!
//! Safety, in order:
//!  1. only enrolled controllers may push (same node-ID check as every other request);
//!  2. the body must match the announced sha256 and size;
//!  3. the new binary must run (`bb selftest`) and report the announced version and this
//!     machine's target (so a wrong-architecture file is refused, not installed);
//!  4. the old binary is kept as `updates/bb.prev`;
//!  5. after the restart the new version must stay up for a settle period, else the
//!     controller (or the startup guard, after repeated crashes) rolls back.

use crate::home::{self, Home};
use crate::node::{read_msg, recv_file, send_file, write_msg};
use crate::version;
use anyhow::{bail, ensure, Context, Result};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

/// Make a file runnable.
fn make_executable(p: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))
}
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const UPDATE_ALPN: &[u8] = b"buddybackup/update/0";
const MAX_BINARY: u64 = 200 * 1024 * 1024;
/// A new version that crashes this many times before settling is rolled back automatically.
const MAX_ATTEMPTS: u32 = 3;

#[derive(Debug, Serialize, Deserialize)]
pub enum UpdReq {
    Info,
    /// Followed by `size` raw bytes.
    Push {
        version: String,
        sha256: String,
        size: u64,
        force: bool,
    },
    Rollback,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum UpdResp {
    Info(Info),
    Ok {
        note: String,
        /// The machine is restarting on the new version (older versions only said so in `note`).
        #[serde(default)]
        restarting: bool,
    },
    Err(String),
}

impl UpdResp {
    fn ok(note: impl Into<String>, restarting: bool) -> Self {
        UpdResp::Ok {
            note: note.into(),
            restarting,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Info {
    pub version: String,
    pub target: String,
    pub roles: Vec<String>,
    /// Version kept for rollback, if any.
    pub previous: Option<String>,
    pub last_update: Option<UpdateState>,
    /// False when the binary's folder isn't writable here (an update would fail).
    pub can_update: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateState {
    pub from: String,
    pub to: String,
    pub at: u64,
    /// "restarting" until it has stayed up, then "ok"; "rolled_back" after a rollback.
    pub status: String,
    pub attempts: u32,
}

// ------------------------------------------------------------- process identity

static LAUNCH: OnceLock<(PathBuf, Vec<std::ffi::OsString>)> = OnceLock::new();

/// Remember how this process was started, before any update replaces the file.
pub fn remember_launch() {
    if let Ok(exe) = std::env::current_exe() {
        let exe = PathBuf::from(
            exe.to_string_lossy()
                .trim_end_matches(" (deleted)")
                .to_string(),
        );
        let _ = LAUNCH.set((exe, std::env::args_os().skip(1).collect()));
    }
}

fn exe_path() -> Result<PathBuf> {
    Ok(LAUNCH.get().context("launch path unknown")?.0.clone())
}

fn dir(home: &Home) -> PathBuf {
    home.0.join("updates")
}
fn state_path(home: &Home) -> PathBuf {
    dir(home).join("state.json")
}
fn prev_path(home: &Home) -> PathBuf {
    dir(home).join("bb.prev")
}
fn prev_ver_path(home: &Home) -> PathBuf {
    dir(home).join("bb.prev.version")
}

fn read_state(home: &Home) -> Option<UpdateState> {
    serde_json::from_slice(&std::fs::read(state_path(home)).ok()?).ok()
}
fn write_state(home: &Home, s: &UpdateState) -> Result<()> {
    std::fs::create_dir_all(dir(home))?;
    home::write_private(&state_path(home), &serde_json::to_string_pretty(s)?)
}

fn can_write_next_to(exe: &Path) -> bool {
    let Some(d) = exe.parent() else { return false };
    let probe = d.join(format!(".bb-probe.{}", std::process::id()));
    let ok = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

pub fn info(home: &Home) -> Info {
    Info {
        version: version::current().into(),
        target: version::target(),
        roles: home.config().map(|c| c.roles).unwrap_or_default(),
        previous: std::fs::read_to_string(prev_ver_path(home))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|_| prev_path(home).exists()),
        last_update: read_state(home),
        can_update: exe_path().map(|p| can_write_next_to(&p)).unwrap_or(false),
    }
}

// --------------------------------------------------------------- startup guard

#[derive(Debug, PartialEq)]
pub enum StartAction {
    Continue,
    Rollback,
}

/// Pure decision: given the saved state, what should a freshly started process do?
pub fn decide(state: &mut Option<UpdateState>, running: &str) -> StartAction {
    let Some(s) = state else {
        return StartAction::Continue;
    };
    if s.status != "restarting" || s.to != running {
        return StartAction::Continue;
    }
    s.attempts += 1;
    if s.attempts > MAX_ATTEMPTS {
        StartAction::Rollback
    } else {
        StartAction::Continue
    }
}

/// Call first thing in `bb run`. If a freshly installed version keeps dying before it
/// settles, put the previous one back and start that.
pub fn on_start(home: &Home) {
    let mut st = read_state(home);
    let act = decide(&mut st, version::current());
    if let Some(s) = &st {
        let _ = write_state(home, s);
    }
    if act == StartAction::Rollback {
        eprintln!(
            "version {} keeps failing to start; going back to the previous version",
            version::current()
        );
        match swap_in_previous(home) {
            Ok(_) => {
                if let Some(mut s) = st {
                    s.status = "rolled_back".into();
                    let _ = write_state(home, &s);
                }
                restart()
            }
            Err(e) => eprintln!("automatic rollback failed: {e:#}"),
        }
    }
}

/// After this long without crashing, the new version counts as good.
pub fn spawn_settle(home: Arc<Home>) {
    let secs: u64 = std::env::var("BB_SETTLE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(secs)).await;
        if let Some(mut s) = read_state(&home) {
            if s.status == "restarting" && s.to == version::current() {
                s.status = "ok".into();
                let _ = write_state(&home, &s);
                eprintln!("version {} has settled", s.to);
            }
        }
    });
}

// ----------------------------------------------------------------- applying

fn swap_in_previous(home: &Home) -> Result<String> {
    let prev = prev_path(home);
    ensure!(
        prev.exists(),
        "there is no previous version kept here to go back to"
    );
    let exe = exe_path()?;
    let prev_v = std::fs::read_to_string(prev_ver_path(home))
        .unwrap_or_default()
        .trim()
        .to_string();
    // The one we are leaving becomes the new "previous", so rollback can be undone.
    let staged = exe.with_file_name(format!(".bb.swap.{}", std::process::id()));
    std::fs::copy(&prev, &staged)?;
    make_executable(&staged)?;
    let leaving = std::fs::read(&exe).ok();
    std::fs::rename(&staged, &exe).context("replacing the binary")?;
    if let Some(bytes) = leaving {
        let tmp = prev.with_extension("tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &prev)?;
        std::fs::write(prev_ver_path(home), version::current())?;
    }
    Ok(prev_v)
}

/// Check a candidate binary by running it. Returns the version and target it reports.
fn selftest(bin: &Path) -> Result<(String, String)> {
    let mut child = std::process::Command::new(bin)
        .arg("selftest")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("the new file can't be run on this machine")?;
    let start = std::time::Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            bail!("the new file didn't answer its self-test in time");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output()?;
    ensure!(out.status.success(), "the new file failed its self-test");
    #[derive(Deserialize)]
    struct R {
        version: String,
        target: String,
    }
    let r: R =
        serde_json::from_slice(&out.stdout).context("the new file isn't a buddybackup binary")?;
    Ok((r.version, r.target))
}

/// Check and install a pushed binary. Returns what happened and whether to restart.
fn apply_push(
    home: &Home,
    version: &str,
    sha256: &str,
    size: u64,
    force: bool,
    body: &Path,
) -> Result<(String, bool)> {
    let (got, n) = bb_core::store::sha256_file(body)?;
    ensure!(
        n == size && got == sha256,
        "the file that arrived doesn't match its checksum; nothing was changed"
    );
    let exe = exe_path()?;
    ensure!(
        can_write_next_to(&exe),
        "this install can't replace its own binary ({} isn't writable by this user)",
        exe.display()
    );
    make_executable(body)?;
    let (v, t) = selftest(body)?;
    ensure!(
        v == version,
        "the file says it is version {v}, not {version}; refusing"
    );
    ensure!(
        t == version::target(),
        "the file is built for {t}, but this machine needs {}",
        version::target()
    );
    let cur = version::current();
    match version::cmp(&v, cur) {
        std::cmp::Ordering::Equal => {
            return Ok((format!("already on {cur}; nothing to do"), false))
        }
        std::cmp::Ordering::Less if !force => {
            bail!("{v} is older than the running {cur}; use --force to downgrade on purpose")
        }
        _ => {}
    }
    // Keep the running binary for rollback, then swap the new one in atomically.
    std::fs::create_dir_all(dir(home))?;
    let tmp = prev_path(home).with_extension("tmp");
    std::fs::copy(&exe, &tmp)?;
    std::fs::rename(&tmp, prev_path(home))?;
    std::fs::write(prev_ver_path(home), cur)?;
    let staged = exe.with_file_name(format!(".bb.new.{}", std::process::id()));
    std::fs::copy(body, &staged)?;
    make_executable(&staged)?;
    std::fs::rename(&staged, &exe).context("replacing the binary")?;
    write_state(
        home,
        &UpdateState {
            from: cur.into(),
            to: v.clone(),
            at: home::now(),
            status: "restarting".into(),
            attempts: 0,
        },
    )?;
    Ok((format!("updated {cur} -> {v}; restarting"), true))
}

/// Re-run this program in place (same PID, so a service manager notices nothing).
fn restart() -> ! {
    if let Some((exe, args)) = LAUNCH.get() {
        let err = std::process::Command::new(exe).args(args).exec();
        eprintln!("couldn't restart in place ({err}); exiting so the service manager can start it");
    }
    std::process::exit(75)
}

/// Replace this process with the installed program, run with `args` (used by `bb ui` to pick
/// up a new version after an update). Only returns if that fails.
pub fn reexec(args: &[std::ffi::OsString], envs: &[(&str, &str)]) -> std::io::Error {
    let exe = LAUNCH
        .get()
        .map(|l| l.0.clone())
        .or_else(|| own_binary().ok())
        .unwrap_or_default();
    std::process::Command::new(exe)
        .args(args)
        .envs(envs.iter().copied())
        .exec()
}

// ------------------------------------------------------------------ handler

#[derive(Clone)]
pub struct UpdateHandler(pub Arc<Home>);

impl std::fmt::Debug for UpdateHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UpdateHandler")
    }
}

impl ProtocolHandler for UpdateHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id().to_string();
        if !self
            .0
            .controllers()
            .iter()
            .any(|c| c.id == peer && !c.is_agent())
        {
            eprintln!("refused an update request from a stranger ({})", &peer[..8]);
            conn.close(1u32.into(), b"not enrolled");
            return Ok(());
        }
        let home = self.0.clone();
        let mut restart_after = false;
        let r: Result<()> = async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let req: UpdReq = read_msg(&mut recv).await?;
            let resp = match req {
                UpdReq::Info => UpdResp::Info(info(&home)),
                UpdReq::Push {
                    version,
                    sha256,
                    size,
                    force,
                } => {
                    if size == 0 || size > MAX_BINARY {
                        UpdResp::Err("that file is the wrong size for a buddybackup binary".into())
                    } else {
                        let tmp = dir(&home).join("incoming.bin");
                        std::fs::create_dir_all(dir(&home))?;
                        let r = async {
                            recv_file(&mut recv, &tmp, size).await?;
                            let (h2, t2) = (home.clone(), tmp.clone());
                            tokio::task::spawn_blocking(move || {
                                apply_push(&h2, &version, &sha256, size, force, &t2)
                            })
                            .await?
                        }
                        .await;
                        let _ = std::fs::remove_file(&tmp);
                        match r {
                            Ok((note, restarting)) => {
                                restart_after = restarting;
                                UpdResp::ok(note, restarting)
                            }
                            Err(e) => UpdResp::Err(format!("{e:#}")),
                        }
                    }
                }
                UpdReq::Rollback => match swap_in_previous(&home) {
                    Ok(v) => {
                        if let Some(mut s) = read_state(&home) {
                            s.status = "rolled_back".into();
                            let _ = write_state(&home, &s);
                        }
                        restart_after = true;
                        UpdResp::ok(format!("went back to {v}; restarting"), true)
                    }
                    Err(e) => UpdResp::Err(format!("{e:#}")),
                },
            };
            write_msg(&mut send, &resp).await?;
            send.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            eprintln!("update request failed: {e:#}");
        }
        if restart_after {
            tokio::time::sleep(Duration::from_millis(300)).await;
            restart();
        }
        Ok(())
    }
}

// ---------------------------------------------------------- controller side

async fn call(
    home: &Home,
    agent: &str,
    req: &UpdReq,
    body: Option<&Path>,
    timeout: Duration,
) -> Result<UpdResp> {
    let a = home.agent_ref(agent)?;
    let ep = crate::net::ctl_ep(home).await?;
    let r = async {
        let conn = crate::net::dial(&ep, crate::net::target(&a)?, UPDATE_ALPN).await?;
        let out = tokio::time::timeout(timeout, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            write_msg(&mut send, req).await?;
            if let Some(b) = body {
                send_file(&mut send, b).await?;
            }
            send.finish()?;
            anyhow::Ok(read_msg::<UpdResp>(&mut recv).await?)
        })
        .await;
        conn.close(0u32.into(), b"done");
        match out {
            Err(_) => bail!("`{agent}` took too long to answer"),
            Ok(Err(e)) if format!("{e:#}").contains("not enrolled") => {
                bail!("`{agent}` doesn't know this machine; enroll again")
            }
            Ok(r) => r,
        }
    }
    .await;
    crate::net::ctl_done(ep).await;
    r
}

pub async fn get_info(home: &Home, agent: &str) -> Result<Info> {
    match call(home, agent, &UpdReq::Info, None, Duration::from_secs(30)).await? {
        UpdResp::Info(i) => Ok(i),
        UpdResp::Err(e) => bail!("{e}"),
        _ => bail!("unexpected answer"),
    }
}

/// What the controller itself is: the binary used for updates when none is given.
pub fn own_binary() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::current_exe()?
            .to_string_lossy()
            .trim_end_matches(" (deleted)")
            .to_string(),
    ))
}

// ---- finding and fetching releases from GitHub ----------------------------------------

static LATEST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn release_api() -> String {
    std::env::var("BB_RELEASE_API").unwrap_or_else(|_| {
        "https://api.github.com/repos/20plays/buddybackup/releases/latest".into()
    })
}

fn release_base() -> String {
    std::env::var("BB_RELEASE_URL")
        .unwrap_or_else(|_| "https://github.com/20plays/buddybackup/releases".into())
}

fn curl(args: &[&str]) -> Result<Vec<u8>> {
    let o = std::process::Command::new("curl")
        .args(["-fsSL", "--max-time", "120"])
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .context("running curl (is it installed?)")?;
    ensure!(
        o.status.success(),
        "couldn't reach GitHub ({})",
        String::from_utf8_lossy(&o.stderr).trim()
    );
    Ok(o.stdout)
}

/// The newest published release, as (version like "0.1.3", tag like "v0.1.3"). Remembers the answer.
pub async fn latest_release() -> Result<(String, String)> {
    let body = tokio::task::spawn_blocking(|| {
        curl(&["-H", "Accept: application/vnd.github+json", &release_api()])
    })
    .await??;
    let v: serde_json::Value =
        serde_json::from_slice(&body).context("GitHub's answer wasn't understood")?;
    let tag = v["tag_name"]
        .as_str()
        .context("no release found")?
        .to_string();
    let ver = tag.trim_start_matches('v').to_string();
    *LATEST.lock().unwrap() = Some(ver.clone());
    Ok((ver, tag))
}

/// The newest release seen so far (without asking the network).
pub fn latest_known() -> Option<String> {
    LATEST.lock().unwrap().clone()
}

/// Download (and check) the release binary for one CPU architecture, keeping it for reuse.
pub async fn fetch_release_binary(home: &Home, tag: &str, arch: &str) -> Result<PathBuf> {
    ensure!(
        arch.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "odd architecture name"
    );
    let dir = home.0.join("updates-cache").join(tag);
    let (tag, arch) = (tag.to_string(), arch.to_string());
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir)?;
        let bin = dir.join(format!("bb-{arch}-linux"));
        let base = format!("{}/download/{tag}/bb-{arch}-linux", release_base());
        let sumf = curl(&[&format!("{base}.sha256")])?;
        let want = String::from_utf8_lossy(&sumf)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
        ensure!(want.len() == 64, "the release has no checksum for {arch}");
        if bin.exists()
            && bb_core::store::sha256_file(&bin)
                .map(|(h, _)| h == want)
                .unwrap_or(false)
        {
            return Ok(bin);
        }
        let data = curl(&[&base])?;
        let part = bin.with_extension("part");
        std::fs::write(&part, &data)?;
        std::fs::rename(&part, &bin)?;
        let (got, _) = bb_core::store::sha256_file(&bin)?;
        if got != want {
            let _ = std::fs::remove_file(&bin);
            bail!("the download didn't match its checksum; not using it");
        }
        make_executable(&bin)?;
        // Keep only this release's files.
        if let Some(parent) = dir.parent() {
            for e in std::fs::read_dir(parent)?.flatten() {
                if e.path() != dir {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        Ok(bin)
    })
    .await?
}

pub struct Outcome {
    pub agent: String,
    pub text: String,
    pub ok: bool,
}

/// Push `binary` (which reports `version`) to one agent/node, then confirm it came back.
pub async fn update_one(
    home: &Home,
    agent: &str,
    binary: &Path,
    version: &str,
    force: bool,
    settle: Duration,
) -> Outcome {
    let r = async {
        let before = get_info(home, agent).await?;
        if version::cmp(version, &before.version) == std::cmp::Ordering::Equal {
            return Ok(format!("already on {version}"));
        }
        ensure!(before.can_update, "its binary can't be replaced by the user it runs as");
        let (sha256, size) = bb_core::store::sha256_file(binary)?;
        ensure!(size <= MAX_BINARY, "that file is {} MB; a release build of bb is about 20 MB (debug builds are too big to push)", size / 1_000_000);
        let req = UpdReq::Push { version: version.to_string(), sha256, size, force };
        let (note, restarting) = match call(home, agent, &req, Some(binary), Duration::from_secs(600)).await? {
            UpdResp::Ok { note, restarting } => (note.clone(), restarting || note.contains("restarting")),
            UpdResp::Err(e) => bail!("{e}"),
            _ => bail!("unexpected answer"),
        };
        if !restarting {
            return Ok(note);
        }
        // It restarts itself. It must come back on the new version, or we put the old one back.
        let deadline = std::time::Instant::now() + settle;
        loop {
            tokio::time::sleep(Duration::from_millis(700)).await;
            if let Ok(i) = get_info(home, agent).await {
                if i.version == version {
                    return Ok(format!("{} -> {version}, back up", before.version));
                }
            }
            if std::time::Instant::now() > deadline {
                break;
            }
        }
        let _ = call(home, agent, &UpdReq::Rollback, None, Duration::from_secs(30)).await;
        bail!("it didn't come back on {version}; asked it to go back to {}", before.version)
    }
    .await;
    match r {
        Ok(text) => Outcome {
            agent: agent.into(),
            text,
            ok: true,
        },
        Err(e) => Outcome {
            agent: agent.into(),
            text: format!("{e:#}"),
            ok: false,
        },
    }
}

pub async fn rollback_one(home: &Home, agent: &str) -> Result<String> {
    match call(
        home,
        agent,
        &UpdReq::Rollback,
        None,
        Duration::from_secs(60),
    )
    .await?
    {
        UpdResp::Ok { note, .. } => Ok(note),
        UpdResp::Err(e) => bail!("{e}"),
        _ => bail!("unexpected answer"),
    }
}

/// Ask a binary (the controller's own or a file) what it is.
pub fn binary_version(bin: &Path) -> Result<(String, String)> {
    selftest(bin)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn st(status: &str, to: &str, attempts: u32) -> Option<UpdateState> {
        Some(UpdateState {
            from: "0.1.0".into(),
            to: to.into(),
            at: 0,
            status: status.into(),
            attempts,
        })
    }
    #[test]
    fn a_crash_looping_new_version_is_rolled_back() {
        let mut s = st("restarting", "0.2.0", 0);
        for _ in 0..MAX_ATTEMPTS {
            assert_eq!(decide(&mut s, "0.2.0"), StartAction::Continue);
        }
        assert_eq!(decide(&mut s, "0.2.0"), StartAction::Rollback);
    }
    #[test]
    fn settled_or_unrelated_state_is_left_alone() {
        let mut s = st("ok", "0.2.0", 9);
        assert_eq!(decide(&mut s, "0.2.0"), StartAction::Continue);
        let mut s = st("restarting", "0.2.0", 9);
        assert_eq!(decide(&mut s, "0.1.0"), StartAction::Continue);
        assert_eq!(decide(&mut None, "0.1.0"), StartAction::Continue);
    }
}
