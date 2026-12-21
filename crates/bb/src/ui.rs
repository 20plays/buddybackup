//! `bb ui`: the controller as a local web page. It runs on this machine only (127.0.0.1) and
//! talks to your agents and nodes with the same enrolled-controller requests the CLI uses.
//! Every API call needs the random token printed at start (kept in the URL's #fragment, so it
//! never reaches logs or other sites), and the Host header must be local (no DNS rebinding).

use crate::home::Home;
use crate::net::{self, Req, Resp};
use crate::node::{OwnerReq, OwnerResp};
use crate::update;
use anyhow::{Context, Result};
use bb_core::ops::{Outcome, RestoreKind};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const INDEX: &str = include_str!("ui/index.html");
const MAX_BODY: usize = 64 * 1024;

pub async fn serve(home: Home, port: u16) -> Result<()> {
    home.ensure_local_controller()?;
    net::use_shared_endpoint();
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("port {port} is busy; try --port"))?;
    let port = listener.local_addr()?.port();
    // After an update this process restarts itself and keeps its key, so open pages keep working.
    let token = match std::env::var("BB_UI_TOKEN") {
        Ok(t) if t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit()) => t,
        _ => hex::encode(crate::home::random_token()?),
    };
    println!("Controller UI: http://127.0.0.1:{port}/#{token}");
    // So `bb open` (and the app-menu launcher) can find a page that is already running.
    let url_file = home.0.join("ui-url");
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&url_file)?;
        write!(f, "http://127.0.0.1:{port}/#{token}")?;
    }
    println!("Open that link in your browser. It only works on this machine. Ctrl-C to stop.");
    tokio::spawn(async {
        loop {
            let _ = update::latest_release().await;
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
    watch_for_update(home.0.clone(), port, token.clone());
    let home = Arc::new(home);
    let token = Arc::new(token);
    loop {
        let (sock, _) = listener.accept().await?;
        let (home, token) = (home.clone(), token.clone());
        tokio::spawn(async move {
            if let Err(e) = handle(sock, home, token, port).await {
                eprintln!("ui request failed: {e:#}");
            }
        });
    }
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, k: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    }
}

async fn read_request(sock: &mut TcpStream) -> Result<Request> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let end = loop {
        let n = tokio::time::timeout(Duration::from_secs(10), sock.read(&mut tmp)).await??;
        anyhow::ensure!(n > 0, "closed early");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        anyhow::ensure!(buf.len() < 16 * 1024, "headers too large");
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let (method, path) = (
        parts.next().unwrap_or("").to_string(),
        parts.next().unwrap_or("").to_string(),
    );
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| {
            l.split_once(':')
                .map(|(a, b)| (a.trim().to_string(), b.trim().to_string()))
        })
        .collect();
    let len: usize = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    anyhow::ensure!(len <= MAX_BODY, "body too large");
    let mut body = buf[end..].to_vec();
    while body.len() < len {
        let n = tokio::time::timeout(Duration::from_secs(10), sock.read(&mut tmp)).await??;
        anyhow::ensure!(n > 0, "closed early");
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(len);
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}

async fn respond(sock: &mut TcpStream, status: &str, ctype: &str, body: &[u8]) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self' 'unsafe-inline'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
        body.len()
    );
    sock.write_all(head.as_bytes()).await?;
    sock.write_all(body).await?;
    sock.shutdown().await.ok();
    Ok(())
}

fn human_size(b: u64) -> String {
    if b >= 1_000_000_000 {
        format!("{:.1} GB", b as f64 / 1e9)
    } else if b >= 1_000_000 {
        format!("{:.1} MB", b as f64 / 1e6)
    } else {
        format!("{} KB", (b / 1000).max(1))
    }
}

async fn handle(mut sock: TcpStream, home: Arc<Home>, token: Arc<String>, port: u16) -> Result<()> {
    let req = read_request(&mut sock).await?;
    let local = [format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    if !req
        .header("host")
        .is_some_and(|h| local.iter().any(|l| l == h))
    {
        return respond(&mut sock, "403 Forbidden", "text/plain", b"wrong host").await;
    }
    if req.method == "GET" && (req.path == "/" || req.path.starts_with("/#")) {
        return respond(
            &mut sock,
            "200 OK",
            "text/html; charset=utf-8",
            INDEX.as_bytes(),
        )
        .await;
    }
    if !req.path.starts_with("/api/") {
        return respond(&mut sock, "404 Not Found", "text/plain", b"not found").await;
    }
    if req.header("x-bb-token") != Some(token.as_str()) {
        return respond(
            &mut sock,
            "401 Unauthorized",
            "text/plain",
            b"missing or wrong token; use the link bb printed",
        )
        .await;
    }
    if let Some(o) = req.header("origin") {
        if !local.iter().any(|l| o == format!("http://{l}")) {
            return respond(&mut sock, "403 Forbidden", "text/plain", b"wrong origin").await;
        }
    }
    let out: Result<Value> = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/overview") => overview(&home).await,
        ("POST", "/api/do") => match serde_json::from_slice::<Action>(&req.body) {
            Ok(a) => act(&home, a).await,
            Err(e) => Err(anyhow::anyhow!("bad request: {e}")),
        },
        _ => Err(anyhow::anyhow!("no such call")),
    };
    let (status, body) = match out {
        Ok(v) => ("200 OK", v),
        Err(e) => ("200 OK", json!({"error": format!("{e:#}")})),
    };
    respond(
        &mut sock,
        status,
        "application/json",
        body.to_string().as_bytes(),
    )
    .await
}

/// When the installed program changes (this computer was updated), restart this page process
/// on the same port with the same key, so it serves the new version.
fn watch_for_update(home: PathBuf, port: u16, token: String) {
    let stamp = || {
        update::own_binary()
            .ok()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| (m.len(), m.modified().ok()))
    };
    let first = stamp();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            let now = stamp();
            if now.is_some() && now != first {
                // Let the new file finish being written.
                tokio::time::sleep(Duration::from_secs(3)).await;
                eprintln!("bb was updated; restarting the control page");
                let args: Vec<std::ffi::OsString> = vec![
                    "--home".into(),
                    home.clone().into(),
                    "ui".into(),
                    "--port".into(),
                    port.to_string().into(),
                ];
                let err = update::reexec(&args, &[("BB_UI_TOKEN", token.as_str())]);
                eprintln!("couldn't restart the control page: {err}");
                return;
            }
        }
    });
}

/// Plugins whose data is only ever restored into a folder (their live file is open in a desktop app).
fn extract_only_plugins() -> Vec<String> {
    bb_core::builtin_plugin_names()
        .iter()
        .filter(|n| bb_core::Manifest::load(n).is_ok_and(|m| m.restore.extract_only))
        .map(|n| n.to_string())
        .collect()
}

/// Everything the page shows, gathered from every enrolled machine (all at once).
async fn overview(home: &Arc<Home>) -> Result<Value> {
    let _ = home.ensure_local_controller();
    let mut set = tokio::task::JoinSet::new();
    for (i, a) in home.agents().into_iter().enumerate() {
        let home = home.clone();
        set.spawn(async move { (i, machine_view(&home, a).await) });
    }
    let mut machines: Vec<(usize, Value)> = vec![];
    while let Some(r) = set.join_next().await {
        let (i, v) = r?;
        machines.push((i, v?));
    }
    machines.sort_by_key(|(i, _)| *i);
    let machines: Vec<Value> = machines.into_iter().map(|(_, v)| v).collect();
    let onboarding = std::fs::read(home.0.join("onboarding.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or_else(|| json!({}));
    Ok(json!({
        "controller": {"version": crate::version::current(), "latest": update::latest_known(), "target": crate::version::target()},
        "machines": machines,
        "plugins": bb_core::builtin_plugin_names(),
        "extract_only": extract_only_plugins(),
        "home_dir": std::env::var("HOME").unwrap_or_default(),
        "onboarding": onboarding,
        "install_url": install_url(),
        "has_agent": home.config().ok().and_then(|c| c.agent).is_some(),
    }))
}

fn install_url() -> String {
    std::env::var("BB_INSTALL_URL").unwrap_or_else(|_| {
        "https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh".into()
    })
}

/// One machine's part of the overview.
async fn machine_view(home: &Home, a: crate::home::AgentRef) -> Result<Value> {
    {
        let info = update::get_info(home, &a.name).await;
        let me = home
            .secret_key()
            .map(|k| k.public().to_string())
            .unwrap_or_default();
        let mut m = json!({"name": a.name, "id": a.id, "addr": a.addr, "local": a.id == me});
        match info {
            Err(e) => m["error"] = json!(format!("{e:#}")),
            Ok(i) => {
                let has = |r: &str| i.roles.iter().any(|x| x == r);
                m["info"] = serde_json::to_value(&i)?;
                let newest = match update::latest_known() {
                    Some(l)
                        if crate::version::cmp(&l, crate::version::current())
                            == std::cmp::Ordering::Greater =>
                    {
                        l
                    }
                    _ => crate::version::current().to_string(),
                };
                m["relation"] = json!(match crate::version::cmp(&i.version, &newest) {
                    std::cmp::Ordering::Less => "behind",
                    std::cmp::Ordering::Greater => "ahead",
                    _ => "current",
                });
                if has("agent") {
                    match net::ask(home, &a.name, Req::Status, Duration::from_secs(60)).await {
                        Ok(r) => m["agent"] = serde_json::to_value(&r)?,
                        Err(e) => m["agent_error"] = json!(format!("{e:#}")),
                    }
                }
                if has("node") {
                    match net::ask_node(home, &a.name, OwnerReq::Status, None).await {
                        Ok(OwnerResp::Status(s)) => m["node"] = serde_json::to_value(&s)?,
                        Ok(OwnerResp::Err(e)) => m["node_error"] = json!(e),
                        Ok(_) => {}
                        Err(e) => m["node_error"] = json!(format!("{e:#}")),
                    }
                }
            }
        }
        Ok(m)
    }
}

#[derive(Deserialize)]
struct Action {
    machine: Option<String>,
    op: String,
    item: Option<String>,
    path: Option<String>,
    #[serde(default)]
    force: bool,
    // enroll
    ticket: Option<String>,
    name: Option<String>,
    addr: Option<String>,
    // add-item
    plugin: Option<String>,
    target: Option<String>,
    every: Option<String>,
    #[serde(default)]
    watch: bool,
    paths: Option<Vec<String>>,
    repos: Option<String>,
    /// The app runs in this Docker container.
    docker: Option<String>,
    // restore
    to: Option<String>,
    /// The machine that runs the node, when it isn't the one that runs the item.
    node: Option<String>,
    // edit
    watch_set: Option<bool>,
    arg: Option<String>,
    which: Option<String>,
    // edit-item (file sets)
    exclude: Option<Vec<String>>,
    max_mb: Option<String>,
    priority: Option<u8>,
    // settings
    auto_update: Option<bool>,
    alert_url: Option<String>,
    quota_gb: Option<f64>,
    copies: Option<usize>,
    #[serde(default)]
    admins: Option<Vec<String>>,
    #[serde(default)]
    github_account: Option<String>,
    /// Only sent when typed; never sent back to the page.
    #[serde(default)]
    github_token: Option<String>,
}

async fn act(home: &Home, a: Action) -> Result<Value> {
    let need_m = || a.machine.clone().context("which machine?");
    let need_i = || a.item.clone().context("which item?");
    let long = Duration::from_secs(30 * 60);
    let text = match a.op.as_str() {
        "backup" => {
            match net::ask(home, &need_m()?, Req::Backup { item: need_i()? }, long).await? {
                Resp::Backup(r) => match r.outcome {
                    Outcome::Unchanged => {
                        "Nothing changed since the last backup; nothing was sent.".to_string()
                    }
                    Outcome::Held => {
                        format!("Paused for your decision: {}", r.held.unwrap_or_default())
                    }
                    Outcome::BackedUp => format!(
                        "Backed up {} files, {} encrypted.",
                        r.files,
                        human_size(r.size)
                    ),
                },
                Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        "verify" => match net::ask(
            home,
            &need_m()?,
            Req::Restore {
                item: need_i()?,
                kind: RestoreKind::Verify,
                which: net::Which::Current,
            },
            long,
        )
        .await?
        {
            Resp::Restore(r) => format!(
                "Verified: {} files, {} databases passed their integrity check.",
                r.files, r.sqlite_checked
            ),
            Resp::Err(e) => anyhow::bail!("{e}"),
            _ => anyhow::bail!("unexpected answer"),
        },
        // What the latest backup holds: "<bytes>\t<path>" per line, for the page to show as a tree.
        "contents" => match net::ask(
            home,
            &need_m()?,
            Req::Restore {
                item: need_i()?,
                kind: RestoreKind::List,
                which: net::Which::Current,
            },
            long,
        )
        .await?
        {
            Resp::Restore(r) => r
                .listing
                .iter()
                .map(|(p, n)| format!("{n}\t{p}"))
                .collect::<Vec<_>>()
                .join("\n"),
            Resp::Err(e) => anyhow::bail!("{e}"),
            _ => anyhow::bail!("unexpected answer"),
        },
        "confirm-held" => match net::ask(
            home,
            &need_m()?,
            Req::Files {
                item: need_i()?,
                op: net::FilesOp::Confirm,
            },
            Duration::from_secs(60),
        )
        .await?
        {
            Resp::Text(t) => t,
            Resp::Err(e) => anyhow::bail!("{e}"),
            _ => anyhow::bail!("unexpected answer"),
        },
        "pin" | "pin-replace" | "unpin" | "delete" | "undelete" => {
            let item = need_i()?;
            let req = match a.op.as_str() {
                "pin" => OwnerReq::Pin {
                    item,
                    replace: false,
                },
                "pin-replace" => OwnerReq::Pin {
                    item,
                    replace: true,
                },
                "unpin" => OwnerReq::Unpin { item },
                "delete" => OwnerReq::Delete { item },
                _ => OwnerReq::Undelete { item },
            };
            let nm = a
                .node
                .clone()
                .filter(|n| !n.is_empty())
                .map(Ok)
                .unwrap_or_else(need_m)?;
            let note = match net::ask_node(home, &nm, req, None).await? {
                OwnerResp::Ok { note } => note,
                OwnerResp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            };
            match a.op.as_str() {
                // Also stop backing it up there (or the next backup would bring it straight
                // back); it stays listed for the undo window.
                "delete" => match net::ask(home, &need_m()?, Req::Remove { item: need_i()? }, Duration::from_secs(60)).await? {
                    Resp::Err(e) => anyhow::bail!("friends will remove it, but stopping it on {} failed: {e}", need_m()?),
                    _ => "It's no longer backed up, and friends delete their copies in 6 hours. You can undo until then.".into(),
                },
                // ...and the undo backs it up again.
                "undelete" => match net::ask(home, &need_m()?, Req::Resume { item: need_i()? }, Duration::from_secs(60)).await? {
                    Resp::Err(e) => format!("Friends keep their copies, but it isn't backed up again yet: {e}"),
                    _ => "Kept. It's protected again.".into(),
                },
                "pin" | "pin-replace" => "Safety copy frozen.".into(),
                "unpin" => "Safety copy removed.".into(),
                _ => note,
            }
        }
        "edit" => {
            let every = match a.every.as_deref().map(str::trim) {
                None => None,
                Some("") => Some(None),
                Some(e) => Some(crate::parse_every(e)?),
            };
            match net::ask(
                home,
                &need_m()?,
                Req::Edit {
                    item: need_i()?,
                    every_secs: every,
                    watch: a.watch_set,
                    change: Default::default(),
                },
                Duration::from_secs(60),
            )
            .await?
            {
                Resp::Text(t) => t,
                Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        // Where an item's data is (folder, container, git mode) or, for a file set, what is in it.
        "edit-item" => {
            let blank = |s: &Option<String>| {
                s.as_deref()
                    .map(str::trim)
                    .map(|t| (!t.is_empty()).then(|| t.to_string()))
            };
            let change = net::ItemChange {
                data_dir: blank(&a.path).map(|d| d.map(std::path::PathBuf::from)),
                target: blank(&a.target),
                repos: a.repos.clone().filter(|r| !r.is_empty()),
                paths: a.paths.clone(),
                exclude: a.exclude.clone(),
                max_file_mb: match blank(&a.max_mb) {
                    None => None,
                    Some(None) => Some(None),
                    Some(Some(m)) => Some(Some(
                        m.parse()
                            .ok()
                            .filter(|&n: &u64| n >= 1)
                            .context("the size limit should be a number of MB")?,
                    )),
                },
                priority: a.priority,
                github_account: a.github_account.clone().filter(|x| !x.trim().is_empty()),
                github_token: a.github_token.clone(),
            };
            match net::ask(
                home,
                &need_m()?,
                Req::Edit {
                    item: need_i()?,
                    every_secs: None,
                    watch: None,
                    change,
                },
                Duration::from_secs(60),
            )
            .await?
            {
                // A computer before 0.3 ignores the changes and only says it saved the schedule.
                Resp::Text(t) if t.contains("Saved the changes") => t,
                Resp::Text(_) => anyhow::bail!(
                    "{} runs a version before 0.3, which can't change this. Update it first (Computers, Update), then try again",
                    need_m()?
                ),
                Resp::Err(e) => anyhow::bail!(
                    "{e} (a computer on a version before 0.3 can't change this; update it first)"
                ),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        "settings" | "settings-all" => {
            let p = update::SettingsPatch {
                auto_update: a.auto_update,
                alert_url: a
                    .alert_url
                    .clone()
                    .map(|u| Some(u.trim().to_string()).filter(|u| !u.is_empty())),
                quota_bytes: a.quota_gb.map(|g| (g * 1e9) as u64),
                copies: a.copies,
            };
            if a.op == "settings" {
                update::set_settings(home, &need_m()?, p).await?
            } else {
                // Updates and alerts are set the same on every computer you own.
                let mut lines = vec![];
                for m in home.agents() {
                    lines.push(match update::set_settings(home, &m.name, p.clone()).await {
                        Ok(t) => format!("{}: {t}", m.name),
                        Err(e) => format!("{}: not changed ({e:#})", m.name),
                    });
                }
                lines.join("\n")
            }
        }
        "test-alert" => {
            let url = a
                .alert_url
                .clone()
                .filter(|u| !u.trim().is_empty())
                .context("type the alert address first")?;
            tokio::task::spawn_blocking(move || {
                crate::alerts::send(url.trim(), "Buddybackup test alert", "If you can read this, alerts work. You'll hear from Buddybackup here when a backup keeps failing, is paused for your decision, or a friend's server is out of reach.", false)
            })
            .await??;
            "Sent. Check that it arrived.".into()
        }
        "remove-friend" => {
            let name = a
                .name
                .clone()
                .filter(|n| !n.is_empty())
                .context("which friend?")?;
            match net::ask_node(home, &need_m()?, OwnerReq::Remove { name }, None).await? {
                OwnerResp::Ok { note } => note,
                OwnerResp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        "leave-group" | "group-settings" => {
            let req = if a.op == "leave-group" {
                OwnerReq::Leave
            } else {
                OwnerReq::GroupSettings {
                    policy: a.arg.clone().context("who may invite?")?,
                    admins: a.admins.clone().unwrap_or_default(),
                }
            };
            match net::ask_node(home, &need_m()?, req, None).await? {
                OwnerResp::Ok { note } => note,
                OwnerResp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        // The name this app uses for one of your computers (only here; nothing else changes).
        "rename-machine" => {
            let old = need_m()?;
            let new = a
                .name
                .clone()
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .context("type the new name")?;
            anyhow::ensure!(
                new.len() <= 40
                    && new
                        .chars()
                        .all(|c| c.is_alphanumeric() || " -_.".contains(c)),
                "use letters, numbers, spaces, - _ or . (up to 40)"
            );
            home.locked(|| {
                let mut v = home.agents();
                anyhow::ensure!(
                    !v.iter().any(|x| x.name == new),
                    "another computer is already called {new}"
                );
                let m = v
                    .iter_mut()
                    .find(|x| x.name == old)
                    .context("no such computer")?;
                m.name = new.clone();
                home.save_agents(&v)
            })?;
            let path = home.0.join("onboarding.json");
            if let Some(mut cur) = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            {
                if cur["server"] == json!(old) {
                    cur["server"] = json!(new);
                    crate::home::write_private(&path, &serde_json::to_string(&cur)?)?;
                }
            }
            format!("{old} is now called {new}.")
        }
        "remove" => match net::ask(
            home,
            &need_m()?,
            Req::Remove { item: need_i()? },
            Duration::from_secs(60),
        )
        .await?
        {
            Resp::Text(t) => t,
            Resp::Err(e) => anyhow::bail!("{e}"),
            _ => anyhow::bail!("unexpected answer"),
        },
        "files" => {
            let arg = a.arg.clone().unwrap_or_default();
            let op = match a.which.as_deref() {
                Some("allow") => net::FilesOp::Allow(arg),
                Some("never") => net::FilesOp::Never(arg),
                Some("limit") => {
                    net::FilesOp::Limit(arg.trim().parse().context("give a number of MB")?)
                }
                _ => net::FilesOp::Preview,
            };
            match net::ask(
                home,
                &need_m()?,
                Req::Files {
                    item: need_i()?,
                    op,
                },
                Duration::from_secs(120),
            )
            .await?
            {
                Resp::Text(t) => t,
                Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        "join" => {
            let (inv, name) = (
                a.ticket.clone().context("paste the invite")?,
                a.name.clone().context("what's your name in their group?")?,
            );
            let req = OwnerReq::Join {
                invite: inv.trim().to_string(),
                name: name.trim().to_string(),
                addr: a.addr.clone(),
            };
            match net::ask_node(home, &need_m()?, req, None).await? {
                OwnerResp::Ok { note } => note,
                OwnerResp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        "update" | "check" | "update-all" => {
            // With no file given, updates come from the newest GitHub release; with a file, from that file.
            let manual: Option<PathBuf> = a
                .path
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .map(|p| PathBuf::from(p.trim()));
            let manual_info = match &manual {
                Some(p) => {
                    let b2 = p.clone();
                    Some(
                        tokio::task::spawn_blocking(move || update::binary_version(&b2))
                            .await?
                            .context("that file isn't a working bb binary")?,
                    )
                }
                None => None,
            };
            let release = if manual.is_none() {
                Some(update::latest_release().await?)
            } else {
                None
            };
            let names: Vec<String> =
                if a.op == "update-all" || (a.op == "check" && a.machine.is_none()) {
                    home.agents().into_iter().map(|x| x.name).collect()
                } else {
                    vec![need_m()?]
                };
            let mut lines = vec![];
            let mut plan: Vec<(String, bool, String, PathBuf, String)> = vec![];
            for n in names {
                let info = match update::get_info(home, &n).await {
                    Ok(i) => i,
                    Err(e) => {
                        lines.push(format!("{n}: skipped ({e:#})"));
                        continue;
                    }
                };
                let is_node = info.roles.iter().any(|r| r == "node");
                let (bin, ver) = if let (Some(p), Some((v, t))) = (&manual, &manual_info) {
                    if &info.target != t {
                        lines.push(format!(
                            "{n}: skipped (it is {}, this binary is {t})",
                            info.target
                        ));
                        continue;
                    }
                    (p.clone(), v.clone())
                } else {
                    let (ver, tag) = release.clone().unwrap();
                    if crate::version::cmp(&info.version, &ver) != std::cmp::Ordering::Less {
                        lines.push(format!("{n}: up to date ({})", info.version));
                        continue;
                    }
                    if !info.target.ends_with("linux-musl")
                        && std::env::var_os("BB_UPDATE_ANY_TARGET").is_none()
                    {
                        lines.push(format!("{n}: skipped (it was built on this machine, not installed from a release; update it by hand)"));
                        continue;
                    }
                    if a.op == "check" {
                        lines.push(format!("{n}: would go {} -> {ver}", info.version));
                        continue;
                    }
                    let arch = info
                        .target
                        .split('-')
                        .next()
                        .unwrap_or("x86_64")
                        .to_string();
                    match update::fetch_release_binary(home, &tag, &arch).await {
                        Ok(b) => (b, ver),
                        Err(e) => {
                            lines.push(format!("{n}: skipped ({e:#})"));
                            continue;
                        }
                    }
                };
                plan.push((n, is_node, info.version, bin, ver));
            }
            plan.sort_by_key(|p| p.1); // agents first, nodes last
            for (n, _, cur, bin, ver) in plan {
                if a.op == "check" {
                    // Only a file given by hand reaches here when checking.
                    lines.push(
                        if crate::version::cmp(&cur, &ver) == std::cmp::Ordering::Equal {
                            format!("{n}: up to date")
                        } else {
                            format!("{n}: would go {cur} -> {ver}")
                        },
                    );
                    continue;
                }
                let o = update::update_one(home, &n, &bin, &ver, a.force, Duration::from_secs(90))
                    .await;
                lines.push(format!(
                    "{n}: {}{}",
                    if o.ok { "" } else { "FAILED: " },
                    o.text
                ));
                if !o.ok {
                    lines.push("Stopped; the rest were not touched.".into());
                    break;
                }
            }
            if lines.is_empty() {
                lines.push("Everything is up to date.".into());
            }
            lines.join("\n")
        }
        "rollback" => update::rollback_one(home, &need_m()?).await?,
        "enroll" => {
            let (t, n) = (
                a.ticket.clone().context("paste the ticket")?,
                a.name.clone().context("give it a name")?,
            );
            net::enroll(home, &t, &n, a.addr.clone().filter(|x| !x.is_empty())).await?;
            format!("Enrolled `{n}`.")
        }
        "detect" => {
            // Ask every computer that runs an agent whether the app is there.
            let plugin = a.plugin.clone().context("which app?")?;
            let only = a.machine.clone();
            let mut out = vec![];
            for m in home.agents() {
                if only.as_ref().is_some_and(|o| o != &m.name) {
                    continue;
                }
                let r = net::ask(
                    home,
                    &m.name,
                    Req::Detect {
                        plugin: plugin.clone(),
                    },
                    Duration::from_secs(20),
                )
                .await;
                out.push(match r {
                    Ok(Resp::Found(f)) => json!({"machine": m.name, "found": f}),
                    Ok(Resp::Err(e)) => json!({"machine": m.name, "error": e}),
                    Ok(_) => json!({"machine": m.name, "found": []}),
                    // Computers that only store backups for friends have no agent: nothing to look at.
                    // (A storage-only server doesn't even speak the agent protocol.)
                    Err(e)
                        if ["runs no agent", "support any known protocol"]
                            .iter()
                            .any(|x| format!("{e:#}").contains(x)) =>
                    {
                        continue
                    }
                    Err(e) => json!({"machine": m.name, "error": format!("{e:#}")}),
                });
            }
            serde_json::to_string(&out)?
        }
        "onboarding" => {
            // Remembers what the person told the first-run guide (small, private).
            let path = home.0.join("onboarding.json");
            let mut cur: Value = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_else(|| json!({}));
            let add: Value = serde_json::from_str(a.arg.as_deref().unwrap_or("{}"))
                .context("bad onboarding data")?;
            if let (Some(c), Some(n)) = (cur.as_object_mut(), add.as_object()) {
                for (k, v) in n {
                    c.insert(k.clone(), v.clone());
                }
            }
            crate::home::write_private(&path, &serde_json::to_string(&cur)?)?;
            String::new()
        }
        "pair" => {
            // Connect this desktop to the server whose code was pasted: an agent here that sends
            // backups to the server's node, and this controller allowed to manage it.
            let p = net::parse_pair_code(
                a.ticket
                    .as_deref()
                    .context("paste the code your server printed")?,
            )?;
            // Already connected: allowed only to the same keys (a server rebuilt from your
            // 24 words, or the same server after its records were lost).
            let existing = home.config()?.agent;
            if let Some(ag) = &existing {
                anyhow::ensure!(ag.recipient.trim() == p.k.trim(), "this computer is connected to a different server (one with other keys). Codes from a server rebuilt with your 24 words work here");
                // Still connected and the server still knows us: nothing to fix.
                let sid = net::ticket_issuer(&p.a)?;
                if let Some(s) = home.agents().into_iter().find(|x| x.id == sid) {
                    if matches!(
                        net::ask_node(home, &s.name, OwnerReq::Status, None).await,
                        Ok(OwnerResp::Status(_))
                    ) {
                        anyhow::bail!("this computer is already connected to that server");
                    }
                }
            }
            let me = std::env::current_exe()?;
            let sh = |args: Vec<String>| -> Result<()> {
                let o = std::process::Command::new(&me)
                    .arg("--home")
                    .arg(&home.0)
                    .args(&args)
                    .output()?;
                anyhow::ensure!(
                    o.status.success(),
                    "{}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                Ok(())
            };
            if existing.is_none() {
                sh(vec![
                    "agent".into(),
                    "init".into(),
                    "--store".into(),
                    home.0.join("unused").to_string_lossy().into(),
                    "--recipient".into(),
                    p.k.clone(),
                ])?;
            }
            let mut link = vec!["agent".into(), "link-node".into(), p.a.clone()];
            if let Some(ad) = p.addr.clone().filter(|x| !x.is_empty()) {
                link.extend(["--addr".into(), ad]);
            }
            let linked = sh(link);
            if let Err(e) = linked {
                // Leave this computer as it was, so the person can try again with a fresh code.
                if existing.is_none() {
                    home.edit_config(|cfg| {
                        cfg.agent = None;
                        cfg.roles.retain(|r| r != "agent");
                        Ok(())
                    })?;
                }
                return Err(e.context("couldn't reach your server. Is it on and connected to the internet? Codes also expire after 24 hours; run the install command on the server again for a new one"));
            }
            // Forget an earlier record of this same server (rebuilt with the same keys).
            let sid = net::ticket_issuer(&p.c)?;
            home.locked(|| {
                let mut ags = home.agents();
                ags.retain(|x| x.id != sid);
                home.save_agents(&ags)
            })?;
            let mut name: String =
                p.n.chars()
                    .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
            if name.is_empty()
                || name == "this computer"
                || home.agents().iter().any(|x| x.name == name)
            {
                name = format!("{name}-server");
            }
            net::enroll(home, &p.c, &name, p.addr.clone().filter(|x| !x.is_empty())).await?;
            let path = home.0.join("onboarding.json");
            let mut cur: Value = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_else(|| json!({}));
            cur["phrase_pending"] = json!(true);
            cur["server"] = json!(name);
            crate::home::write_private(&path, &serde_json::to_string(&cur)?)?;
            for _ in 0..40 {
                if home.0.join("local-addr").exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            home.ensure_local_controller()?;
            name
        }
        "get-phrase" => match net::ask_node(home, &need_m()?, OwnerReq::Phrase, None).await? {
            OwnerResp::Ok { note } => note,
            OwnerResp::Err(e) => anyhow::bail!("{e}"),
            _ => anyhow::bail!("unexpected answer"),
        },
        "phrase-saved" => {
            if let Some(m) = a.machine.clone() {
                let _ = net::ask_node(home, &m, OwnerReq::PhraseDone, None).await;
            }
            let path = home.0.join("onboarding.json");
            let mut cur: Value = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_else(|| json!({}));
            cur["phrase_pending"] = json!(false);
            crate::home::write_private(&path, &serde_json::to_string(&cur)?)?;
            String::new()
        }
        "machine-command" => {
            // A ready-to-paste command for a container or server: key + one-time code for our storage.
            let key = match a.arg.as_deref().map(str::trim).filter(|k| !k.is_empty()) {
                Some(k) => k.to_string(),
                None => home.config()?.agent.map(|x| x.recipient).context("paste your public key (the age1pq1… line from `bb keygen`, or shown when you made your keys)")?,
            };
            bb_core::crypto::parse_recipient(&key)
                .context("that doesn't look like a public key (it starts with age1pq1)")?;
            let code = match net::ask_node(home, &need_m()?, OwnerReq::MachineTicket, None).await? {
                OwnerResp::Ok { note } => note,
                OwnerResp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            };
            format!(
                "curl -fsSL {} | sh -s -- connect --key {key} --node {code}",
                install_url()
            )
        }
        "machine-joined" => {
            // The page waits on this after showing a container's command: once that machine has
            // connected to the server, add it here under its own host name.
            let code = a.arg.clone().context("which command?")?;
            let note = match net::ask_node(
                home,
                &need_m()?,
                OwnerReq::Joined {
                    code: code.trim().to_string(),
                },
                None,
            )
            .await
            {
                Ok(OwnerResp::Ok { note }) => note,
                // A server from before this existed: the person pastes the printed code instead.
                Ok(_) | Err(_) => "old".to_string(),
            };
            if note == "old" {
                json!({ "old": true }).to_string()
            } else if note.is_empty() {
                json!({}).to_string()
            } else {
                let j: Value = serde_json::from_str(&note)?;
                let ticket = j["ticket"].as_str().context("unexpected answer")?;
                let name = free_agent_name(home, j["name"].as_str().unwrap_or(""));
                net::enroll(
                    home,
                    ticket,
                    &name,
                    a.addr.clone().filter(|x| !x.is_empty()),
                )
                .await?;
                json!({ "name": name }).to_string()
            }
        }
        "invite" | "recovery-ticket" => {
            let req = if a.op == "invite" {
                OwnerReq::Invite
            } else {
                OwnerReq::RecoveryTicket
            };
            match net::ask_node(home, &need_m()?, req, None).await? {
                OwnerResp::Ok { note } => note,
                OwnerResp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        "add-item" => {
            let every_secs = match a.every.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
                Some(e) => crate::parse_every(e)?,
                None => None,
            };
            let item = net::NewItem {
                name: a.name.clone().context("give it a name")?,
                plugin: a.plugin.clone().context("which plugin?")?,
                data_dir: a
                    .path
                    .clone()
                    .filter(|p| !p.trim().is_empty())
                    .map(PathBuf::from),
                target: a.target.clone().filter(|t| !t.trim().is_empty()),
                every_secs,
                watch: a.watch,
                paths: a.paths.clone(),
                repos: a.repos.clone().filter(|r| !r.is_empty()),
                docker: a.docker.clone().filter(|d| !d.is_empty()),
                github_account: a.github_account.clone(),
                github_token: a.github_token.clone().filter(|t| !t.trim().is_empty()),
            };
            match net::ask(
                home,
                &need_m()?,
                Req::AddItem(item),
                Duration::from_secs(60),
            )
            .await?
            {
                Resp::Text(t) => t,
                Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        "restore" => {
            let kind = match a.to.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                Some(t) => RestoreKind::Extract(PathBuf::from(t)),
                None => RestoreKind::InPlace,
            };
            let which = match a.which.as_deref() {
                Some("pinned") => net::Which::Pinned,
                Some("deleted") => net::Which::Deleted,
                _ => net::Which::Current,
            };
            match net::ask(
                home,
                &need_m()?,
                Req::Restore {
                    item: need_i()?,
                    kind,
                    which,
                },
                long,
            )
            .await?
            {
                Resp::Restore(r) => {
                    let mut t = match &r.kind {
                        RestoreKind::Extract(p) => {
                            format!("Saved {} files into {}.", r.files, p.display())
                        }
                        _ => format!("Restored {} files.", r.files),
                    };
                    if let Some(p) = r.aside {
                        t.push_str(&format!(
                            " Previous data moved aside to {} (delete it once you're happy).",
                            p.display()
                        ));
                    }
                    for w in r.warnings {
                        t.push_str(&format!("\n{w}"));
                    }
                    t
                }
                Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer"),
            }
        }
        other => anyhow::bail!("unknown action `{other}`"),
    };
    Ok(json!({"ok": true, "text": text}))
}

/// A name for a newly added computer from its host name, not used by any computer here yet.
fn free_agent_name(home: &Home, host: &str) -> String {
    let mut base: String = host
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    base = base.trim_matches('-').chars().take(32).collect();
    if base.is_empty() || base == "localhost" {
        base = "server".into();
    }
    let taken: std::collections::HashSet<String> =
        home.agents().into_iter().map(|a| a.name).collect();
    if !taken.contains(&base) {
        return base;
    }
    (2..)
        .map(|i| format!("{base}-{i}"))
        .find(|n| !taken.contains(n))
        .unwrap()
}
