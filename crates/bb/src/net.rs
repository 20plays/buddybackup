//! M2 transport: a controller talks to an agent over iroh. Both sides authenticate by
//! node ID: an agent only answers node IDs it has enrolled, and enrolling takes a
//! one-time ticket made on the agent.

use crate::home::{self, AgentRef, Controller, Home};
use crate::sched;
use crate::node::{self, Node, NodeStatus, OwnerReq, OwnerResp};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use bb_core::ops::{self, BackupSummary, CopyStatus, RestoreKind, RestoreSummary};
use iroh::endpoint::{presets, Connection};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use serde::{Deserialize, Serialize};
use bb_core::store;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub const CTL_ALPN: &[u8] = b"buddybackup/ctl/0";
pub const ENROLL_ALPN: &[u8] = b"buddybackup/enroll/0";
const TICKET_PREFIX: &str = "bbenr1-";
const MAX_MSG: usize = 1024 * 1024;
const TICKET_TTL_SECS: u64 = 24 * 3600;

#[derive(Debug, Serialize, Deserialize)]
pub enum Req {
    Status,
    Backup { item: String },
    Restore {
        item: String,
        kind: RestoreKind,
        /// Which copy: the current one (default), the pinned one, or an item still in its 6-hour delete window.
        #[serde(default)]
        which: Which,
    },
    /// Per-item health: last good backup, failures, held sets, last verified restore.
    Health,
    /// Decisions about a loose-file set.
    Files { item: String, op: FilesOp },
    /// Look for an app on this computer (where its data is).
    Detect { plugin: String },
    /// Start protecting something new (takes effect at once; no restart).
    AddItem(NewItem),
    /// Change an item's schedule (`every_secs: Some(None)` = only when asked) or file watching.
    Edit { item: String, every_secs: Option<Option<u64>>, watch: Option<bool> },
    /// Stop backing an item up from this agent (its copies on friends are deleted separately).
    Remove { item: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct NewItem {
    pub name: String,
    /// A built-in plugin, a manifest path on the agent, or `files`.
    pub plugin: String,
    pub data_dir: Option<std::path::PathBuf>,
    pub target: Option<String>,
    pub every_secs: Option<u64>,
    #[serde(default)]
    pub watch: bool,
    /// For `plugin = "files"`.
    pub paths: Option<Vec<String>>,
    /// Git servers: `tips` or `full`.
    #[serde(default)]
    pub repos: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum Which {
    #[default]
    Current,
    Pinned,
    Deleted,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum FilesOp {
    Preview,
    /// Back up this oversize file or pattern anyway.
    Allow(String),
    /// Never back this file or pattern up.
    Never(String),
    /// Raise the per-file limit (MB).
    Limit(u64),
    /// Go ahead with a held set (growth, vanished files, mass change).
    Confirm,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ItemStatus {
    pub name: String,
    pub plugin: String,
    pub copy: CopyStatus,
    /// Set when backups go to a node: friends holding the current copy, and delete/pin state.
    pub node: Option<NodeView>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct NodeView {
    pub holders: Vec<String>,
    pub wanted: usize,
    pub pinned: bool,
    pub pin_holders: Vec<String>,
    pub pending_delete_secs: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Resp {
    Status {
        version: String,
        can_restore: bool,
        items: Vec<ItemStatus>,
        warnings: Vec<String>,
        /// Everything that wants a human decision.
        #[serde(default)]
        attention: Vec<String>,
        #[serde(default)]
        health: Vec<crate::sched::ItemHealth>,
    },
    Health(Vec<crate::sched::ItemHealth>),
    Text(String),
    Found(Vec<crate::detect::Found>),
    Backup(BackupSummary),
    Restore(RestoreSummary),
    Err(String),
}

#[derive(Debug, Serialize, Deserialize)]
struct EnrollReq {
    token: String,
    name: String,
    /// "controller" (default) or "agent" (an agent linking itself to a node).
    #[serde(default = "default_kind")]
    kind: String,
}

fn default_kind() -> String {
    "controller".into()
}

#[derive(Debug, Serialize, Deserialize)]
enum EnrollResp {
    Ok,
    Err(String),
}

/// `BB_LOCAL=1` skips n0's relay and discovery servers (tests, LAN-only use).
pub async fn endpoint(home: &Home, alpns: Vec<Vec<u8>>) -> Result<Endpoint> {
    endpoint_with(home, alpns, home.secret_key()?).await
}

/// An endpoint for the controller side (`bb ui`, `bb ctl`): see `Home::controller_key`.
pub async fn ctl_endpoint(home: &Home) -> Result<Endpoint> {
    endpoint_with(home, vec![], home.controller_key()?).await
}

async fn endpoint_with(_home: &Home, alpns: Vec<Vec<u8>>, key: iroh::SecretKey) -> Result<Endpoint> {
    let b = if std::env::var_os("BB_LOCAL").is_some() {
        Endpoint::builder(presets::Minimal)
    } else {
        Endpoint::builder(presets::N0)
    };
    let mut b = b.secret_key(key).alpns(alpns);
    // A fixed listen address (BB_BIND=ip:port) for LANs and tests where nothing can discover us.
    if let Ok(a) = std::env::var("BB_BIND") {
        b = b.bind_addr(a.as_str()).map_err(|e| anyhow::anyhow!("BB_BIND `{a}`: {e}"))?;
    }
    Ok(b.bind().await?)
}

// ---------------------------------------------------------------- agent side

#[derive(Clone)]
struct Ctl {
    home: Arc<Home>,
    ep: Endpoint,
    /// The node in this same process, if this install has the node role.
    node: Option<Node>,
    /// One backup at a time per agent (manual and scheduled).
    busy: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Clone)]
struct Enroll {
    home: Arc<Home>,
    lock: Arc<tokio::sync::Mutex<()>>,
}

/// Run every role this install has, on one endpoint (one node ID) until stopped.
pub async fn run(home: Home) -> Result<()> {
    // A desktop that isn't connected to a server yet has no role. Wait quietly until pairing gives it one.
    while home.config()?.roles.is_empty() {
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let cfg = home.config()?;
    let agent = cfg.roles.iter().any(|r| r == "agent");
    let is_node = cfg.roles.iter().any(|r| r == "node");
    if agent {
        home.agent_cfg()?; // fail early with a clear message
    }
    if is_node {
        home.node_cfg()?;
    }
    let home = Arc::new(home);
    let mut alpns = vec![ENROLL_ALPN.to_vec(), crate::update::UPDATE_ALPN.to_vec()];
    if agent {
        alpns.push(CTL_ALPN.to_vec());
    }
    if is_node {
        alpns.extend([node::OWNER_ALPN.to_vec(), node::PEER_ALPN.to_vec(), node::JOIN_ALPN.to_vec()]);
    }
    let ep = endpoint(&home, alpns).await?;
    let mut rb = Router::builder(ep.clone()).accept(ENROLL_ALPN, Enroll { home: home.clone(), lock: Arc::new(tokio::sync::Mutex::new(())) });
    rb = rb.accept(crate::update::UPDATE_ALPN, crate::update::UpdateHandler(home.clone()));
    crate::update::spawn_settle(home.clone());
    let mut local_node = None;
    if is_node {
        let n = Node::new(home.clone(), ep.clone());
        node::spawn_background(n.clone());
        rb = rb
            .accept(node::OWNER_ALPN, node::OwnerHandler(n.clone()))
            .accept(node::PEER_ALPN, node::PeerHandler(n.clone()))
            .accept(node::JOIN_ALPN, node::JoinHandler(n.clone()));
        local_node = Some(n);
    }
    if agent {
        let ctl = Ctl { home: home.clone(), ep: ep.clone(), node: local_node, busy: Arc::new(tokio::sync::Mutex::new(())) };
        spawn_scheduler(ctl.clone());
        rb = rb.accept(CTL_ALPN, ctl);
    }
    let router = rb.spawn();
    println!("running roles: {}. node id: {}", cfg.roles.join(", "), ep.id());
    for a in ep.bound_sockets() {
        println!("listening on {a}");
    }
    // Let this computer's own controller (`bb ui`) find us without any relay or ticket.
    if let Some(a) = ep.bound_sockets().into_iter().find(|a| a.is_ipv4()) {
        let _ = std::fs::write(home.0.join("local-addr"), format!("127.0.0.1:{}", a.port()));
    }
    tokio::signal::ctrl_c().await?;
    router.shutdown().await.ok();
    Ok(())
}

impl std::fmt::Debug for Ctl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ctl")
    }
}
impl std::fmt::Debug for Enroll {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Enroll")
    }
}

impl ProtocolHandler for Ctl {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id().to_string();
        // Authenticate by node ID before reading a single byte.
        if !self.home.controllers().iter().any(|c| c.id == peer) {
            eprintln!("refused a stranger ({})", &peer[..8]);
            conn.close(1u32.into(), b"not enrolled");
            return Ok(());
        }
        let this = self.clone();
        let r: Result<()> = async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let body = recv.read_to_end(MAX_MSG).await?;
            let resp = match serde_json::from_slice::<Req>(&body) {
                Ok(req) => this.handle(req).await,
                Err(_) => Resp::Err("bad request (is the controller a newer version?)".into()),
            };
            send.write_all(&serde_json::to_vec(&resp)?).await?;
            send.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            eprintln!("request from {} failed: {e:#}", &peer[..8]);
        }
        Ok(())
    }
}

impl Ctl {
    async fn handle(&self, req: Req) -> Resp {
        match self.handle_inner(req).await {
            Ok(r) => r,
            Err(e) => Resp::Err(format!("{e:#}")),
        }
    }

    /// Talk to this agent's node: in-process if it is on this install, else over iroh.
    async fn node_call(&self, link: &home::NodeRef, req: OwnerReq, upload: Option<&Path>, download: Option<&Path>) -> Result<OwnerResp> {
        if link.id == self.ep.id().to_string() {
            let n = self.node.as_ref().context("the node role isn't running here")?;
            let mut out = None;
            let r = node::owner_local(n, req, upload, &mut out, node::Caller::Local).await?;
            if let (Some(src), Some(dst)) = (out, download) {
                let copied = std::fs::copy(&src, dst);
                if src.file_name().map_or(false, |n| n.to_string_lossy().starts_with("plain.")) {
                    let _ = std::fs::remove_file(&src); // a decrypted scratch copy never stays behind
                }
                copied?;
            }
            return Ok(r);
        }
        let id: EndpointId = link.id.parse().context("bad node id")?;
        let mut addr = EndpointAddr::new(id);
        if let Some(s) = &link.addr {
            addr = addr.with_ip_addr(s.parse().with_context(|| format!("bad address {s}"))?);
        }
        node::owner_call(&self.ep, &addr, &req, upload, download, Duration::from_secs(1800)).await
    }

    async fn handle_inner(&self, req: Req) -> Result<Resp> {
        let cfg = self.home.agent_cfg().context("this machine runs no agent")?;
        match req {
            Req::Status => self.status(&cfg).await,
            Req::Health => Ok(Resp::Health(sched::health(&self.home, &cfg.items))),
            Req::Backup { item } => Ok(Resp::Backup(self.run_backup(&item).await?)),
            Req::Restore { item, kind, which } => Ok(Resp::Restore(self.restore(&cfg, &item, kind, which).await?)),
            Req::Detect { plugin } => Ok(Resp::Found(tokio::task::spawn_blocking(move || crate::detect::detect(&plugin)).await?)),
            Req::AddItem(n) => {
                let home = self.home.clone();
                Ok(Resp::Text(tokio::task::spawn_blocking(move || add_item(&home, n)).await??))
            }
            Req::Edit { item, every_secs, watch } => {
                let home = self.home.clone();
                Ok(Resp::Text(tokio::task::spawn_blocking(move || edit_item(&home, &item, every_secs, watch)).await??))
            }
            Req::Remove { item } => {
                let home = self.home.clone();
                Ok(Resp::Text(tokio::task::spawn_blocking(move || remove_item(&home, &item)).await??))
            }
            Req::Files { item, op } => {
                let it = cfg.items.iter().find(|i| i.name == item).with_context(|| format!("this agent has no item `{item}`"))?;
                ensure!(it.plugin == "files", "`{item}` isn't a loose-file set");
                let (home, set, fcfg) = (self.home.clone(), item.clone(), it.files.clone().context("set has no paths")?);
                let text = tokio::task::spawn_blocking(move || files_op(&home, &set, &fcfg, op)).await??;
                Ok(Resp::Text(text))
            }
        }
    }

    async fn status(&self, cfg: &home::AgentCfg) -> Result<Resp> {
        let health = sched::health(&self.home, &cfg.items);
        let attention = sched::attention(&health);
        let version = crate::version::current().to_string();
        let Some(link) = cfg.node.clone() else {
            let (cfg2, home) = (cfg.items.clone(), cfg.store.clone());
            let items = tokio::task::spawn_blocking(move || {
                cfg2.iter().map(|i| ItemStatus { name: i.name.clone(), plugin: i.plugin.clone(), copy: ops::copy_status(&i.name, &home), node: None }).collect::<Vec<_>>()
            })
            .await?;
            return Ok(Resp::Status { version, can_restore: cfg.identity.is_some(), items, warnings: vec![], attention, health });
        };
        let st = match self.node_call(&link, OwnerReq::Status, None, None).await? {
            OwnerResp::Status(s) => s,
            OwnerResp::Err(e) => bail!("{e}"),
            _ => bail!("unexpected answer from the node"),
        };
        let mut warnings = st.warnings.clone();
        for i in &cfg.items {
            if let Some(p) = st.items.iter().find(|c| c.name == i.name).and_then(|c| c.state.pinned.as_ref()) {
                let days = home::now().saturating_sub(p.created_unix) / 86400;
                if days >= 30 {
                    warnings.push(format!("`{}` has been pinned for {days} days. Unpin it when the risky change is over", i.name));
                }
            }
        }
        Ok(Resp::Status {
            version,
            can_restore: cfg.identity.is_some() || st.has_key,
            items: cfg.items.iter().map(|i| node_item_status(i, &st)).collect(),
            warnings,
            attention,
            health,
        })
    }

    /// Back up one item now, to the folder or the node. Shared by the controller and the scheduler.
    pub async fn run_backup(&self, item: &str) -> Result<BackupSummary> {
        let _g = self.busy.lock().await;
        let r = self.backup_inner(item).await;
        sched::record_backup(&self.home, item, &r);
        r
    }

    async fn backup_inner(&self, item: &str) -> Result<BackupSummary> {
        let cfg = self.home.agent_cfg()?;
        let it = cfg.items.iter().find(|i| i.name == item).cloned().with_context(|| format!("this agent has no item `{item}`"))?;
        let rec = bb_core::crypto::parse_recipient(&cfg.recipient)?;
        let spec = it.spec(&self.home);
        let Some(link) = cfg.node.clone() else {
            let store = cfg.store.clone();
            return tokio::task::spawn_blocking(move || ops::backup(&spec, &store, &rec)).await?;
        };
        let scratch = self.home.0.join("scratch");
        std::fs::create_dir_all(&scratch)?;
        let tmp = scratch.join(format!("{}.{}.tmp", store::item_key(&it.name), home::now()));
        let (spec2, tmp2) = (spec.clone(), tmp.clone());
        let sum = tokio::task::spawn_blocking(move || ops::snapshot_file(&spec2, &rec, &tmp2)).await??;
        if !sum.has_blob() {
            return Ok(sum); // unchanged or held: nothing is sent, friends' copies stay as they are
        }
        let low = it.plugin == "files" && it.files.as_ref().map_or(true, |f| f.priority == 0);
        let put = OwnerReq::Put { item: it.name.clone(), sha256: sum.sha256.clone(), size: sum.size, low };
        let r = self.node_call(&link, put, Some(&tmp), None).await;
        let _ = std::fs::remove_file(&tmp);
        match r? {
            OwnerResp::Ok { note } => {
                eprintln!("{}: {note}", it.name);
            }
            OwnerResp::Err(e) => bail!("the node refused the backup: {e}"),
            _ => bail!("unexpected answer from the node"),
        }
        Ok(sum)
    }

    async fn restore(&self, cfg: &home::AgentCfg, item: &str, kind: RestoreKind, which: Which) -> Result<RestoreSummary> {
        ensure!(which == Which::Current || cfg.node.is_some(), "pinned copies and undeletes need a node; this agent backs up to a folder");
        let it = cfg.items.iter().find(|i| i.name == item).cloned().with_context(|| format!("this agent has no item `{item}`"))?;
        let spec = it.spec(&self.home);
        let verify = matches!(kind, RestoreKind::Verify);
        let r = match (&cfg.node, &cfg.identity) {
            (None, None) => bail!("{NO_KEY}"),
            (None, Some(idp)) => {
                let (idp, store) = (idp.clone(), cfg.store.clone());
                tokio::task::spawn_blocking(move || ops::restore_item(&spec, &store, &ops::load_identity(&idp)?, kind)).await??
            }
            (Some(link), ident) => {
                let scratch = self.home.0.join("scratch");
                std::fs::create_dir_all(&scratch)?;
                let tmp = scratch.join(format!("fetch.{}.{}.tmp", store::item_key(&it.name), home::now()));
                // With a key here we fetch the encrypted copy and decrypt locally; without one the
                // node (which holds the group key) decrypts and sends the plain snapshot over the
                // encrypted iroh connection.
                let plain = ident.is_none();
                if which == Which::Deleted {
                    // Still inside the 6-hour window: bring it back everywhere first.
                    match self.node_call(link, OwnerReq::Undelete { item: it.name.clone() }, None, None).await? {
                        OwnerResp::Ok { .. } => {}
                        OwnerResp::Err(e) => bail!("{e}"),
                        _ => bail!("unexpected answer from the node"),
                    }
                }
                let pinned = which == Which::Pinned;
                let req = if plain { OwnerReq::GetPlain { item: it.name.clone(), pinned } } else { OwnerReq::Get { item: it.name.clone(), pinned } };
                let got = self.node_call(link, req, None, Some(&tmp)).await;
                let (sha, size) = match got? {
                    OwnerResp::Blob { sha256, size } => (sha256, size),
                    OwnerResp::Err(e) => bail!("{e}"),
                    _ => bail!("unexpected answer from the node"),
                };
                let (tmp2, idp) = (tmp.clone(), ident.clone());
                let r = tokio::task::spawn_blocking(move || {
                    let (s, n) = store::sha256_file(&tmp2)?;
                    anyhow::ensure!(s == sha && n == size, "the copy the node sent does not match its hash; not using it");
                    match idp {
                        Some(p) => ops::restore_blob(&spec, &tmp2, &ops::load_identity(&p)?, kind),
                        None => ops::restore_plain(&spec, &tmp2, kind),
                    }
                })
                .await?;
                let _ = std::fs::remove_file(&tmp);
                r?
            }
        };
        if verify {
            sched::record_verify(&self.home, item);
        }
        Ok(r)
    }
}

fn add_item(home: &Home, n: NewItem) -> Result<String> {
    ensure!(!n.name.is_empty() && n.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'), "item names use letters, digits, - and _");
    let mut files = None;
    if n.plugin == "files" {
        let paths = n.paths.clone().filter(|p| !p.is_empty()).context("a file set needs at least one path")?;
        files = Some(bb_core::files::FileSetCfg { paths, ..Default::default() });
    } else {
        bb_core::Manifest::load(&n.plugin)?; // reject typos now, not at 3am
    }
    bb_core::exec::Target::from_opt(n.target.as_deref())?;
    crate::check_repos_mode(n.repos.as_deref())?;
    let mut cfg = home.config()?;
    let a = cfg.agent.as_mut().context("this machine runs no agent")?;
    ensure!(!a.items.iter().any(|i| i.name == n.name), "there is already an item called `{}`", n.name);
    a.items.push(home::ItemCfg { name: n.name.clone(), plugin: n.plugin, data_dir: n.data_dir, target: n.target, files, every_secs: n.every_secs, watch: n.watch, repos_mode: n.repos.clone() });
    home.save_config(&cfg)?;
    Ok(format!("Added `{}`. It's in the list now; run a first backup.", n.name))
}

fn edit_item(home: &Home, item: &str, every: Option<Option<u64>>, watch: Option<bool>) -> Result<String> {
    let mut cfg = home.config()?;
    let a = cfg.agent.as_mut().context("this machine runs no agent")?;
    let it = a.items.iter_mut().find(|i| i.name == item).with_context(|| format!("no item `{item}`"))?;
    if let Some(e) = every {
        it.every_secs = e;
    }
    if let Some(w) = watch {
        it.watch = w;
    }
    home.save_config(&cfg)?;
    Ok(format!("Saved the schedule for `{item}`."))
}

fn remove_item(home: &Home, item: &str) -> Result<String> {
    let mut cfg = home.config()?;
    let a = cfg.agent.as_mut().context("this machine runs no agent")?;
    let before = a.items.len();
    a.items.retain(|i| i.name != item);
    ensure!(a.items.len() < before, "no item `{item}`");
    home.save_config(&cfg)?;
    Ok(format!("`{item}` is no longer backed up from this computer."))
}

fn files_op(home: &Home, set: &str, cfg: &bb_core::files::FileSetCfg, op: FilesOp) -> Result<String> {
    use bb_core::files;
    let dir = home.0.join("files");
    let mut st = files::load_state(&dir, set);
    let text = match op {
        FilesOp::Preview => {
            let p = files::preview(set, cfg, &dir)?;
            let mut t = format!("{} files, {:.1} MB would be backed up.\n", p.files, p.total as f64 / 1048576.0);
            for e in &p.largest {
                t.push_str(&format!("  largest: {} ({:.1} MB)\n", e.path.display(), e.size as f64 / 1048576.0));
            }
            for e in &p.oversize {
                t.push_str(&format!("  SKIPPED (over the limit): {} ({:.1} MB)\n", e.path.display(), e.size as f64 / 1048576.0));
            }
            if let Some(h) = p.held {
                t.push_str(&format!("  HELD: {}\n", h.reason));
            }
            t
        }
        FilesOp::Allow(p) => {
            st.allow.push(p.clone());
            st.reported.retain(|r| r != &p);
            format!("`{p}` will be backed up even though it is over the limit")
        }
        FilesOp::Never(p) => {
            st.never.push(p.clone());
            format!("`{p}` will never be backed up")
        }
        FilesOp::Limit(mb) => {
            st.limit_mb = Some(mb);
            st.reported.clear();
            format!("per-file limit is now {mb} MB")
        }
        FilesOp::Confirm => {
            ensure!(st.held.is_some(), "`{set}` isn't held");
            st.confirmed = true;
            st.held = None;
            "confirmed; the next run goes ahead".into()
        }
    };
    files::save_state(&dir, set, &st)?;
    sched::clear_notes(home, set);
    if text.starts_with("confirmed") {
        sched::update(home, set, |r| r.held = None);
    }
    Ok(text)
}

/// Runs scheduled and watched backups. Checks every few seconds; what is due is decided from
/// the last success, so an agent that was off catches up as soon as it starts.
fn spawn_scheduler(ctl: Ctl) {
    tokio::spawn(async move {
        let tick: u64 = std::env::var("BB_SCHED_TICK").ok().and_then(|s| s.parse().ok()).unwrap_or(10);
        // Back up shortly after a change settles (quiet for 30s), but never more than once every 2 minutes.
        let quiet: u64 = std::env::var("BB_WATCH_QUIET").ok().and_then(|s| s.parse().ok()).unwrap_or(30);
        let gap: u64 = std::env::var("BB_WATCH_GAP").ok().and_then(|s| s.parse().ok()).unwrap_or(120);
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            if let Ok(cfg) = ctl.home.agent_cfg() {
                for it in &cfg.items {
                    let now = home::now();
                    let mut run = sched::load(&ctl.home).remove(&it.name).unwrap_or_default();
                    let mut go = sched::due(it, &run, now);
                    let mut fp = None;
                    if !go && it.watch && run.held.is_none() && run.fails == 0 {
                        let spec = it.spec(&ctl.home);
                        if let Ok(Ok(f)) = tokio::task::spawn_blocking(move || ops::fingerprint(&spec)).await {
                            go = sched::watch_ready(&mut run, &f, now, quiet) && now.saturating_sub(run.last_ok.unwrap_or(0)) >= gap;
                            let (w, c) = (run.watch_fp.clone(), run.watch_changed_at);
                            sched::update(&ctl.home, &it.name, |r| {
                                r.watch_fp = w;
                                r.watch_changed_at = c;
                            });
                            fp = Some(f);
                        }
                    }
                    if go {
                        match ctl.run_backup(&it.name).await {
                            Ok(s) => {
                                if s.outcome != "unchanged" {
                                    eprintln!("scheduled backup of `{}`: {}", it.name, s.outcome);
                                }
                                if let Some(f) = fp {
                                    sched::update(&ctl.home, &it.name, |r| r.backed_fp = Some(f));
                                }
                            }
                            Err(e) => eprintln!("scheduled backup of `{}` failed: {e:#}", it.name),
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(tick)).await;
        }
    });
}

const NO_KEY: &str = "this agent holds no decryption key and isn't linked to a node that can decrypt for it. \
                 Link a node (`bb agent link-node`) whose node holds the key, or on a single box add `identity = \"<file>\"` to the agent config";

fn node_item_status(i: &home::ItemCfg, st: &NodeStatus) -> ItemStatus {
    let c = st.items.iter().find(|c| c.name == i.name);
    let now = home::now();
    let copy = match c.and_then(|c| c.state.current.as_ref()) {
        Some(m) => CopyStatus { item: i.name.clone(), size: Some(m.size), sha256: Some(m.sha256.clone()), age_secs: Some(now.saturating_sub(m.created_unix)), error: None },
        None => CopyStatus { item: i.name.clone(), size: None, sha256: None, age_secs: None, error: None },
    };
    ItemStatus {
        name: i.name.clone(),
        plugin: i.plugin.clone(),
        copy,
        node: c.map(|c| NodeView {
            holders: c.holders.clone(),
            wanted: st.wanted_copies,
            pinned: c.state.pinned.is_some(),
            pin_holders: c.pin_holders.clone(),
            pending_delete_secs: c.state.pending_delete.map(|d| d.saturating_sub(now)),
        }),
    }
}

impl ProtocolHandler for Enroll {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id().to_string();
        let r: Result<()> = async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let body = recv.read_to_end(4096).await?;
            let resp = match serde_json::from_slice::<EnrollReq>(&body) {
                Ok(req) => match self.redeem(&peer, req).await {
                    Ok(()) => EnrollResp::Ok,
                    Err(e) => EnrollResp::Err(format!("{e:#}")),
                },
                Err(_) => EnrollResp::Err("bad request".into()),
            };
            send.write_all(&serde_json::to_vec(&resp)?).await?;
            send.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            eprintln!("enrollment from {} failed: {e:#}", &peer[..8]);
        }
        Ok(())
    }
}

impl Enroll {
    async fn redeem(&self, peer: &str, req: EnrollReq) -> Result<()> {
        let _g = self.lock.lock().await;
        let mut tickets = self.home.tickets();
        let Some(pos) = tickets.iter().position(|t| t.token == req.token) else {
            bail!("this ticket doesn't work: it was already used, it expired, or it was never made here");
        };
        tickets.remove(pos); // one use only
        self.home.save_tickets(&tickets)?;
        let mut cs = self.home.controllers();
        if !cs.iter().any(|c| c.id == peer) {
            cs.push(Controller { id: peer.to_string(), name: req.name.clone(), kind: if req.kind == "agent" { "agent".into() } else { "controller".into() } });
            self.home.save_controllers(&cs)?;
        }
        eprintln!("enrolled controller `{}` ({})", req.name, &peer[..8]);
        Ok(())
    }
}

/// `bb agent ticket`: make a one-time ticket (valid 24 hours).
pub fn make_ticket(home: &Home) -> Result<String> {
    let id = home.secret_key()?.public();
    let token = home::random_token()?;
    let mut tickets = home.tickets();
    tickets.push(home::Ticket { token: hex::encode(token), expires_unix: home::now() + TICKET_TTL_SECS });
    home.save_tickets(&tickets)?;
    let mut raw = Vec::with_capacity(48);
    raw.extend_from_slice(id.as_bytes());
    raw.extend_from_slice(&token);
    Ok(format!("{TICKET_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)))
}

fn parse_ticket(s: &str) -> Result<(EndpointId, String)> {
    let body = s.trim().strip_prefix(TICKET_PREFIX).context("not a buddybackup enrollment ticket (they start with bbenr1-)")?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).context("the ticket is damaged")?;
    ensure!(raw.len() == 48, "the ticket is incomplete; copy all of it");
    let id = EndpointId::from_bytes(raw[..32].try_into().unwrap()).context("the ticket is damaged")?;
    Ok((id, hex::encode(&raw[32..])))
}

// ----------------------------------------------------------- controller side

pub(crate) fn target(a: &AgentRef) -> Result<EndpointAddr> {
    let id: EndpointId = a.id.parse().context("stored agent id is damaged")?;
    let mut addr = EndpointAddr::new(id);
    if let Some(s) = &a.addr {
        addr = addr.with_ip_addr(s.parse().with_context(|| format!("bad address {s}"))?);
    }
    Ok(addr)
}

pub(crate) async fn dial(ep: &Endpoint, addr: EndpointAddr, alpn: &[u8]) -> Result<Connection> {
    match tokio::time::timeout(Duration::from_secs(15), ep.connect(addr, alpn)).await {
        Err(_) => bail!("the agent didn't answer; it may be off or unreachable"),
        Ok(Err(e)) => bail!("couldn't reach the agent: {e:#}"),
        Ok(Ok(c)) => Ok(c),
    }
}

/// Redeem a ticket on its issuer and return the issuer's node id (used by `link-node`).
pub async fn enroll_raw(home: &Home, ticket: &str, addr: Option<String>) -> Result<String> {
    let (id, token) = parse_ticket(ticket)?;
    redeem(home, id, token, addr, "agent").await?;
    Ok(id.to_string())
}

async fn redeem(home: &Home, id: EndpointId, token: String, addr: Option<String>, kind: &str) -> Result<()> {
    let ep = if kind == "agent" { endpoint(home, vec![]).await? } else { ctl_endpoint(home).await? };
    let mut ta = EndpointAddr::new(id);
    if let Some(s) = &addr {
        ta = ta.with_ip_addr(s.parse().with_context(|| format!("bad address {s}"))?);
    }
    let conn = dial(&ep, ta, ENROLL_ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(&serde_json::to_vec(&EnrollReq { token, name: hostname_hint(), kind: kind.to_string() })?).await?;
    send.finish()?;
    let body = recv.read_to_end(4096).await?;
    conn.close(0u32.into(), b"done");
    ep.close().await;
    match serde_json::from_slice::<EnrollResp>(&body)? {
        EnrollResp::Ok => Ok(()),
        EnrollResp::Err(e) => bail!("{e}"),
    }
}

/// `bb ctl enroll <ticket> --name n`: redeem a ticket and remember the agent.
pub async fn enroll(home: &Home, ticket: &str, name: &str, addr: Option<String>) -> Result<()> {
    let (id, token) = parse_ticket(ticket)?;
    ensure!(!home.agents().iter().any(|a| a.name == name), "you already have an agent called `{name}`");
    redeem(home, id, token, addr.clone(), "controller").await?;
    let mut agents = home.agents();
    agents.push(AgentRef { name: name.to_string(), id: id.to_string(), addr });
    home.save_agents(&agents)?;
    Ok(())
}

/// Send one request to a named agent.
pub async fn ask(home: &Home, agent: &str, req: Req, timeout: Duration) -> Result<Resp> {
    let a = home.agent_ref(agent)?;
    let ep = ctl_endpoint(home).await?;
    let conn = dial(&ep, target(&a)?, CTL_ALPN).await?;
    let out = tokio::time::timeout(timeout, async {
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&serde_json::to_vec(&req)?).await?;
        send.finish()?;
        let body = recv.read_to_end(MAX_MSG).await?;
        anyhow::Ok(serde_json::from_slice::<Resp>(&body)?)
    })
    .await;
    conn.close(0u32.into(), b"done");
    ep.close().await;
    match out {
        Err(_) => bail!("the agent took too long to answer (it may still be working)"),
        Ok(Err(e)) if format!("{e:#}").contains("not enrolled") => {
            bail!("that agent doesn't know this machine. Enroll again with a new ticket")
        }
        Ok(r) => r,
    }
}

fn hostname_hint() -> String {
    std::fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()).unwrap_or_else(|_| "controller".into())
}

/// Send a request to an enrolled *node* (an agent-list entry that points at a node).
pub async fn ask_node(home: &Home, name: &str, req: OwnerReq, download: Option<&Path>) -> Result<OwnerResp> {
    let a = home.agent_ref(name)?;
    let ep = ctl_endpoint(home).await?;
    let r = node::owner_call(&ep, &target(&a)?, &req, None, download, Duration::from_secs(1800)).await;
    ep.close().await;
    r
}

// ---------------------------------------------------------------- pairing a desktop with a server

const PAIR_PREFIX: &str = "bbpair1-";

#[derive(Serialize, Deserialize)]
pub struct Pairing {
    /// The public key everything is encrypted to.
    pub k: String,
    /// A one-time ticket for this desktop's agent to use the server's node.
    pub a: String,
    /// A one-time ticket for this desktop's controller to manage the server.
    pub c: String,
    /// The server's name.
    pub n: String,
    /// Where to find the server when it can't be found by itself (LANs).
    #[serde(default)]
    pub addr: Option<String>,
}

/// `bb server`: one code that connects a desktop to this server (valid 24 hours, works once each).
pub fn make_pair_code(home: &Home) -> Result<String> {
    let cfg = home.node_cfg()?;
    let ident = cfg.identity.clone().context("this server has no key; run `bb server` to set it up")?;
    let k = bb_core::crypto::recipient_from_identity_file(&ident)?;
    let p = Pairing { k, a: make_ticket(home)?, c: make_ticket(home)?, n: cfg.name.clone(), addr: std::env::var("BB_PAIR_ADDR").ok().filter(|a| !a.is_empty()) };
    Ok(format!("{PAIR_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&p)?)))
}

pub fn parse_pair_code(code: &str) -> Result<Pairing> {
    let body = code.trim().strip_prefix(PAIR_PREFIX).context("that isn't a server code (they start with bbpair1-). Run the install command on your server to get one.")?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body.trim()).context("the code is damaged; copy all of it")?;
    serde_json::from_slice(&raw).context("the code is damaged; copy all of it")
}
