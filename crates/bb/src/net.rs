//! M2 transport: a controller talks to an agent over iroh. Both sides authenticate by
//! node ID: an agent only answers node IDs it has enrolled, and enrolling takes a
//! one-time ticket made on the agent.

use crate::home::{self, AgentRef, Controller, Home};
use crate::node::{self, Node, NodeStatus, OwnerReq, OwnerResp};
use crate::sched;
use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use bb_core::ops::{self, BackupSummary, CopyStatus, RestoreKind, RestoreSummary};
use bb_core::store;
use iroh::endpoint::{presets, Connection};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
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
    Backup {
        item: String,
    },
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
    Files {
        item: String,
        op: FilesOp,
    },
    /// Look for an app on this computer (where its data is).
    Detect {
        plugin: String,
    },
    /// Start protecting something new (takes effect at once; no restart).
    AddItem(NewItem),
    /// Change an item: its schedule (`every_secs: Some(None)` = only when asked), file watching,
    /// and (from 0.3) where its data is and, for file sets, what is in them. Only fields given change.
    Edit {
        item: String,
        every_secs: Option<Option<u64>>,
        watch: Option<bool>,
        #[serde(default)]
        change: ItemChange,
    },
    /// Stop backing an item up from this agent (its copies on friends are deleted separately).
    /// When backups go to a node, the item stays listed (not backed up) through the 6-hour
    /// undo window so it can be brought back with `Resume`.
    Remove {
        item: String,
    },
    /// Undo `Remove` within the window: back it up again.
    Resume {
        item: String,
    },
    /// Take over what another computer protected (from 0.5).
    Adopt {
        items: Vec<crate::fleet::SetupItem>,
    },
    /// An item that is waiting for its files: start backing up what is here instead (from 0.5).
    UseHere {
        item: String,
    },
    /// The repositories of a GitHub account, for choosing which to back up. Answers `Text` with
    /// a JSON list of `[name, private]`. `item` names an existing item whose saved account and
    /// token are used where none is given.
    GithubRepos {
        item: Option<String>,
        account: Option<String>,
        token: Option<String>,
    },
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
    /// The app runs in this Docker container (its data folder is on this machine): restores
    /// stop and start the container instead of a systemd service.
    #[serde(default)]
    pub docker: Option<String>,
    /// GitHub: the account (or organisation) whose repositories to keep, and an optional token
    /// (stored only on this machine, never in the backup).
    #[serde(default)]
    pub github_account: Option<String>,
    #[serde(default)]
    pub github_token: Option<String>,
    /// GitHub: only these repositories (`owner/name`). Empty or missing: all of them.
    #[serde(default)]
    pub github_repos: Option<Vec<String>>,
    /// There is a backup of this from an earlier computer: don't back up until its files are back.
    #[serde(default)]
    pub await_restore: bool,
    /// Only the files directly in the folder.
    #[serde(default)]
    pub shallow: bool,
}

/// The rest of what can be changed about an item after it was added.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ItemChange {
    /// Its data folder (`Some(None)` = the plugin's default).
    #[serde(default)]
    pub data_dir: Option<Option<std::path::PathBuf>>,
    /// `host`, `lxc:<name>` or `docker:<name>` (`Some(None)` = this machine).
    #[serde(default)]
    pub target: Option<Option<String>>,
    /// Git servers: `tips` or `full`.
    #[serde(default)]
    pub repos: Option<String>,
    /// File sets: what to back up, what to leave out, the per-file limit (MB), priority.
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    #[serde(default)]
    pub exclude: Option<Vec<String>>,
    #[serde(default)]
    pub max_file_mb: Option<Option<u64>>,
    #[serde(default)]
    pub priority: Option<u8>,
    /// GitHub: a new account, or token (empty: forget the token).
    #[serde(default)]
    pub github_account: Option<String>,
    #[serde(default)]
    pub github_token: Option<String>,
    /// GitHub: the chosen repositories (empty: all of them).
    #[serde(default)]
    pub github_repos: Option<Vec<String>>,
}

impl ItemChange {
    pub fn is_empty(&self) -> bool {
        self.github_account.is_none()
            && self.github_token.is_none()
            && self.github_repos.is_none()
            && self.data_dir.is_none()
            && self.target.is_none()
            && self.repos.is_none()
            && self.paths.is_none()
            && self.exclude.is_none()
            && self.max_file_mb.is_none()
            && self.priority.is_none()
    }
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
    /// The owner stopped protecting it; it is kept listed for the undo window only.
    #[serde(default)]
    pub stopped: bool,
    /// Whether "back up shortly after a change" can work for it (see `ItemSpec::watchable`).
    #[serde(default)]
    pub watchable: bool,
    /// The schedule as configured, so the page can show what it is set to.
    #[serde(default)]
    pub every_secs: Option<u64>,
    #[serde(default)]
    pub watch: bool,
    /// How it is set up (folder, container, file-set paths ...), so the page can show and edit it.
    #[serde(default)]
    pub cfg: Option<home::ItemCfg>,
    /// GitHub: the account, and whether a token is stored (the token itself never leaves).
    #[serde(default)]
    pub github: Option<serde_json::Value>,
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
        /// Its server couldn't be asked; what is shown about copies is from the last time.
        #[serde(default)]
        server_error: Option<String>,
        /// What is being backed up right now.
        #[serde(default)]
        running: Option<String>,
        /// How far that one is in being sent to the server (none while it is still read).
        #[serde(default)]
        progress: Option<Progress>,
        /// Backups that are due and wait for the running one.
        #[serde(default)]
        waiting: Vec<String>,
    },
    Health(Vec<crate::sched::ItemHealth>),
    Text(String),
    Found(Vec<crate::detect::Found>),
    Backup(BackupSummary),
    Restore(RestoreSummary),
    Err(String),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

/// What the running backup is doing, for whoever asks meanwhile.
#[derive(Debug, Default)]
struct Live {
    /// The upload under way: its size and how much has gone.
    upload: Option<(u64, Arc<AtomicU64>)>,
    waiting: Vec<String>,
    /// Due by the schedule, behind the one it is running.
    due: Vec<String>,
}

/// Takes its item off the waiting list, also when the request is given up on.
struct Waiting<'a>(&'a std::sync::Mutex<Live>, &'a str);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut live = self.0.lock().unwrap();
        if let Some(i) = live.waiting.iter().position(|w| w == self.1) {
            live.waiting.remove(i);
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct EnrollReq {
    token: String,
    name: String,
    /// "controller" (default) or "agent" (an agent linking itself to a node).
    #[serde(default = "default_kind")]
    kind: String,
    /// An agent linking itself can hand over a controller ticket of its own, so the page that
    /// made the command can finish adding it without the person pasting a code back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    back: Option<String>,
}

/// An agent that redeemed one of this node's machine codes and left a ticket for the owner.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Join {
    token: String,
    name: String,
    back: String,
    at: u64,
}

fn joins(home: &Home) -> Vec<Join> {
    let now = home::now();
    let v: Vec<Join> = std::fs::read(home.0.join("joins.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    v.into_iter()
        .filter(|j| j.at + TICKET_TTL_SECS > now)
        .collect()
}

/// Has the machine given `code` (a machine ticket made here) connected yet? Returns its host
/// name and the ticket it left for the owner. Kept until it expires: the machine may still be
/// starting when the owner first asks, and the ticket itself only works once anyway.
pub fn find_join(home: &Home, code: &str) -> Result<Option<(String, String)>> {
    let (_, token) = parse_ticket(code)?;
    Ok(joins(home)
        .into_iter()
        .find(|j| j.token == token)
        .map(|j| (j.name, j.back)))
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

/// In a long-running controller (`bb ui`), one endpoint is kept and reused for every request
/// instead of starting a new one (with its relay and discovery setup) each time.
static SHARED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static SHARED_EP: tokio::sync::Mutex<Option<(String, Endpoint)>> =
    tokio::sync::Mutex::const_new(None);

pub fn use_shared_endpoint() {
    SHARED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// The controller endpoint for one request; `done` must be called with it afterwards.
pub(crate) async fn ctl_ep(home: &Home) -> Result<Endpoint> {
    if !SHARED.load(std::sync::atomic::Ordering::SeqCst) {
        return ctl_endpoint(home).await;
    }
    let key = home.controller_key()?;
    let id = key.public().to_string();
    let mut g = SHARED_EP.lock().await;
    if let Some((k, ep)) = g.as_ref() {
        if *k == id {
            return Ok(ep.clone());
        }
    }
    // First use, or this install's controller identity changed (it just got an agent role).
    let ep = endpoint_with(home, vec![], key).await?;
    if let Some((_, old)) = g.replace((id, ep.clone())) {
        old.close().await;
    }
    Ok(ep)
}

/// Finish with an endpoint from `ctl_ep` (closes it unless it is the shared one).
pub(crate) async fn ctl_done(ep: Endpoint) {
    if !SHARED.load(std::sync::atomic::Ordering::SeqCst) {
        ep.close().await;
    }
}

async fn endpoint_with(
    _home: &Home,
    alpns: Vec<Vec<u8>>,
    key: iroh::SecretKey,
) -> Result<Endpoint> {
    bind_endpoint(key, alpns, "BB_BIND").await
}

/// `bind_env` names the variable that may fix the listen address.
pub(crate) async fn bind_endpoint(
    key: iroh::SecretKey,
    alpns: Vec<Vec<u8>>,
    bind_env: &str,
) -> Result<Endpoint> {
    let b = if std::env::var_os("BB_LOCAL").is_some() {
        Endpoint::builder(presets::Minimal)
    } else {
        Endpoint::builder(presets::N0)
    };
    let mut b = b.secret_key(key).alpns(alpns);
    // A fixed listen address (BB_BIND=ip:port) for LANs and tests where nothing can discover us.
    if let Ok(a) = std::env::var(bind_env) {
        b = b
            .bind_addr(a.as_str())
            .map_err(|e| anyhow::anyhow!("{bind_env} `{a}`: {e}"))?;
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
    /// Who may manage this computer, kept in step with its server.
    follow: Arc<crate::fleet::Follow>,
    /// What the server last said, for when it can't be asked.
    last_node: Arc<std::sync::Mutex<Option<NodeStatus>>>,
    running: Arc<std::sync::Mutex<Option<String>>>,
    live: Arc<std::sync::Mutex<Live>>,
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
    if home.config()?.roles.iter().any(|r| r == "extra") {
        return crate::extra::run(Arc::new(home)).await;
    }
    // Another server may have taken this one's place while it was off.
    if home.config()?.roles.iter().any(|r| r == "node") {
        match crate::extra::check_replaced(&home).await {
            Ok(true) => return crate::extra::run(Arc::new(home)).await,
            Ok(false) => {}
            Err(e) => eprintln!("couldn't check on the other servers: {e:#}"),
        }
    }
    if let Err(e) = protect_from_server(&home) {
        eprintln!("this server can't protect anything of its own yet: {e:#}");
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
        alpns.extend([
            node::OWNER_ALPN.to_vec(),
            node::PEER_ALPN.to_vec(),
            node::JOIN_ALPN.to_vec(),
            crate::fleet::REGAIN_ALPN.to_vec(),
        ]);
    }
    // Scratch files left by a crash may hold decrypted data: clear them before anything else.
    home::clear_dir(&home.0.join("scratch"));
    if is_node {
        let store = home.node_cfg()?.store;
        home::clear_dir(&store.join("scratch"));
        home::clear_dir(&store.join("fetch")); // older versions kept fetched copies here
    }
    let ep = endpoint(&home, alpns).await?;
    let follow = crate::fleet::Follow::new(home.clone(), ep.clone());
    if agent {
        follow.spawn();
    }
    let mut rb = Router::builder(ep.clone()).accept(
        ENROLL_ALPN,
        Enroll {
            home: home.clone(),
            lock: Arc::new(tokio::sync::Mutex::new(())),
        },
    );
    rb = rb.accept(
        crate::update::UPDATE_ALPN,
        crate::update::UpdateHandler(home.clone(), follow.clone()),
    );
    crate::update::spawn_settle(home.clone());
    let mut local_node = None;
    if is_node {
        let n = Node::new(home.clone(), ep.clone());
        node::spawn_background(n.clone());
        crate::extra::spawn_main(home.clone());
        rb = rb
            .accept(node::OWNER_ALPN, node::OwnerHandler(n.clone()))
            .accept(node::PEER_ALPN, node::PeerHandler(n.clone()))
            .accept(node::JOIN_ALPN, node::JoinHandler(n.clone()))
            .accept(
                crate::fleet::REGAIN_ALPN,
                crate::fleet::RegainHandler(n.clone()),
            );
        local_node = Some(n);
    }
    // Automatic updates wait for these to be free before restarting.
    let mut busy: Vec<crate::update::Busy> = vec![];
    if let Some(n) = &local_node {
        busy.push(n.lock.clone());
    }
    if agent {
        let ctl = Ctl {
            home: home.clone(),
            ep: ep.clone(),
            node: local_node,
            follow,
            last_node: Arc::default(),
            running: Arc::default(),
            live: Arc::default(),
            busy: Arc::new(tokio::sync::Mutex::new(())),
        };
        // The agent's lock first: a backup holds it and then waits for the node's (the put syncs),
        // so taking them in any other order could leave both waiting for ever.
        busy.insert(0, ctl.busy.clone());
        spawn_scheduler(ctl.clone());
        rb = rb.accept(CTL_ALPN, ctl);
    }
    crate::update::spawn_auto(home.clone(), ep.id().to_string(), busy);
    let router = rb.spawn();
    println!(
        "running roles: {}. node id: {}",
        cfg.roles.join(", "),
        ep.id()
    );
    for a in ep.bound_sockets() {
        println!("listening on {a}");
    }
    // Let this computer's own controller (`bb ui`) find us without any relay or ticket.
    if let Some(a) = ep.bound_sockets().into_iter().find(|a| a.is_ipv4()) {
        let _ = std::fs::write(home.0.join("local-addr"), format!("127.0.0.1:{}", a.port()));
    }
    // Stop cleanly on Ctrl-C and on the service manager's SIGTERM.
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        r = tokio::signal::ctrl_c() => r?,
        _ = term.recv() => {}
    }
    // Don't hang on a peer that won't say goodbye.
    let _ = tokio::time::timeout(Duration::from_secs(3), router.shutdown()).await;
    Ok(())
}

/// A server can protect things itself (GitHub, an app running on it), not only keep what
/// other computers send: give it an agent that stores into its own node. Servers set up by an
/// earlier version get it when they start after updating.
fn protect_from_server(home: &Home) -> Result<()> {
    let cfg = home.config()?;
    let has = |r: &str| cfg.roles.iter().any(|x| x == r);
    if !has("node") || has("extra") {
        return Ok(());
    }
    let id = home.secret_key()?.public().to_string();
    if let Some(a) = &cfg.agent {
        // Back as the server after standing by as an extra: its own agent carries on.
        if !has("agent") && a.node.as_ref().is_some_and(|n| n.id == id) {
            home.edit_config(|cfg| {
                cfg.roles.push("agent".into());
                Ok(())
            })?;
        }
        return Ok(());
    }
    // Without the group key (a node set up by hand) nothing could be encrypted.
    let Some(identity) = cfg.node.as_ref().and_then(|n| n.identity.clone()) else {
        return Ok(());
    };
    let recipient = bb_core::crypto::recipient_from_identity_file(&identity)?;
    let store = home.0.join("unused");
    home.edit_config(|cfg| {
        cfg.agent = Some(home::AgentCfg {
            store,
            recipient,
            node: Some(home::NodeRef { id, addr: None }),
            identity: None,
            items: vec![],
        });
        cfg.roles.push("agent".into());
        Ok(())
    })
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
        // Authenticate by node ID before reading a single byte. Agents linked to a node on this
        // install are listed too, but they may not manage this machine's agent role.
        if !self.follow.allowed(&peer).await {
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
    /// One automatic test restore, if one is due: fetch the backup the way a restore would,
    /// decrypt and unpack it, and run the app's own integrity checks. Nothing live is touched.
    async fn verify_one(&self) {
        let Ok(cfg) = self.home.agent_cfg() else {
            return;
        };
        let runs = sched::load(&self.home);
        let st = self.last_node.lock().unwrap().clone();
        let size = |n: &str| {
            st.as_ref()?
                .items
                .iter()
                .find(|c| c.name == n)?
                .state
                .current
                .as_ref()
                .map(|c| c.size)
        };
        let now = home::now();
        let Some(it) = cfg.items.iter().find(|i| {
            runs.get(&i.name)
                .is_some_and(|r| sched::verify_due(i, r, size(&i.name), now))
        }) else {
            return;
        };
        if cfg.node.is_none() && cfg.identity.is_none() {
            return; // nothing here can decrypt
        }
        let r = self
            .restore(&cfg, &it.name, RestoreKind::Verify, Which::Current)
            .await;
        if let Err(e) = r {
            let e = format!("{e:#}");
            eprintln!("test restore of `{}`: {e}", it.name);
            if e.contains("doesn't hold the group key") {
                // This server can't decrypt for us: not a fault, and not worth asking hourly.
                sched::update(&self.home, &it.name, |r| {
                    r.verify_try = Some(now + 7 * 86400);
                });
            } else {
                sched::record_verify_failed(&self.home, &it.name, &e);
            }
        }
    }

    async fn handle(&self, req: Req) -> Resp {
        match self.handle_inner(req).await {
            Ok(r) => r,
            Err(e) => Resp::Err(format!("{e:#}")),
        }
    }

    /// Talk to this agent's node: in-process if it is on this install, else over iroh.
    async fn node_call(
        &self,
        link: &home::NodeRef,
        req: OwnerReq,
        upload: Option<&Path>,
        download: Option<&Path>,
    ) -> Result<OwnerResp> {
        if link.id == self.ep.id().to_string() {
            let n = self
                .node
                .as_ref()
                .context("the node role isn't running here")?;
            let mut out = None;
            let r = node::owner_local(n, req, upload, &mut out, node::Caller::Local).await?;
            if let Some(src) = out {
                let copied = download.map(|dst| std::fs::copy(&src, dst));
                if node::is_scratch_blob(&src) {
                    let _ = std::fs::remove_file(&src); // a decrypted or fetched scratch copy never stays behind
                }
                if let Some(c) = copied {
                    c?;
                }
            }
            return Ok(r);
        }
        let id: EndpointId = link.id.parse().context("bad node id")?;
        let mut addr = EndpointAddr::new(id);
        if let Some(s) = &link.addr {
            addr = addr.with_ip_addr(s.parse().with_context(|| format!("bad address {s}"))?);
        }
        node::owner_call(
            &self.ep,
            &addr,
            &req,
            upload,
            download,
            Duration::from_secs(1800),
        )
        .await
    }

    async fn handle_inner(&self, req: Req) -> Result<Resp> {
        let cfg = self
            .home
            .agent_cfg()
            .context("this machine runs no agent")?;
        match req {
            Req::Status => self.status(&cfg).await,
            Req::Health => Ok(Resp::Health(sched::health(&self.home, &cfg.items))),
            Req::Backup { item } => Ok(Resp::Backup(self.run_backup(&item).await?)),
            Req::Restore { item, kind, which } => {
                Ok(Resp::Restore(self.restore(&cfg, &item, kind, which).await?))
            }
            Req::Detect { plugin } => Ok(Resp::Found(
                tokio::task::spawn_blocking(move || crate::detect::detect(&plugin)).await?,
            )),
            Req::AddItem(n) => {
                let home = self.home.clone();
                Ok(Resp::Text(
                    tokio::task::spawn_blocking(move || add_item(&home, n)).await??,
                ))
            }
            Req::Edit {
                item,
                every_secs,
                watch,
                change,
            } => {
                let home = self.home.clone();
                Ok(Resp::Text(
                    tokio::task::spawn_blocking(move || {
                        edit_item(&home, &item, every_secs, watch, change)
                    })
                    .await??,
                ))
            }
            Req::Remove { item } => {
                let home = self.home.clone();
                Ok(Resp::Text(
                    tokio::task::spawn_blocking(move || remove_item(&home, &item)).await??,
                ))
            }
            Req::Resume { item } => {
                let home = self.home.clone();
                Ok(Resp::Text(
                    tokio::task::spawn_blocking(move || resume_item(&home, &item)).await??,
                ))
            }
            Req::Adopt { items } => {
                let home = self.home.clone();
                Ok(Resp::Text(
                    tokio::task::spawn_blocking(move || crate::fleet::adopt(&home, items))
                        .await??,
                ))
            }
            Req::UseHere { item } => {
                restored(&self.home, &item)?;
                Ok(Resp::Text(format!(
                    "`{item}` is backed up from what's on this computer now. The earlier backup is replaced by the next one."
                )))
            }
            Req::GithubRepos {
                item,
                account,
                token,
            } => {
                let dir =
                    item.map(|i| check_item_name(&i).map(|()| crate::github::dir(&self.home, &i)));
                let dir = dir.transpose()?;
                let list = tokio::task::spawn_blocking(move || {
                    crate::github::choices(dir.as_deref(), account.as_deref(), token.as_deref())
                })
                .await??;
                Ok(Resp::Text(serde_json::to_string(&list)?))
            }
            Req::Files { item, op } => {
                let it = cfg
                    .items
                    .iter()
                    .find(|i| i.name == item)
                    .with_context(|| format!("this agent has no item `{item}`"))?;
                ensure!(it.plugin == "files", "`{item}` isn't a loose-file set");
                let (home, set, fcfg) = (
                    self.home.clone(),
                    item.clone(),
                    it.files.clone().context("set has no paths")?,
                );
                let text =
                    tokio::task::spawn_blocking(move || files_op(&home, &set, &fcfg, op)).await??;
                Ok(Resp::Text(text))
            }
        }
    }

    async fn status(&self, cfg: &home::AgentCfg) -> Result<Resp> {
        let health = sched::health(&self.home, &cfg.items);
        let attention = sched::attention(&health);
        let version = crate::version::current().to_string();
        let running = self.running.lock().unwrap().clone();
        let (progress, waiting) = {
            let live = self.live.lock().unwrap();
            let p = live.upload.as_ref().map(|(total, done)| Progress {
                done: done.load(Relaxed).min(*total),
                total: *total,
            });
            let mut waiting = live.waiting.clone();
            waiting.extend(live.due.iter().cloned());
            (p, waiting)
        };
        let Some(link) = cfg.node.clone() else {
            let watch: Vec<bool> = cfg
                .items
                .iter()
                .map(|i| i.spec(&self.home).watchable())
                .collect();
            let (cfg2, home) = (cfg.items.clone(), cfg.store.clone());
            let agent_home = Home(self.home.0.clone());
            let items = tokio::task::spawn_blocking(move || {
                cfg2.iter()
                    .zip(watch)
                    .map(|(i, w)| ItemStatus {
                        name: i.name.clone(),
                        plugin: i.plugin.clone(),
                        copy: ops::copy_status(&i.name, &home),
                        node: None,
                        stopped: i.is_stopped(),
                        watchable: w && i.plugin != crate::github::PLUGIN,
                        every_secs: i.every_secs,
                        watch: i.watch,
                        cfg: Some(i.clone()),
                        github: crate::github::info(&agent_home, i),
                    })
                    .collect::<Vec<_>>()
            })
            .await?;
            return Ok(Resp::Status {
                version,
                can_restore: cfg.identity.is_some(),
                items,
                warnings: vec![],
                attention,
                health,
                server_error: None,
                running,
                progress,
                waiting,
            });
        };
        let asked = tokio::time::timeout(
            Duration::from_secs(20),
            self.node_call(&link, OwnerReq::Status, None, None),
        )
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("the node took too long to answer")));
        let (st, server_error) = match asked {
            Ok(OwnerResp::Status(s)) => {
                *self.last_node.lock().unwrap() = Some(s.clone());
                (s, None)
            }
            // The schedule and health here are still worth showing.
            r => {
                let e = match r {
                    Err(e) => format!("{e:#}"),
                    Ok(OwnerResp::Err(e)) => e,
                    Ok(_) => "unexpected answer from the node".into(),
                };
                let last = self.last_node.lock().unwrap().clone();
                (last.unwrap_or_default(), Some(e))
            }
        };
        let mut warnings = st.warnings.clone();
        for i in &cfg.items {
            if let Some(p) = st
                .items
                .iter()
                .find(|c| c.name == i.name)
                .and_then(|c| c.state.pinned.as_ref())
            {
                let days = home::now().saturating_sub(p.created_unix) / 86400;
                if days >= 30 {
                    warnings.push(format!("`{}` has been pinned for {days} days. Unpin it when the risky change is over", i.name));
                }
            }
        }
        Ok(Resp::Status {
            version,
            can_restore: cfg.identity.is_some() || st.has_key,
            items: cfg
                .items
                .iter()
                .map(|i| node_item_status(i, &st, &self.home))
                .collect(),
            warnings,
            attention,
            health,
            server_error,
            running,
            progress,
            waiting,
        })
    }

    /// An extra server that took over may not have had our last upload, so send the set again.
    async fn resend_after_takeover(&self, link: &home::NodeRef, item: &str) {
        let Ok(OwnerResp::Ok { note }) = self.node_call(link, OwnerReq::Epoch, None, None).await
        else {
            return;
        };
        let dir = self.home.0.join("files");
        let seen = dir.join(format!("{item}.server"));
        let before = std::fs::read_to_string(&seen).unwrap_or_else(|_| "0".into());
        if before != note && bb_core::files::mark_unsent(&dir, item).is_ok() {
            let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(seen, note));
        }
    }

    /// Back up one item now, to the folder or the node. Shared by the controller and the scheduler.
    pub async fn run_backup(&self, item: &str) -> Result<BackupSummary> {
        self.live.lock().unwrap().waiting.push(item.to_string());
        let queued = Waiting(&self.live, item);
        let _g = self.busy.lock().await;
        drop(queued);
        // Not a failed backup: nothing is wrong, it is waiting for the owner.
        ensure!(
            !self
                .home
                .agent_cfg()?
                .items
                .iter()
                .any(|i| i.name == item && i.await_restore),
            "Get your files back first: `{item}` has a backup from before, and backing up now would replace it with what is on this computer. Restore it, or choose to start from what is here"
        );
        *self.running.lock().unwrap() = Some(item.to_string());
        let r = self.backup_inner(item).await;
        *self.running.lock().unwrap() = None;
        self.live.lock().unwrap().upload = None;
        sched::record_backup(&self.home, item, &r);
        r
    }

    async fn backup_inner(&self, item: &str) -> Result<BackupSummary> {
        let cfg = self.home.agent_cfg()?;
        let it = cfg
            .items
            .iter()
            .find(|i| i.name == item)
            .cloned()
            .with_context(|| format!("this agent has no item `{item}`"))?;
        ensure!(!it.is_stopped(), "`{item}` is no longer protected (it is being removed from friends). Undo that first to back it up again");
        let rec = bb_core::crypto::parse_recipient(&cfg.recipient)?;
        let mut notes = vec![];
        if it.plugin == crate::github::PLUGIN {
            // Bring the mirrors up to date first; if that fails, the last good backup stays.
            let d = crate::github::dir(&self.home, &it.name);
            notes = tokio::task::spawn_blocking(move || crate::github::sync(&d)).await??;
        }
        let spec = it.spec(&self.home);
        if let (Some(link), "files") = (&cfg.node, it.plugin.as_str()) {
            self.resend_after_takeover(link, &it.name).await;
        }
        let Some(link) = cfg.node.clone() else {
            let store = cfg.store.clone();
            let mut sum =
                tokio::task::spawn_blocking(move || ops::backup(&spec, &store, &rec)).await??;
            sum.notes.extend(notes);
            return Ok(sum);
        };
        let scratch = self.home.0.join("scratch");
        std::fs::create_dir_all(&scratch)?;
        let tmp = home::TempFile::new(scratch.join(format!(
            "{}.{}.tmp",
            store::item_key(&it.name),
            home::unique()
        )));
        let (spec2, tmp2) = (spec.clone(), tmp.path().to_path_buf());
        // What the server holds now, to skip an upload that would change nothing.
        let held = match bb_core::changes::last(&spec.state_dir, &it.name) {
            Some(_) => match self.node_call(&link, OwnerReq::Status, None, None).await {
                Ok(OwnerResp::Status(st)) => st
                    .items
                    .iter()
                    .find(|c| c.name == it.name)
                    .and_then(|c| c.state.current.as_ref())
                    .map(|c| c.sha256.clone()),
                _ => None,
            },
            None => None,
        };
        let mut sum = tokio::task::spawn_blocking(move || {
            ops::snapshot_file(&spec2, &rec, &tmp2, held.as_deref())
        })
        .await??;
        sum.notes.extend(notes);
        if !sum.has_blob() {
            return Ok(sum); // unchanged or held: nothing is sent, friends' copies stay as they are
        }
        let low = it.plugin == "files" && it.files.as_ref().is_none_or(|f| f.priority == 0);
        let put = OwnerReq::Put {
            item: it.name.clone(),
            sha256: sum.sha256.clone(),
            size: sum.size,
            low,
        };
        let sent = Arc::new(AtomicU64::new(0));
        // To a server on this same computer it is only a local copy: nothing to watch.
        if link.id != self.ep.id().to_string() {
            self.live.lock().unwrap().upload = Some((sum.size, sent.clone()));
        }
        let upload = self.node_call(&link, put, Some(tmp.path()), None);
        match node::MOVED.scope(sent, upload).await? {
            OwnerResp::Ok { note } => {
                eprintln!("{}: {note}", it.name);
            }
            OwnerResp::Err(e) => bail!("the node refused the backup: {e}"),
            _ => bail!("unexpected answer from the node"),
        }
        bb_core::files::mark_sent(&self.home.0.join("files"), &it.name)?;
        Ok(sum)
    }

    async fn restore(
        &self,
        cfg: &home::AgentCfg,
        item: &str,
        kind: RestoreKind,
        which: Which,
    ) -> Result<RestoreSummary> {
        ensure!(
            which == Which::Current || cfg.node.is_some(),
            "pinned copies and undeletes need a node; this agent backs up to a folder"
        );
        // Never at the same time as a backup of the same agent (a watched backup could
        // otherwise snapshot a half-restored folder).
        let _g = self.busy.lock().await;
        // "~/..." means this computer's home folder (the page can't know it for other machines).
        let kind = match kind {
            RestoreKind::Extract(p) => RestoreKind::Extract(expand_home(&p)),
            k => k,
        };
        let it = cfg
            .items
            .iter()
            .find(|i| i.name == item)
            .cloned()
            .with_context(|| format!("this agent has no item `{item}`"))?;
        let spec = it.spec(&self.home);
        let verify = matches!(kind, RestoreKind::Verify);
        // Its files are back where they are backed up from.
        let home_again = match &kind {
            RestoreKind::InPlace => true,
            RestoreKind::Extract(p) => Some(p) == it.data_dir.as_ref(),
            _ => false,
        };
        let r = match (&cfg.node, &cfg.identity) {
            (None, None) => bail!("{NO_KEY}"),
            (None, Some(idp)) => {
                let (idp, store) = (idp.clone(), cfg.store.clone());
                tokio::task::spawn_blocking(move || {
                    ops::restore_item(&spec, &store, &ops::load_identity(&idp)?, kind)
                })
                .await??
            }
            (Some(link), ident) => {
                let scratch = self.home.0.join("scratch");
                std::fs::create_dir_all(&scratch)?;
                // May hold decrypted data: removed on every path out of here.
                let tmp = home::TempFile::new(scratch.join(format!(
                    "fetch.{}.{}.tmp",
                    store::item_key(&it.name),
                    home::unique()
                )));
                // With a key here we fetch the encrypted copy and decrypt locally; without one the
                // node (which holds the group key) decrypts and sends the plain snapshot over the
                // encrypted iroh connection.
                let plain = ident.is_none();
                if which == Which::Deleted {
                    // Still inside the 6-hour window: bring it back everywhere first.
                    match self
                        .node_call(
                            link,
                            OwnerReq::Undelete {
                                item: it.name.clone(),
                            },
                            None,
                            None,
                        )
                        .await?
                    {
                        OwnerResp::Ok { .. } => {}
                        OwnerResp::Err(e) => bail!("{e}"),
                        _ => bail!("unexpected answer from the node"),
                    }
                    let (home, name) = (self.home.clone(), it.name.clone());
                    tokio::task::spawn_blocking(move || resume_item(&home, &name)).await??;
                }
                let pinned = which == Which::Pinned;
                let req = if plain {
                    OwnerReq::GetPlain {
                        item: it.name.clone(),
                        pinned,
                    }
                } else {
                    OwnerReq::Get {
                        item: it.name.clone(),
                        pinned,
                    }
                };
                let got = self.node_call(link, req, None, Some(tmp.path())).await;
                let (sha, size) = match got? {
                    OwnerResp::Blob { sha256, size } => (sha256, size),
                    OwnerResp::Err(e) => bail!("{e}"),
                    _ => bail!("unexpected answer from the node"),
                };
                let (tmp2, idp) = (tmp.path().to_path_buf(), ident.clone());
                let r = tokio::task::spawn_blocking(move || {
                    let (s, n) = store::sha256_file(&tmp2)?;
                    anyhow::ensure!(
                        s == sha && n == size,
                        "the copy the node sent does not match its hash; not using it"
                    );
                    match idp {
                        Some(p) => ops::restore_blob(&spec, &tmp2, &ops::load_identity(&p)?, kind),
                        None => ops::restore_plain(&spec, &tmp2, kind),
                    }
                })
                .await?;
                drop(tmp);
                r?
            }
        };
        if verify {
            sched::record_verify(&self.home, item);
        }
        if it.await_restore && home_again {
            restored(&self.home, item)?;
        }
        Ok(r)
    }
}

/// `~/x` -> this user's home folder.
fn expand_home(p: &Path) -> std::path::PathBuf {
    match (p.strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(h)) => Path::new(&h).join(rest),
        _ => p.to_path_buf(),
    }
}

/// An item's files are back (or the owner wants what is here): back it up again from now on.
fn restored(home: &Home, item: &str) -> Result<()> {
    home.edit_config(|cfg| {
        let a = cfg.agent.as_mut().context("this machine runs no agent")?;
        let it = a
            .items
            .iter_mut()
            .find(|i| i.name == item)
            .with_context(|| format!("no item `{item}`"))?;
        it.await_restore = false;
        Ok(())
    })
}

/// Item names: letters, digits, - and _, and not one of bb's own.
pub fn check_item_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "item names use letters, digits, - and _"
    );
    ensure!(
        !node::is_reserved(name),
        "names starting with __bb are bb's own; pick another name"
    );
    Ok(())
}

fn add_item(home: &Home, n: NewItem) -> Result<String> {
    check_item_name(&n.name)?;
    let mut files = None;
    if n.plugin == "files" {
        let paths = n
            .paths
            .clone()
            .filter(|p| !p.is_empty())
            .context("a file set needs at least one path")?;
        files = Some(bb_core::files::FileSetCfg {
            paths,
            ..Default::default()
        });
    } else {
        bb_core::Manifest::load(&n.plugin)?; // reject typos now, not at 3am
    }
    let mut data_dir = n.data_dir.clone();
    if n.plugin == crate::github::PLUGIN {
        ensure!(
            n.target
                .as_deref()
                .is_none_or(|t| t.is_empty() || t == "host"),
            "GitHub is backed up from this computer itself, not from a container"
        );
        let acct = n
            .github_account
            .as_deref()
            .context("which GitHub account?")?;
        crate::github::check_account(acct.trim().trim_start_matches('@'))?;
        ensure!(
            !home.agent_cfg()?.items.iter().any(|i| i.name == n.name),
            "there is already an item called `{}` on this computer",
            n.name
        );
        let d = crate::github::dir(home, &n.name);
        crate::github::configure(
            &d,
            Some(acct),
            n.github_token.as_deref(),
            n.github_repos.as_deref(),
        )?;
        data_dir = Some(d);
    }
    bb_core::exec::Target::from_opt(n.target.as_deref())?;
    crate::check_repos_mode(n.repos.as_deref())?;
    if let Some(d) = &n.docker {
        ensure!(
            !d.is_empty()
                && d.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
            "bad container name `{d}`"
        );
    }
    let name = n.name.clone();
    home.edit_config(|cfg| {
        let a = cfg.agent.as_mut().context("this machine runs no agent")?;
        ensure!(
            !a.items.iter().any(|i| i.name == n.name),
            "there is already an item called `{}` on this computer",
            n.name
        );
        let mut it = home::ItemCfg::new(&n.name, &n.plugin);
        it.data_dir = data_dir;
        it.target = n.target;
        it.files = files;
        it.every_secs = n.every_secs;
        it.watch = n.watch;
        it.await_restore = n.await_restore;
        it.shallow = n.shallow;
        it.repos_mode = n.repos.clone();
        it.hooks = n.docker.as_deref().map(bb_core::ops::HookOverride::docker);
        a.items.push(it);
        Ok(())
    })?;
    Ok(format!("Added `{name}`."))
}

fn edit_item(
    home: &Home,
    item: &str,
    every: Option<Option<u64>>,
    watch: Option<bool>,
    ch: ItemChange,
) -> Result<String> {
    let clean = |v: &[String]| -> Vec<String> {
        v.iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    if let Some(Some(t)) = &ch.target {
        bb_core::exec::Target::parse(t)?;
    }
    crate::check_repos_mode(ch.repos.as_deref())?;
    if let Some(Some(d)) = &ch.data_dir {
        ensure!(
            d.is_absolute(),
            "the folder must be a full path, like /var/lib/app"
        );
    }
    if let Some(p) = &ch.paths {
        ensure!(!clean(p).is_empty(), "a file set needs at least one path");
    }
    if let Some(Some(m)) = ch.max_file_mb {
        ensure!(m >= 1, "the per-file limit must be at least 1 MB");
    }
    let schedule_only = ch.is_empty();
    if ch.github_account.is_some() || ch.github_token.is_some() || ch.github_repos.is_some() {
        let it = home
            .agent_cfg()?
            .items
            .into_iter()
            .find(|i| i.name == item)
            .with_context(|| format!("no item `{item}`"))?;
        ensure!(
            it.plugin == crate::github::PLUGIN,
            "`{item}` isn't a GitHub item"
        );
        crate::github::configure(
            &crate::github::dir(home, item),
            ch.github_account.as_deref(),
            ch.github_token.as_deref(),
            ch.github_repos.as_deref(),
        )?;
    }
    home.edit_config(|cfg| {
        let a = cfg.agent.as_mut().context("this machine runs no agent")?;
        let it = a
            .items
            .iter_mut()
            .find(|i| i.name == item)
            .with_context(|| format!("no item `{item}`"))?;
        if let Some(e) = every {
            it.every_secs = e;
        }
        if let Some(w) = watch {
            it.watch = w;
        }
        let is_files = it.plugin == "files";
        if ch.paths.is_some()
            || ch.exclude.is_some()
            || ch.max_file_mb.is_some()
            || ch.priority.is_some()
        {
            ensure!(is_files, "`{item}` isn't a file set");
            let f = it.files.get_or_insert_with(Default::default);
            if let Some(p) = &ch.paths {
                f.paths = clean(p);
            }
            if let Some(x) = &ch.exclude {
                f.exclude = clean(x);
            }
            if let Some(m) = ch.max_file_mb {
                f.max_file_mb = m;
            }
            if let Some(p) = ch.priority {
                f.priority = p;
            }
        }
        if ch.data_dir.is_some() || ch.target.is_some() || ch.repos.is_some() {
            ensure!(!is_files, "a file set has paths, not a data folder");
        }
        if let Some(d) = &ch.data_dir {
            it.data_dir = d.clone();
        }
        if let Some(t) = &ch.target {
            it.target = t
                .clone()
                .filter(|t| t.trim() != "host" && !t.trim().is_empty());
        }
        if let Some(r) = &ch.repos {
            it.repos_mode = Some(r.clone());
        }
        Ok(())
    })?;
    Ok(if schedule_only {
        format!("Saved the schedule for `{item}`.")
    } else {
        format!("Saved the changes to `{item}`. The next backup uses them.")
    })
}

fn remove_item(home: &Home, item: &str) -> Result<String> {
    home.edit_config(|cfg| {
        let a = cfg.agent.as_mut().context("this machine runs no agent")?;
        let linked = a.node.is_some();
        let it = a.items.iter_mut().find(|i| i.name == item).with_context(|| format!("no item `{item}`"))?;
        if linked {
            // Friends keep it for 6 hours; keep it listed (not backed up) so it can be undone.
            it.stopped_at.get_or_insert(home::now());
            Ok(format!("`{item}` is no longer backed up from this computer. You can undo this for 6 hours."))
        } else {
            a.items.retain(|i| i.name != item);
            Ok(format!("`{item}` is no longer backed up from this computer."))
        }
    })
}

fn resume_item(home: &Home, item: &str) -> Result<String> {
    home.edit_config(|cfg| {
        let a = cfg.agent.as_mut().context("this machine runs no agent")?;
        let it = a
            .items
            .iter_mut()
            .find(|i| i.name == item)
            .with_context(|| {
                format!("`{item}` isn't on this computer any more; add it again with the same name")
            })?;
        it.stopped_at = None;
        Ok(format!("`{item}` is protected again."))
    })
}

/// Items stopped longer ago than the undo window are gone from friends; drop them here too.
fn expire_stopped(home: &Home) {
    let limit = store::DELETE_WINDOW_SECS + 600;
    let due = home.agent_cfg().is_ok_and(|a| {
        a.items.iter().any(|i| {
            i.stopped_at
                .is_some_and(|t| home::now().saturating_sub(t) > limit)
        })
    });
    if due {
        let _ = home.edit_config(|cfg| {
            if let Some(a) = cfg.agent.as_mut() {
                a.items.retain(|i| {
                    let gone = i
                        .stopped_at
                        .is_some_and(|t| home::now().saturating_sub(t) > limit);
                    if gone && i.plugin == crate::github::PLUGIN {
                        // Its token and mirrors go with it.
                        let _ = std::fs::remove_dir_all(crate::github::dir(home, &i.name));
                    }
                    !gone
                });
            }
            Ok(())
        });
    }
}

fn files_op(
    home: &Home,
    set: &str,
    cfg: &bb_core::files::FileSetCfg,
    op: FilesOp,
) -> Result<String> {
    use bb_core::files;
    let dir = home.0.join("files");
    let mut st = files::load_state(&dir, set);
    let mut confirmed = false;
    let text = match op {
        FilesOp::Preview => {
            let p = files::preview(set, cfg, &dir)?;
            let mut t = format!(
                "{} files, {:.1} MB would be backed up.\n",
                p.files,
                p.total as f64 / 1048576.0
            );
            for e in &p.largest {
                t.push_str(&format!(
                    "  largest: {} ({:.1} MB)\n",
                    e.path.display(),
                    e.size as f64 / 1048576.0
                ));
            }
            for e in &p.oversize {
                t.push_str(&format!(
                    "  SKIPPED (over the limit): {} ({:.1} MB)\n",
                    e.path.display(),
                    e.size as f64 / 1048576.0
                ));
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
            confirmed = true;
            "OK; the next backup goes ahead".into()
        }
    };
    files::save_state(&dir, set, &st)?;
    sched::clear_notes(home, set);
    if confirmed {
        sched::update(home, set, |r| r.held = None);
    }
    Ok(text)
}

/// Runs scheduled and watched backups. Checks every few seconds; what is due is decided from
/// the last success, so an agent that was off catches up as soon as it starts.
fn spawn_scheduler(ctl: Ctl) {
    tokio::spawn(async move {
        let tick: u64 = std::env::var("BB_SCHED_TICK")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(10);
        // Back up shortly after a change settles (quiet for 30s), but never more than once every 2 minutes.
        let quiet: u64 = std::env::var("BB_WATCH_QUIET")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(30);
        let gap: u64 = std::env::var("BB_WATCH_GAP")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(120);
        tokio::time::sleep(Duration::from_secs(2)).await;
        loop {
            expire_stopped(&ctl.home);
            if let Ok(cfg) = ctl.home.agent_cfg() {
                for it in cfg.items.iter().filter(|i| !i.is_stopped()) {
                    let now = home::now();
                    let mut run = sched::load(&ctl.home).remove(&it.name).unwrap_or_default();
                    let watchable = it.spec(&ctl.home).watchable();
                    let mut go = sched::due(it, &run, now, watchable);
                    let mut fp = None;
                    if !go && it.watch && watchable && run.held.is_none() && run.fails == 0 {
                        let spec = it.spec(&ctl.home);
                        if let Ok(Ok(f)) =
                            tokio::task::spawn_blocking(move || ops::fingerprint(&spec)).await
                        {
                            go = sched::watch_ready(&mut run, &f, now, quiet)
                                && now.saturating_sub(run.last_ok.unwrap_or(0)) >= gap;
                            let (w, c) = (run.watch_fp.clone(), run.watch_changed_at);
                            sched::update(&ctl.home, &it.name, |r| {
                                r.watch_fp = w;
                                r.watch_changed_at = c;
                            });
                            fp = Some(f);
                        }
                    }
                    if go {
                        // Say which others are due too: they run after this one.
                        let runs = sched::load(&ctl.home);
                        let due = cfg
                            .items
                            .iter()
                            .filter(|o| !o.is_stopped() && !o.await_restore && o.name != it.name)
                            .filter(|o| {
                                let r = runs.get(&o.name).cloned().unwrap_or_default();
                                sched::due(o, &r, now, o.spec(&ctl.home).watchable())
                            })
                            .map(|o| o.name.clone())
                            .collect();
                        ctl.live.lock().unwrap().due = due;
                        match ctl.run_backup(&it.name).await {
                            Ok(s) => {
                                if s.outcome != ops::Outcome::Unchanged {
                                    eprintln!(
                                        "scheduled backup of `{}`: {}",
                                        it.name,
                                        s.outcome.as_str()
                                    );
                                }
                                if let Some(f) = fp {
                                    sched::update(&ctl.home, &it.name, |r| r.backed_fp = Some(f));
                                }
                            }
                            Err(e) => eprintln!("scheduled backup of `{}` failed: {e:#}", it.name),
                        }
                        ctl.live.lock().unwrap().due.clear();
                    }
                }
            }
            ctl.verify_one().await;
            tokio::time::sleep(Duration::from_secs(tick)).await;
        }
    });
}

const NO_KEY: &str = "this agent holds no decryption key and isn't linked to a node that can decrypt for it. \
                 Link a node (`bb agent link-node`) whose node holds the key, or on a single box add `identity = \"<file>\"` to the agent config";

fn node_item_status(i: &home::ItemCfg, st: &NodeStatus, home: &Home) -> ItemStatus {
    let c = st.items.iter().find(|c| c.name == i.name);
    let now = home::now();
    let copy = match c.and_then(|c| c.state.current.as_ref()) {
        Some(m) => CopyStatus {
            item: i.name.clone(),
            size: Some(m.size),
            sha256: Some(m.sha256.clone()),
            age_secs: Some(now.saturating_sub(m.created_unix)),
            error: None,
        },
        None => CopyStatus {
            item: i.name.clone(),
            size: None,
            sha256: None,
            age_secs: None,
            error: None,
        },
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
        stopped: i.is_stopped(),
        watchable: i.plugin != crate::github::PLUGIN && i.spec(home).watchable(),
        every_secs: i.every_secs,
        watch: i.watch,
        cfg: Some(i.clone()),
        github: crate::github::info(home, i),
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
        let home = self.home.clone();
        let peer = peer.to_string();
        home.clone().locked(move || {
            let mut tickets = home.tickets();
            let Some(pos) = tickets.iter().position(|t| t.token == req.token) else {
                bail!("this ticket doesn't work: it was already used, it expired, or it was never made here");
            };
            let t = tickets.remove(pos); // one use only
            home.save_tickets(&tickets)?;
            // The ticket, not the machine redeeming it, decides how much it may do.
            let kind = match (req.kind.as_str(), t.allows_controller()) {
                ("agent", _) => "agent",
                (_, true) => "controller",
                _ => bail!("this code only lets a machine back up here; it can't be used to manage this machine"),
            };
            let mut cs = home.controllers();
            cs.retain(|c| c.id != peer);
            cs.push(Controller { id: peer.clone(), name: req.name.clone(), kind: kind.into(), machine: None, via_server: false });
            home.save_controllers(&cs)?;
            crate::fleet::welcome_back(&home, &peer)?;
            // Only a ticket made by the very machine that is linking is kept for the owner.
            if let Some(back) = req.back.as_deref().filter(|_| kind == "agent") {
                if ticket_issuer(back).is_ok_and(|id| id == peer) {
                    let mut v = joins(&home);
                    v.retain(|j| j.token != t.token);
                    v.push(Join { token: t.token.clone(), name: req.name.clone(), back: back.to_string(), at: home::now() });
                    home::write_private(&home.0.join("joins.json"), &serde_json::to_string(&v)?)?;
                }
            }
            eprintln!("enrolled {kind} `{}` ({})", req.name, &peer[..8]);
            Ok(())
        })
    }
}

/// Who a ticket is for.
#[derive(Clone, Copy, PartialEq)]
pub enum TicketFor {
    /// One of your machines that only backs up here (a container's agent).
    Agent,
    /// A controller that may manage this machine (it may also link as an agent).
    Controller,
}

/// Make a one-time ticket (valid 24 hours).
pub fn make_ticket(home: &Home, kind: TicketFor) -> Result<String> {
    let id = home.secret_key()?.public();
    let token = home::random_token()?;
    let kind = Some(
        if kind == TicketFor::Controller {
            "controller"
        } else {
            "agent"
        }
        .to_string(),
    );
    home.locked(|| {
        let mut tickets = home.tickets();
        tickets.push(home::Ticket {
            token: hex::encode(token),
            expires_unix: home::now() + TICKET_TTL_SECS,
            kind,
        });
        home.save_tickets(&tickets)
    })?;
    let mut raw = Vec::with_capacity(48);
    raw.extend_from_slice(id.as_bytes());
    raw.extend_from_slice(&token);
    Ok(format!(
        "{TICKET_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
    ))
}

/// The machine a ticket was made on.
pub fn ticket_issuer(s: &str) -> Result<String> {
    Ok(parse_ticket(s)?.0.to_string())
}

fn parse_ticket(s: &str) -> Result<(EndpointId, String)> {
    let body = s
        .trim()
        .strip_prefix(TICKET_PREFIX)
        .context("not a buddybackup enrollment ticket (they start with bbenr1-)")?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .context("the ticket is damaged")?;
    ensure!(raw.len() == 48, "the ticket is incomplete; copy all of it");
    let id =
        EndpointId::from_bytes(raw[..32].try_into().unwrap()).context("the ticket is damaged")?;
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
pub async fn enroll_raw(
    home: &Home,
    ticket: &str,
    addr: Option<String>,
    back: Option<String>,
) -> Result<String> {
    let (id, token) = parse_ticket(ticket)?;
    redeem(home, id, token, addr, "agent", back).await?;
    Ok(id.to_string())
}

async fn redeem(
    home: &Home,
    id: EndpointId,
    token: String,
    addr: Option<String>,
    kind: &str,
    back: Option<String>,
) -> Result<()> {
    let ep = if kind == "agent" {
        endpoint(home, vec![]).await?
    } else {
        ctl_endpoint(home).await?
    };
    let mut ta = EndpointAddr::new(id);
    if let Some(s) = &addr {
        ta = ta.with_ip_addr(s.parse().with_context(|| format!("bad address {s}"))?);
    }
    let conn = dial(&ep, ta, ENROLL_ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(&serde_json::to_vec(&EnrollReq {
        token,
        name: hostname_hint(),
        kind: kind.to_string(),
        back,
    })?)
    .await?;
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
    ensure!(
        !home.agents().iter().any(|a| a.name == name),
        "you already have an agent called `{name}`"
    );
    redeem(home, id, token, addr.clone(), "controller", None).await?;
    let mut agents = home.agents();
    agents.push(AgentRef {
        name: name.to_string(),
        id: id.to_string(),
        addr,
    });
    home.save_agents(&agents)?;
    Ok(())
}

/// Send one request to a named agent.
pub async fn ask(home: &Home, agent: &str, req: Req, timeout: Duration) -> Result<Resp> {
    let a = home.agent_ref(agent)?;
    let ep = ctl_ep(home).await?;
    let conn = match dial(&ep, target(&a)?, CTL_ALPN).await {
        Ok(c) => c,
        Err(e) => {
            ctl_done(ep).await;
            return Err(e);
        }
    };
    let out = tokio::time::timeout(timeout, async {
        let (mut send, mut recv) = conn.open_bi().await?;
        send.write_all(&serde_json::to_vec(&req)?).await?;
        send.finish()?;
        let body = recv.read_to_end(MAX_MSG).await?;
        anyhow::Ok(serde_json::from_slice::<Resp>(&body)?)
    })
    .await;
    conn.close(0u32.into(), b"done");
    ctl_done(ep).await;
    match out {
        Err(_) => bail!("the agent took too long to answer (it may still be working)"),
        Ok(Err(e)) if format!("{e:#}").contains("not enrolled") => {
            bail!("that agent doesn't know this machine. Enroll again with a new ticket")
        }
        Ok(r) => r,
    }
}

fn hostname_hint() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "controller".into())
}

/// Send a request to an enrolled *node* (an agent-list entry that points at a node).
/// Tell an extra server to take over, as one of the owner's devices.
pub async fn take_over_now(home: &Home, extra: &crate::extra::Peer) -> Result<String> {
    let ep = ctl_ep(home).await?;
    let r = crate::extra::tell_to_take_over(&ep, extra).await;
    ctl_done(ep).await;
    r
}

pub async fn ask_node(
    home: &Home,
    name: &str,
    req: OwnerReq,
    download: Option<&Path>,
) -> Result<OwnerResp> {
    let a = home.agent_ref(name)?;
    let ep = ctl_ep(home).await?;
    let r = node::owner_call(
        &ep,
        &target(&a)?,
        &req,
        None,
        download,
        Duration::from_secs(1800),
    )
    .await;
    ctl_done(ep).await;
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
    let ident = cfg
        .identity
        .clone()
        .context("this server has no key; run `bb server` to set it up")?;
    let k = bb_core::crypto::recipient_from_identity_file(&ident)?;
    let p = Pairing {
        k,
        a: make_ticket(home, TicketFor::Agent)?,
        c: make_ticket(home, TicketFor::Controller)?,
        n: cfg.name.clone(),
        addr: std::env::var("BB_PAIR_ADDR").ok().filter(|a| !a.is_empty()),
    };
    Ok(format!(
        "{PAIR_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&p)?)
    ))
}

pub fn parse_pair_code(code: &str) -> Result<Pairing> {
    let body = code.trim().strip_prefix(PAIR_PREFIX).context("that isn't a server code (they start with bbpair1-). Run the install command on your server to get one.")?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body.trim())
        .context("the code is damaged; copy all of it")?;
    serde_json::from_slice(&raw).context("the code is damaged; copy all of it")
}
