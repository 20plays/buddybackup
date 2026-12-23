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

/// `bb api`: the same operations for the desktop app, which starts this as its own child and
/// talks over stdin/stdout, one JSON object per line. Nothing listens on the network.
///   -> {"id": 1, "overview": true}          -> {"id": 2, "do": {"op": "backup", ...}}
///   <- {"id": 1, "result": {...}}           <- {"id": 2, "error": "..."}
///   <- {"event": "updated"}  (this program was replaced; the app starts the new one)
pub async fn serve_api(home: Home) -> Result<()> {
    use tokio::io::AsyncBufReadExt;
    home.ensure_local_controller()?;
    net::use_shared_endpoint();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    tokio::spawn(async {
        loop {
            let _ = update::latest_release().await;
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
    let stamp = || {
        update::own_binary()
            .ok()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| (m.len(), m.modified().ok()))
    };
    // Operations under way. They always finish, also when the window is closed or this program
    // is replaced meanwhile: taking over a computer or updating the others can't stop halfway.
    let doing = Arc::new(tokio::sync::RwLock::new(()));
    let (first, up, idle) = (stamp(), tx.clone(), doing.clone());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            let now = stamp();
            if now.is_some() && now != first {
                tokio::time::sleep(Duration::from_secs(3)).await;
                let _all_done = idle.write().await;
                let _ = up.send(json!({"event": "updated"}));
                return;
            }
        }
    });
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        // Null: that was the last answer.
        while let Some(v) = rx.recv().await.filter(|v| !v.is_null()) {
            let line = v.to_string() + "\n";
            if out.write_all(line.as_bytes()).await.is_err() || out.flush().await.is_err() {
                return;
            }
        }
    });
    let home = Arc::new(home);
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    // The app closing its end is how this stops.
    while let Some(line) = lines.next_line().await? {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (home, tx) = (home.clone(), tx.clone());
        let busy = if v["do"].is_object() {
            Some(doing.clone().read_owned().await)
        } else {
            None
        };
        tokio::spawn(async move {
            let _busy = busy;
            let id = v["id"].clone();
            let r = if v["do"].is_object() {
                match serde_json::from_value::<Action>(v["do"].clone()) {
                    Ok(a) => act(&home, a).await,
                    Err(e) => Err(anyhow::anyhow!("bad request: {e}")),
                }
            } else {
                overview(&home).await
            };
            let _ = tx.send(match r {
                Ok(v) => json!({"id": id, "result": v}),
                Err(e) => json!({"id": id, "error": format!("{e:#}")}),
            });
        });
    }
    let _all_done = doing.write().await;
    let _ = tx.send(Value::Null);
    let _ = writer.await;
    Ok(())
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

pub(crate) fn human_size(b: u64) -> String {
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

/// What was last learned about each computer (and, under `fleet`, the owner's devices), so the
/// app has something to show at once and one computer that is off never holds up the rest.
#[derive(Default)]
struct Views {
    /// By machine ID: what it said, which refresh said it, and when.
    seen: std::collections::HashMap<String, (Value, u64, u64)>,
    /// Refreshes on their way.
    asking: std::collections::HashMap<String, u64>,
    seq: u64,
    /// The last thing the owner did: anything asked before it may be out of date.
    acted: u64,
}
static VIEWS: std::sync::LazyLock<std::sync::Mutex<Views>> =
    std::sync::LazyLock::new(Default::default);
/// How long an answer is waited for before the last known one is shown instead.
const PATIENCE: Duration = Duration::from_secs(4);

/// Start learning about `id` again unless that is already under way. Returns which refresh to
/// wait for.
fn refresh<F>(id: &str, ask: impl FnOnce() -> F) -> u64
where
    F: std::future::Future<Output = Value> + Send + 'static,
{
    let mut v = VIEWS.lock().unwrap();
    if let Some(&s) = v.asking.get(id) {
        if s > v.acted {
            return s;
        }
    }
    v.seq += 1;
    let seq = v.seq;
    v.asking.insert(id.to_string(), seq);
    let (id, fut) = (id.to_string(), ask());
    tokio::spawn(async move {
        let value = fut.await;
        let mut v = VIEWS.lock().unwrap();
        if v.asking.get(&id) == Some(&seq) {
            v.asking.remove(&id);
        }
        if v.seen.get(&id).is_none_or(|(_, s, _)| *s < seq) {
            v.seen.insert(id, (value, seq, crate::home::now()));
        }
    });
    seq
}

/// Everything the app shows. Every computer is asked at the same time; whatever hasn't answered
/// in a few seconds is shown as last known (`checking`), and is there on the next call.
async fn overview(home: &Arc<Home>) -> Result<Value> {
    let _ = home.ensure_local_controller();
    let mut waiting: Vec<(String, u64)> = vec![];
    let ask = |waiting: &mut Vec<(String, u64)>, a: &crate::home::AgentRef| {
        let (h, a2) = (home.clone(), a.clone());
        let seq = refresh(&a.id, move || async move {
            machine_view(&h, a2)
                .await
                .unwrap_or_else(|e| json!({"error": format!("{e:#}")}))
        });
        waiting.push((a.id.clone(), seq));
    };
    let known = home.agents();
    for a in &known {
        ask(&mut waiting, a);
    }
    // The owner's other devices and computers, as the server knows them.
    let server = server_name(home);
    if let Some(s) = server.clone() {
        let h = home.clone();
        let seq = refresh("fleet", move || async move {
            match crate::fleet::sync(&h, &s).await {
                Ok((f, _)) => json!({ "fleet": f }),
                Err(e) => json!({"error": format!("{e:#}")}),
            }
        });
        waiting.push(("fleet".into(), seq));
    }
    let until = tokio::time::Instant::now() + PATIENCE;
    let mut added = false;
    loop {
        let done = {
            let v = VIEWS.lock().unwrap();
            waiting
                .iter()
                .all(|(id, seq)| v.seen.get(id).is_some_and(|(_, s, _)| s >= seq))
        };
        if done && !added {
            // The server may just have told us about computers we didn't know.
            added = true;
            for a in home.agents() {
                if !known.iter().any(|k| k.id == a.id) {
                    ask(&mut waiting, &a);
                }
            }
            continue;
        }
        if done || tokio::time::Instant::now() >= until {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let now = crate::home::now();
    let me = home
        .secret_key()
        .map(|k| k.public().to_string())
        .unwrap_or_default();
    let (machines, fleet) = {
        let v = VIEWS.lock().unwrap();
        let fresh = |id: &str| {
            let want = waiting.iter().find(|(w, _)| w == id).map(|(_, s)| *s);
            want.is_some_and(|w| v.seen.get(id).is_some_and(|(_, s, _)| *s >= w))
        };
        let machines: Vec<Value> = home
            .agents()
            .into_iter()
            .map(|a| {
                let mut m = match v.seen.get(&a.id) {
                    Some((x, _, at)) => {
                        let mut m = x.clone();
                        m["checked_secs"] = json!(now.saturating_sub(*at));
                        m
                    }
                    None => json!({}),
                };
                m["name"] = json!(a.name);
                m["id"] = json!(a.id);
                m["addr"] = json!(a.addr);
                m["local"] = json!(a.id == me);
                m["checking"] = json!(!fresh(&a.id));
                m
            })
            .collect();
        (machines, v.seen.get("fleet").map(|(x, _, _)| x.clone()))
    };
    let mut fleet = fleet.unwrap_or(Value::Null);
    let not_replacing = fleet
        .pointer_mut("/fleet/replaceable")
        .map_or(0, |l| offer_replaceable(home, &machines, l));
    let safety = crate::safety::judge(&machines, server.as_deref(), now);
    let standby = standby(home, &machines, server.as_deref());
    Ok(json!({
        "controller": {"version": crate::version::current(), "latest": update::latest_known(), "target": crate::version::target()},
        "machines": machines,
        "plugins": bb_core::builtin_plugin_names(),
        "extract_only": extract_only_plugins(),
        "home_dir": std::env::var("HOME").unwrap_or_default(),
        "onboarding": onboarding(home),
        "server": server,
        "fleet": fleet["fleet"],
        "not_replacing": not_replacing,
        "standby": standby,
        "fleet_error": fleet["error"],
        "safety": safety,
        "now": now,
        "install_url": install_url(),
        "service_note": std::fs::read_to_string(home.0.join(crate::service::NOTE)).ok(),
        "app_note": std::fs::read_to_string(home.0.join(crate::service::APP_NOTE)).ok(),
        "has_agent": home.config().ok().and_then(|c| c.agent).is_some(),
    }))
}

const EXTRAS: &str = "known-extras.json";

/// The extra servers that could take over, when the main one can't be reached (it can't say
/// then, so they are remembered here from when it could).
fn standby(home: &Home, machines: &[Value], server: Option<&str>) -> Value {
    let Some(m) = machines.iter().find(|m| m["name"].as_str() == server) else {
        return Value::Null;
    };
    let p = home.0.join(EXTRAS);
    if let Some(x) = m["node"]["extras"].as_array() {
        let text = Value::from(x.clone()).to_string();
        if std::fs::read_to_string(&p).ok().as_deref() != Some(text.as_str()) {
            let _ = crate::home::write_private(&p, &text);
        }
        return Value::Null;
    }
    if m["error"].is_null() && m["server_error"].is_null() {
        return Value::Null;
    }
    std::fs::read(&p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// Earlier computers the owner said this one doesn't replace.
const NOT_REPLACING: &str = "not-replacing.json";

fn not_replacing(home: &Home) -> Vec<String> {
    std::fs::read(home.0.join(NOT_REPLACING))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Narrow the server's list of computers this one could take the place of: not one that is
/// answering right now (it plainly wasn't reset or thrown away), and not one the owner already
/// said no to. Returns how many were left out for that last reason, so they can be asked about
/// again.
fn offer_replaceable(home: &Home, machines: &[Value], list: &mut Value) -> usize {
    let Some(list) = list.as_array_mut() else {
        return 0;
    };
    list.retain(|r| {
        !machines
            .iter()
            .any(|m| m["id"] == r["id"] && m["info"].is_object() && !m["error"].is_string())
    });
    let no = not_replacing(home);
    let before = list.len();
    list.retain(|r| !no.iter().any(|id| r["id"] == id.as_str()));
    before - list.len()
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
    #[serde(default)]
    shallow: bool,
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
    #[serde(default)]
    github_repos: Option<Vec<String>>,
}

async fn act(home: &Home, a: Action) -> Result<Value> {
    let r = act_inner(home, a).await;
    // Whatever was asked while this ran may already be out of date.
    let mut v = VIEWS.lock().unwrap();
    v.acted = v.seq;
    r
}

async fn act_inner(home: &Home, a: Action) -> Result<Value> {
    let need_m = || a.machine.clone().context("which machine?");
    let need_i = || a.item.clone().context("which item?");
    let long = Duration::from_secs(30 * 60);
    let text = match a.op.as_str() {
        "backup" => {
            match net::ask(home, &need_m()?, Req::Backup { item: need_i()? }, long).await? {
                Resp::Backup(r) => match r.outcome {
                    Outcome::Unchanged => {
                        let mut t =
                            "Nothing changed since the last backup; nothing was sent.".to_string();
                        for n in &r.notes {
                            t.push_str(&format!(" Note: {n}."));
                        }
                        t
                    }
                    Outcome::Held => {
                        format!("Paused for your decision: {}", r.held.unwrap_or_default())
                    }
                    Outcome::BackedUp => {
                        let mut t = format!(
                            "Backed up {} files, {} encrypted.",
                            r.files,
                            human_size(r.size)
                        );
                        for n in &r.notes {
                            t.push_str(&format!(" Note: {n}."));
                        }
                        t
                    }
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
        // The repositories of a GitHub account, as a JSON list of [name, private].
        "github-repos" => match net::ask(
            home,
            &need_m()?,
            Req::GithubRepos {
                item: a.item.clone(),
                account: a.github_account.clone(),
                token: a.github_token.clone(),
            },
            Duration::from_secs(300),
        )
        .await?
        {
            Resp::Text(t) => t,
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
                github_repos: a.github_repos.clone(),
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
            share_name(home, &new).await;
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
            share_name(home, &n).await;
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
            pair_with(
                home,
                a.ticket
                    .as_deref()
                    .context("paste the code your server printed")?,
            )
            .await?
        }
        // Get back in with the 24 words alone (a reset or new desktop, no other device needed).
        "pair-words" => {
            let words = a.arg.as_deref().context("type your 24 words")?;
            let code = crate::fleet::regain(home, words, a.addr.clone()).await?;
            let name = pair_with(home, &code).await?;
            set_onboarding(home, "phrase_pending", json!(false))?; // they clearly have them
            name
        }
        // Sync now, with every friend proving their copies on the spot.
        "check-now" => ok_note(ask_newer(home, &need_m()?, OwnerReq::CheckNow).await?)?,
        "invite-state" => {
            let invite = a.arg.clone().context("which invite?")?;
            ok_note(ask_newer(home, &need_m()?, OwnerReq::InviteState { invite }).await?)?
        }
        // Friends and copies only, for watching someone join without asking every computer.
        "node-status" => match net::ask_node(home, &need_m()?, OwnerReq::Status, None).await? {
            OwnerResp::Status(s) => serde_json::to_string(&s)?,
            OwnerResp::Err(e) => anyhow::bail!("{e}"),
            _ => anyhow::bail!("unexpected answer"),
        },
        "protect-keepass" => {
            protect_keepass(home, a.machine.as_deref(), a.paths.as_deref()).await?
        }
        "extra-code" => format!(
            "curl -fsSL {} | sh -s -- extra --code {}",
            install_url(),
            ok_note(ask_newer(home, &need_m()?, OwnerReq::ExtraCode).await?)?
        ),
        "extra-keep" => ok_note(ask_newer(home, &need_m()?, OwnerReq::ExtraKeep).await?)?,
        "extra-take-over" => {
            let id = a.arg.clone().context("which extra server?")?;
            let known = std::fs::read(home.0.join(EXTRAS)).context("no extra server is known")?;
            let known: Vec<crate::extra::Peer> = serde_json::from_slice(&known)?;
            let x = known
                .iter()
                .find(|x| x.id == id)
                .context("that extra server isn't known")?;
            net::take_over_now(home, x).await?
        }
        "extra-remove" => {
            let id = a.arg.clone().context("which server?")?;
            ok_note(ask_newer(home, &need_m()?, OwnerReq::ExtraRemove { id }).await?)?
        }
        "add-device" => ok_note(ask_newer(home, &need_m()?, OwnerReq::PairCode).await?)?,
        "forget" => {
            let id = a.arg.clone().context("which device?")?;
            let t =
                ok_note(ask_newer(home, &need_m()?, OwnerReq::Forget { id: id.clone() }).await?)?;
            let sid = home.agent_ref(&need_m()?)?.id;
            home.locked(|| {
                let mut v = home.agents();
                v.retain(|x| x.id != id || x.id == sid);
                home.save_agents(&v)
            })?;
            t
        }
        // This computer takes over what another (reset, dead) one protected.
        // "No, this computer doesn't replace those" (their IDs), and asking again.
        "not-replacing" => {
            let mut no = not_replacing(home);
            for id in a.arg.as_deref().context("which computers?")?.split(',') {
                if !no.iter().any(|x| x == id) {
                    no.push(id.to_string());
                }
            }
            crate::home::write_private(&home.0.join(NOT_REPLACING), &serde_json::to_string(&no)?)?;
            "Fine, you won't be asked about those again.".into()
        }
        "ask-replacing" => {
            let _ = std::fs::remove_file(home.0.join(NOT_REPLACING));
            "Home now offers the earlier computers again.".into()
        }
        "replace" => {
            replace_old(home, &need_m()?, &a.arg.clone().context("which computer?")?).await?
        }
        // An item waiting for its files: start from what is on that computer instead.
        "use-here" => match net::ask(
            home,
            &need_m()?,
            Req::UseHere { item: need_i()? },
            Duration::from_secs(60),
        )
        .await?
        {
            Resp::Text(t) => t,
            Resp::Err(e) => anyhow::bail!("{e}"),
            _ => anyhow::bail!("unexpected answer"),
        },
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
                share_name(home, &name).await;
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
                github_repos: a.github_repos.clone(),
                await_restore: false,
                shallow: a.shallow,
            };
            add_item(home, &need_m()?, item).await?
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

fn onboarding(home: &Home) -> Value {
    std::fs::read(home.0.join("onboarding.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn set_onboarding(home: &Home, key: &str, v: Value) -> Result<()> {
    let mut cur = onboarding(home);
    cur[key] = v;
    crate::home::write_private(
        &home.0.join("onboarding.json"),
        &serde_json::to_string(&cur)?,
    )
}

/// The name of this owner's server in the list of computers, if there is one.
fn server_name(home: &Home) -> Option<String> {
    let link = home
        .config()
        .ok()
        .and_then(|c| c.agent)
        .and_then(|a| a.node);
    let named = onboarding(home)["server"].as_str().map(String::from);
    home.agents()
        .into_iter()
        .find(|a| link.as_ref().is_some_and(|n| n.id == a.id) || named.as_deref() == Some(&a.name))
        .map(|a| a.name)
}

fn ok_note(r: OwnerResp) -> Result<String> {
    match r {
        OwnerResp::Ok { note } => Ok(note),
        OwnerResp::Err(e) => anyhow::bail!("{e}"),
        _ => anyhow::bail!("unexpected answer"),
    }
}

/// Ask a server something versions before 0.5 don't know: they drop the connection.
async fn ask_newer(home: &Home, server: &str, req: OwnerReq) -> Result<OwnerResp> {
    match net::ask_node(home, server, req, None).await {
        Err(e)
            if ![
                "didn't answer",
                "couldn't reach",
                "too long",
                "doesn't know this machine",
            ]
            .iter()
            .any(|x| format!("{e:#}").contains(x)) =>
        {
            anyhow::bail!("{server} is on an older version that can't do this yet. Update it first (Computers), then try again")
        }
        r => r,
    }
}

/// Tell the server what a computer is called, so the owner's other devices see the same name.
async fn share_name(home: &Home, name: &str) {
    let (Some(s), Ok(a)) = (server_name(home), home.agent_ref(name)) else {
        return;
    };
    if s != name {
        let req = OwnerReq::RenameMachine {
            id: a.id,
            name: a.name,
            addr: a.addr,
        };
        let _ =
            tokio::time::timeout(Duration::from_secs(15), net::ask_node(home, &s, req, None)).await;
    }
}

async fn replace_old(home: &Home, server: &str, old: &str) -> Result<String> {
    let me = home.secret_key()?.public().to_string();
    let local = home
        .agents()
        .into_iter()
        .find(|a| a.id == me)
        .context("this computer isn't ready yet; try again in a moment")?
        .name;
    let items = match ask_newer(
        home,
        server,
        OwnerReq::Replace {
            old: old.to_string(),
            new: me,
        },
    )
    .await?
    {
        OwnerResp::Setup(v) => v,
        OwnerResp::Err(e) => anyhow::bail!("{e}"),
        _ => anyhow::bail!("unexpected answer"),
    };
    let n = items.len();
    match net::ask(home, &local, Req::Adopt { items }, Duration::from_secs(60)).await? {
        Resp::Text(_) => {}
        Resp::Err(e) => anyhow::bail!("{e}"),
        _ => anyhow::bail!("unexpected answer"),
    }
    let _ = net::ask_node(
        home,
        server,
        OwnerReq::Replaced {
            old: old.to_string(),
        },
        None,
    )
    .await;
    home.locked(|| {
        let mut v = home.agents();
        v.retain(|x| x.id != old);
        home.save_agents(&v)
    })?;
    Ok(if n == 0 {
        "The old computer's access is gone. It didn't leave a list of what it protected, so add those things again under the same names: their backups will be found and wait for you to restore them.".into()
    } else {
        format!(
            "This computer took over {n} thing{}. Get the files back next; nothing is backed up from here until then.",
            if n == 1 { "" } else { "s" }
        )
    })
}

/// Connect this desktop to a server with the code it gave: an agent here that sends backups to
/// the server's node, and this controller allowed to manage it. Returns the server's name.
async fn pair_with(home: &Home, code: &str) -> Result<String> {
    // Connect this desktop to the server whose code was pasted: an agent here that sends
    // backups to the server's node, and this controller allowed to manage it.
    let p = net::parse_pair_code(code)?;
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
    if name.is_empty() || name == "this computer" || home.agents().iter().any(|x| x.name == name) {
        name = format!("{name}-server");
    }
    net::enroll(home, &p.c, &name, p.addr.clone().filter(|x| !x.is_empty())).await?;
    // Ask to write the 24 words down only while the server still shows them (another
    // device may have done it already).
    let pending = match net::ask_node(home, &name, OwnerReq::Phrase, None).await {
        Ok(OwnerResp::Ok { note }) => !note.is_empty(),
        _ => true,
    };
    set_onboarding(home, "phrase_pending", json!(pending))?;
    set_onboarding(home, "server", json!(name))?;
    for _ in 0..40 {
        if home.0.join("local-addr").exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    home.ensure_local_controller()?;
    Ok(name)
}

/// Protect something new. If a computer that is gone left a backup under that name, this one
/// takes it over and waits for the files to be restored instead of overwriting it.
async fn add_item(home: &Home, machine: &str, mut item: net::NewItem) -> Result<String> {
    let id = home.agent_ref(machine)?.id;
    let assign = |take| OwnerReq::Assign {
        item: item.name.clone(),
        to: id.clone(),
        take,
    };
    let (ask, take) = (assign(false), assign(true));
    let mut orphan = None;
    if let Some(s) = server_name(home) {
        match net::ask_node(home, &s, ask, None).await {
            Ok(OwnerResp::Ok { note }) if note == "orphan" => orphan = Some(s),
            Ok(OwnerResp::Err(e)) => anyhow::bail!("{e}"),
            _ => {} // an older or unreachable server: it decides itself at the first backup
        }
    }
    item.await_restore = orphan.is_some();
    let name = item.name.clone();
    let text = match net::ask(home, machine, Req::AddItem(item), Duration::from_secs(60)).await? {
        Resp::Text(t) => t,
        Resp::Err(e) => anyhow::bail!("{e}"),
        _ => anyhow::bail!("unexpected answer"),
    };
    let Some(s) = orphan else { return Ok(text) };
    // Hand the old backup over only once that computer confirms it will wait (an older version
    // ignores the flag; the server then keeps refusing it, and the backup stays safe).
    let waits = match net::ask(home, machine, Req::Status, Duration::from_secs(60)).await? {
        Resp::Status { items, .. } => items
            .iter()
            .any(|i| i.name == name && i.cfg.as_ref().is_some_and(|c| c.await_restore)),
        _ => false,
    };
    anyhow::ensure!(waits, "{machine} needs an update before it can take over the earlier backup of `{name}` (Computers, Update)");
    ok_note(net::ask_node(home, &s, take, None).await?)?;
    Ok(format!("Added `{name}`. There is already a backup of it from an earlier computer: get your files back first, then it's protected from here."))
}

/// Back up every KeePass database there is: each folder that holds one, on every computer (or
/// only `machine`, or only the `dirs` given), becomes its own item. Folders already covered are
/// left alone, so this can be run again whenever a new database turns up.
async fn protect_keepass(
    home: &Home,
    machine: Option<&str>,
    dirs: Option<&[String]>,
) -> Result<String> {
    use std::collections::HashSet;
    let mut set = tokio::task::JoinSet::new();
    for a in home.agents() {
        let h = Home(home.0.clone());
        let look = machine.is_none_or(|m| m == a.name);
        set.spawn(async move {
            let st = net::ask(&h, &a.name, Req::Status, Duration::from_secs(60)).await;
            let found = if look {
                let req = Req::Detect {
                    plugin: "keepassxc".into(),
                };
                net::ask(&h, &a.name, req, Duration::from_secs(30)).await
            } else {
                Ok(Resp::Found(vec![]))
            };
            (a.name, st, found)
        });
    }
    let mut taken: HashSet<String> = HashSet::new();
    if let Some(s) = server_name(home) {
        if let Ok(OwnerResp::Status(st)) = net::ask_node(home, &s, OwnerReq::Status, None).await {
            taken.extend(st.items.into_iter().map(|i| i.name));
        }
    }
    let (mut todo, mut already, mut partial, mut failed) = (vec![], 0usize, false, vec![]);
    while let Some(r) = set.join_next().await {
        let (m, st, found) = r?;
        let items = match st {
            Ok(Resp::Status { items, .. }) => items,
            _ => vec![],
        };
        taken.extend(items.iter().map(|i| i.name.clone()));
        let found = match found {
            Ok(Resp::Found(f)) => f,
            Ok(Resp::Err(e)) => {
                failed.push(json!({"machine": m, "why": e}));
                continue;
            }
            Err(e) if format!("{e:#}").contains("support any known protocol") => continue,
            Err(e) => {
                failed.push(json!({"machine": m, "why": format!("{e:#}")}));
                continue;
            }
            Ok(_) => continue,
        };
        for f in found {
            partial |= f.partial;
            let Some(dir) = f.dir.map(PathBuf::from) else {
                continue;
            };
            if dirs.is_some_and(|d| !d.iter().any(|x| dir == std::path::Path::new(x))) {
                continue;
            }
            let covered = items.iter().any(|i| {
                i.plugin == "keepassxc"
                    && !i.stopped
                    && i.cfg.as_ref().is_some_and(|c| {
                        c.data_dir
                            .as_ref()
                            .is_some_and(|d| *d == dir || (!c.shallow && dir.starts_with(d)))
                    })
            });
            if covered {
                already += 1;
            } else {
                todo.push((m.clone(), dir));
            }
        }
    }
    todo.sort();
    let mut added = vec![];
    for (m, dir) in todo {
        let slug: String = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .take(24)
            .collect();
        let slug = slug.trim_matches('-').to_string();
        let base = match slug.as_str() {
            "" | "keepass" | "keepassxc" => "keepass".to_string(),
            s => format!("keepass-{s}"),
        };
        let name = std::iter::once(base.clone())
            .chain((2..).map(|i| format!("{base}-{i}")))
            .find(|n| !taken.contains(n))
            .unwrap();
        taken.insert(name.clone());
        let item = net::NewItem {
            name: name.clone(),
            plugin: "keepassxc".into(),
            data_dir: Some(dir.clone()),
            target: None,
            every_secs: Some(86400),
            watch: true,
            paths: None,
            repos: None,
            docker: None,
            github_account: None,
            github_token: None,
            github_repos: None,
            await_restore: false,
            shallow: true,
        };
        match add_item(home, &m, item).await {
            Ok(_) => added.push(json!({"machine": m, "name": name, "dir": dir})),
            Err(e) => failed.push(json!({"machine": m, "dir": dir, "why": format!("{e:#}")})),
        }
    }
    Ok(
        json!({"added": added, "already": already, "failed": failed, "partial": partial})
            .to_string(),
    )
}
