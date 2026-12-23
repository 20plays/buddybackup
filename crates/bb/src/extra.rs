//! Extra servers: more always-on computers of the same owner that hold a full copy of the main
//! server, and stand in for it while it is away.
//!
//! Each server has a permanent "side" key of its own, used only for this. An extra pulls from
//! the main: the owner's encrypted copies, the records about computers and friends, and the
//! owner's key. Agents, friends and controllers all dial the main by its node ID, which comes
//! from that key, so an extra that takes over under the same ID needs no changes anywhere else.
//!
//! - Nothing is removed from an extra just because the main no longer has it: only what the
//!   main's records say was deleted. A main that lost its disk is refilled, not copied.
//! - Every takeover raises `epoch`. The one that took over is only a stand-in: when the main
//!   comes back it takes over what happened meanwhile (`rejoin`), raises the epoch again, and
//!   the stand-in goes back to being an extra. Unless the owner kept the stand-in for good: then
//!   the old main is the one that becomes an extra.

use crate::home::{self, Home, NodeCfg};
use crate::node::{exchange, read_msg, recv_file, send_file, write_msg, ANSWER_WITHIN};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use bb_core::store::{self, ItemState, LocalStore};
use iroh::{
    endpoint::Connection,
    protocol::{AcceptError, ProtocolHandler, Router},
    Endpoint, EndpointAddr, EndpointId,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ALPN: &[u8] = b"buddybackup/extra/0";
const PREFIX: &str = "bbext1-";
const STATE: &str = "extra.json";
/// Records about computers and friends that an extra needs to stand in.
const HOME_FILES: &[&str] = &[
    "identity.txt",
    "recovery-phrase.txt",
    "controllers.json",
    "fleet.json",
    "activity.json",
    "group.json",
    "group.base.json",
    "group.extra.json",
    "group.meta.json",
    "invites-used.json",
];
const OWN_FILES: &[&str] = &["names.json", "putters.json", "lowprio.json"];

fn secs(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

/// How long an extra must keep finding the main silent, while running itself, to stand in.
/// Long enough for a reboot or an update.
fn takeover_after() -> u64 {
    secs("BB_TAKEOVER_SECS", 5 * 60)
}

fn every() -> Duration {
    Duration::from_secs(secs("BB_EXTRA_EVERY", 60))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Peer {
    /// Side ID.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub addr: Option<String>,
    #[serde(default)]
    /// When it last finished a copy.
    pub last_seen: Option<u64>,
    /// What its last copy couldn't bring over.
    #[serde(default)]
    pub problem: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub epoch: u64,
    /// On an extra, the first is the main. On the main, its extras.
    #[serde(default)]
    pub peers: Vec<Peer>,
    /// One-use pairing tokens and when they expire.
    #[serde(default)]
    tokens: Vec<(String, u64)>,
    /// When this extra took over, if it did.
    #[serde(default)]
    pub took_over_at: Option<u64>,
    /// On a server that took over: the owner said it stays the main.
    #[serde(default)]
    pub for_good: bool,
    /// On a stand-in: the main took over again at this epoch.
    #[serde(default)]
    handed_back: Option<u64>,
    /// The owner asked this extra to take over now (and whether for good).
    #[serde(default)]
    take_now: Option<bool>,
    /// Something answers as the main that this extra can't copy from: a main rebuilt from the
    /// words. It never takes over by itself then.
    #[serde(default)]
    orphaned: bool,
    /// Where an extra keeps its copy, and the main's settings it would serve with.
    #[serde(default)]
    store: Option<PathBuf>,
    #[serde(default)]
    server: Option<Settings>,
    /// On the main: side IDs that were removed, so they can be told.
    #[serde(default)]
    removed: Vec<String>,
    /// On an extra: the main removed it. It stops copying and never takes over.
    #[serde(default)]
    pub dropped: bool,
}

impl State {
    /// Serving only until the main is back.
    pub fn standing_in(&self) -> bool {
        self.took_over_at.is_some() && !self.for_good
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    name: String,
    quota_bytes: u64,
    copies: usize,
    alert_url: Option<String>,
    /// Where the main listens, for LANs and tests where its ID can't be looked up.
    #[serde(default)]
    addr: Option<String>,
}

pub fn load(home: &Home) -> State {
    std::fs::read(home.0.join(STATE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn edit<T>(home: &Home, f: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
    home.locked(|| {
        let p = home.0.join(STATE);
        let mut s = match std::fs::read(&p) {
            Ok(b) => serde_json::from_slice(&b).context("the list of extra servers is damaged")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e.into()),
        };
        let r = f(&mut s)?;
        home::write_private(&p, &serde_json::to_string_pretty(&s)?)?;
        Ok(r)
    })
}

fn side_key(home: &Home) -> Result<iroh::SecretKey> {
    let p = home.0.join("side.key");
    if !p.exists() {
        let k = iroh::SecretKey::generate();
        home::write_private(&p, &hex::encode(k.to_bytes()))?;
    }
    let b = hex::decode(std::fs::read_to_string(&p)?.trim()).context("side.key is not hex")?;
    let a: [u8; 32] = b
        .as_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("side.key must be 32 bytes"))?;
    Ok(iroh::SecretKey::from_bytes(&a))
}

async fn side_endpoint(home: &Home, alpns: Vec<Vec<u8>>) -> Result<Endpoint> {
    crate::net::bind_endpoint(side_key(home)?, alpns, "BB_SIDE_BIND").await
}

#[derive(Serialize, Deserialize)]
struct Code {
    id: String,
    token: String,
    addr: Option<String>,
}

/// On the main: a one-use code for adding an extra server, good for a day.
pub fn make_code(home: &Home) -> Result<String> {
    ensure!(
        home.node_cfg()?.identity.is_some(),
        "this server has no key; run `bb server` to set it up"
    );
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    let token = hex::encode(raw);
    let id = side_key(home)?.public().to_string();
    edit(home, |s| {
        s.tokens.retain(|(_, until)| *until > home::now());
        s.tokens.push((token.clone(), home::now() + 86400));
        Ok(())
    })?;
    let c = Code {
        id,
        token,
        addr: std::env::var("BB_SIDE_ADDR").ok().filter(|a| !a.is_empty()),
    };
    Ok(format!(
        "{PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&c)?)
    ))
}

/// Stop an extra from copying anything more. What it already holds stays on it.
pub fn remove(home: &Home, id: &str) -> Result<String> {
    edit(home, |s| {
        let i = s
            .peers
            .iter()
            .position(|p| p.id == id || p.name == id)
            .context("there is no extra server by that name")?;
        let p = s.peers.remove(i);
        s.removed.push(p.id.clone());
        Ok(format!(
            "{} gets no more copies. It still holds your key and what it already copied: wipe it if you don't trust it.",
            p.name
        ))
    })
}

#[derive(Debug, Serialize, Deserialize)]
enum Req {
    Join {
        token: String,
        name: String,
        addr: Option<String>,
    },
    /// Who serves, as far as you know?
    Epoch,
    /// From the main, back again, to its stand-in: everything is taken over, step back.
    HandBack {
        epoch: u64,
    },
    /// From one of the owner's devices: take over now.
    TakeOver {
        for_good: bool,
    },
    Manifest,
    /// A copy finished; `problem` says what it couldn't bring over.
    Copied {
        problem: Option<String>,
    },
    Get {
        key: String,
        slot: String,
    },
    /// Followed by `size` raw bytes: a copy this side has that the main is missing.
    Put {
        key: String,
        slot: String,
        sha256: String,
        size: u64,
        created: u64,
        name: Option<String>,
        /// The computer whose backup it is.
        putter: Option<String>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
enum Resp {
    Joined {
        name: String,
        epoch: u64,
    },
    Epoch {
        serving: bool,
        epoch: u64,
        #[serde(default)]
        standin: bool,
    },
    Manifest(Box<Manifest>),
    Blob {
        sha256: String,
        size: u64,
    },
    Ok,
    /// The main no longer counts the caller among its extras.
    Removed,
    Err(String),
}

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    epoch: u64,
    settings: Settings,
    home: BTreeMap<String, String>,
    own: BTreeMap<String, String>,
    items: Vec<(String, ItemState)>,
    tombstones: HashMap<String, u64>,
    /// The other extras, so they can find whichever of them takes over.
    extras: Vec<Peer>,
    /// Safety copies removed on purpose (key -> when).
    #[serde(default)]
    unpinned: HashMap<String, u64>,
    /// From a stand-in: how things were when it took over.
    #[serde(default)]
    base: Option<Box<Base>>,
}

/// The last state both servers agreed on.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Base {
    home: BTreeMap<String, String>,
    own: BTreeMap<String, String>,
    items: Vec<(String, ItemState)>,
    tombstones: Option<String>,
    unpinned: Option<String>,
    settings: Option<Settings>,
}

const BASE: &str = "takeover-base.json";

fn addr_of(p: &Peer) -> Result<EndpointAddr> {
    let id: EndpointId = p.id.parse().context("bad server id")?;
    let mut a = EndpointAddr::new(id);
    if let Some(s) = &p.addr {
        a = a.with_ip_addr(s.parse().with_context(|| format!("bad address {s}"))?);
    }
    Ok(a)
}

/// One request. An error means nothing answered; a refusal is `Ok(Resp::Err)`.
async fn ask(
    ep: &Endpoint,
    to: &Peer,
    req: &Req,
    upload: Option<&Path>,
    download: Option<&Path>,
) -> Result<Resp> {
    let conn = tokio::time::timeout(Duration::from_secs(15), ep.connect(addr_of(to)?, ALPN))
        .await
        .map_err(|_| anyhow::anyhow!("{} didn't answer", to.name))??;
    let size = |r: &Resp| match r {
        Resp::Blob { size, .. } => Some(*size),
        _ => None,
    };
    let r = exchange(&conn, req, upload, ANSWER_WITHIN, size, download).await;
    conn.close(0u32.into(), b"done");
    r
}

/// Like `ask`, with a refusal as an error.
async fn call(
    ep: &Endpoint,
    to: &Peer,
    req: &Req,
    upload: Option<&Path>,
    download: Option<&Path>,
) -> Result<Resp> {
    match ask(ep, to, req, upload, download).await? {
        Resp::Err(e) => bail!("{}: {e}", to.name),
        Resp::Removed => bail!(
            "{} no longer counts this as one of its extra servers",
            to.name
        ),
        r => Ok(r),
    }
}

fn is_serving(home: &Home) -> bool {
    home.config()
        .is_ok_and(|c| c.roles.iter().any(|r| r == "node"))
}

fn read_texts(dir: &Path, names: &[&str]) -> BTreeMap<String, String> {
    names
        .iter()
        .filter_map(|n| Some((n.to_string(), std::fs::read_to_string(dir.join(n)).ok()?)))
        .collect()
}

fn add_missing(p: &Path, key: String, value: String) -> Result<()> {
    let mut m: HashMap<String, String> = read_json(p);
    m.entry(key).or_insert(value);
    home::write_private(p, &serde_json::to_string(&m)?)
}

fn read_json<T: for<'a> Deserialize<'a> + Default>(p: &Path) -> T {
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn items_of(own: &LocalStore) -> Vec<(String, ItemState)> {
    own.keys()
        .into_iter()
        .map(|k| {
            let st = own.state(&format!("key:{k}"));
            (k, st)
        })
        .collect()
}

fn manifest(home: &Home) -> Result<Manifest> {
    let cfg = home.config()?;
    let node = home.node_cfg()?;
    let st = load(home);
    Ok(Manifest {
        epoch: st.epoch,
        settings: Settings {
            name: node.name,
            quota_bytes: node.quota_bytes,
            copies: node.copies,
            alert_url: cfg.alert_url,
            addr: ["BB_PAIR_ADDR", "BB_BIND"]
                .iter()
                .find_map(|v| std::env::var(v).ok().filter(|a| !a.is_empty())),
        },
        home: read_texts(&home.0, HOME_FILES),
        own: read_texts(&node.store.join("own"), OWN_FILES),
        items: items_of(&LocalStore::open(node.store.join("own"))?),
        tombstones: read_json(&node.store.join("tombstones.json")),
        extras: st.peers.clone(),
        unpinned: read_json(&node.store.join("unpinned.json")),
        base: st
            .standing_in()
            .then(|| Box::new(read_json::<Base>(&home.0.join(BASE)))),
    })
}

#[derive(Clone)]
struct Handler(Arc<Home>);

impl std::fmt::Debug for Handler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Extra")
    }
}

impl ProtocolHandler for Handler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id().to_string();
        let r: Result<()> = async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let req: Req = read_msg(&mut recv).await?;
            let mut blob = None;
            let resp = self
                .answer(&peer, req, &mut recv, &mut blob)
                .await
                .unwrap_or_else(|e| Resp::Err(format!("{e:#}")));
            write_msg(&mut send, &resp).await?;
            if let Some(p) = blob {
                send_file(&mut send, &p).await?;
            }
            send.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(10), conn.closed()).await;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            eprintln!("extra-server request from {} failed: {e:#}", &peer[..8]);
        }
        Ok(())
    }
}

impl Handler {
    async fn answer(
        &self,
        peer: &str,
        req: Req,
        recv: &mut iroh::endpoint::RecvStream,
        blob: &mut Option<PathBuf>,
    ) -> Result<Resp> {
        let home = &*self.0;
        let serving = is_serving(home);
        if let Req::Join { token, name, addr } = req {
            ensure!(serving, "that server isn't the main one");
            let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
            let epoch = edit(home, |s| {
                let n = s.tokens.len();
                s.tokens
                    .retain(|(t, until)| *t != token && *until > home::now());
                ensure!(
                    s.tokens.len() < n,
                    "that code was already used or is too old; make a new one"
                );
                s.removed.retain(|r| r != peer);
                s.peers.retain(|p| p.id != peer);
                s.peers.push(Peer {
                    id: peer.to_string(),
                    name,
                    addr,
                    last_seen: None,
                    problem: None,
                });
                Ok(s.epoch)
            })?;
            return Ok(Resp::Joined {
                name: home.node_cfg()?.name,
                epoch,
            });
        }
        let st = load(home);
        if let Req::TakeOver { for_good } = req {
            ensure!(
                home.controllers().iter().any(|c| c.id == peer),
                "only the owner's own devices can ask that"
            );
            ensure!(!serving, "that server is the main one already");
            ensure!(st.server.is_some(), "it hasn't copied anything yet");
            edit(home, |s| {
                s.take_now = Some(for_good);
                Ok(())
            })?;
            return Ok(Resp::Ok);
        }
        if st.removed.iter().any(|r| r == peer) {
            return Ok(Resp::Removed);
        }
        ensure!(
            st.peers.iter().any(|p| p.id == peer),
            "not one of this owner's servers"
        );
        if let Req::Epoch = req {
            return Ok(Resp::Epoch {
                serving,
                epoch: st.epoch,
                standin: st.standing_in(),
            });
        }
        ensure!(serving, "that server isn't the main one");
        let own = LocalStore::open(home.node_cfg()?.store.join("own"))?;
        Ok(match req {
            Req::Manifest => Resp::Manifest(Box::new(manifest(home)?)),
            Req::Copied { problem } => {
                edit(home, |s| {
                    if let Some(p) = s.peers.iter_mut().find(|p| p.id == peer) {
                        p.last_seen = Some(home::now());
                        p.problem = problem.map(|t| t.chars().take(300).collect());
                    }
                    Ok(())
                })?;
                Resp::Ok
            }
            Req::Get { key, slot } => {
                ensure!(store::is_key(&key), "bad item key");
                let item = format!("key:{key}");
                let (p, m) = if slot == "pinned" {
                    own.pinned_verified(&item)?
                } else {
                    own.current_verified(&item)?
                };
                *blob = Some(p);
                Resp::Blob {
                    sha256: m.sha256,
                    size: m.size,
                }
            }
            Req::Put {
                key,
                slot,
                sha256,
                size,
                created,
                name,
                putter,
            } => {
                ensure!(store::is_key(&key), "bad item key");
                ensure!(slot == "current" || slot == "pinned", "bad slot");
                let item = format!("key:{key}");
                let have = slot_meta(&own.state(&item), &slot).map(|m| m.created_unix);
                ensure!(
                    have.is_none_or(|h| h < created),
                    "not newer than what is here"
                );
                let inc = own.begin(&item)?;
                if let Err(e) = recv_file(recv, &inc.path, size).await {
                    let _ = std::fs::remove_file(&inc.path);
                    return Err(e);
                }
                own.commit_slot_at(inc, &sha256, size, &slot, Some(created))?;
                // Whose it is and what it is called, if that was lost here too.
                let dir = home.node_cfg()?.store.join("own");
                if let Some(n) = name {
                    home.locked(|| add_missing(&dir.join("names.json"), key, n.clone()))?;
                    if let Some(id) = putter {
                        home.locked(|| add_missing(&dir.join("putters.json"), n, id))?;
                    }
                }
                Resp::Ok
            }
            Req::HandBack { epoch } => {
                ensure!(
                    st.standing_in() && st.peers.first().is_some_and(|p| p.id == peer),
                    "this server isn't standing in for you"
                );
                edit(home, |s| {
                    s.handed_back = Some(epoch);
                    Ok(())
                })?;
                Resp::Ok
            }
            Req::Join { .. } | Req::Epoch | Req::TakeOver { .. } => unreachable!("answered above"),
        })
    }
}

fn slot_meta<'a>(s: &'a ItemState, slot: &str) -> Option<&'a store::BlobMeta> {
    if slot == "pinned" {
        s.pinned.as_ref()
    } else {
        s.current.as_ref()
    }
}

/// Fetch one copy of the main's into `own`.
async fn fetch(
    ep: &Endpoint,
    main: &Peer,
    own: &LocalStore,
    key: &str,
    slot: &str,
    created: u64,
) -> Result<()> {
    let inc = own.begin(&format!("key:{key}"))?;
    let req = Req::Get {
        key: key.to_string(),
        slot: slot.into(),
    };
    match call(ep, main, &req, None, Some(&inc.path)).await {
        Ok(Resp::Blob { sha256, size }) => {
            own.commit_slot_at(inc, &sha256, size, slot, Some(created))?;
            Ok(())
        }
        other => {
            let _ = std::fs::remove_file(&inc.path);
            other?;
            bail!("unexpected answer")
        }
    }
}

/// Make one item match the main's.
async fn follow(
    ep: &Endpoint,
    main: &Peer,
    own: &LocalStore,
    key: &str,
    there: &ItemState,
    unpinned: &HashMap<String, u64>,
) -> Result<()> {
    let item = format!("key:{key}");
    for slot in ["current", "pinned"] {
        let Some(want) = slot_meta(there, slot) else {
            continue;
        };
        let here = own.state(&item);
        if slot_meta(&here, slot)
            .is_some_and(|h| h.sha256 == want.sha256 || h.created_unix > want.created_unix)
        {
            continue;
        }
        fetch(ep, main, own, key, slot, want.created_unix).await?;
    }
    // A safety copy goes only if it was removed on purpose: a main that lost its disk may
    // have a new backup of the item and no safety copy.
    let pin = own.state(&item).pinned;
    if there.pinned.is_none() && pin.is_some_and(|p| unpinned.get(key) >= Some(&p.created_unix)) {
        own.unpin(&item)?;
    }
    match (there.pending_delete, own.pending_delete(&item)) {
        (Some(_), None) if own.has_current(&item) => {
            own.mark_delete(&item, home::now())?;
        }
        (None, Some(_)) => {
            own.undelete(&item)?;
        }
        _ => {}
    }
    Ok(())
}

/// Make this extra's copy match the main's. Copies this side has that the main is missing (it
/// was the old one, or lost its disk) are sent there instead. Returns what couldn't be done.
async fn pull(home: &Home, ep: &Endpoint, main: &Peer) -> Result<Vec<String>> {
    let Resp::Manifest(m) = call(ep, main, &Req::Manifest, None, None).await? else {
        bail!("unexpected answer");
    };
    ensure!(
        m.epoch >= load(home).epoch,
        "{} has been replaced since",
        main.name
    );
    let dir = load(home).store.context("this extra has no folder")?;
    let own = LocalStore::open(dir.join("own"))?;
    let names: HashMap<String, String> = read_json(&dir.join("own").join("names.json"));
    let putters: HashMap<String, String> = read_json(&dir.join("own").join("putters.json"));
    let theirs: HashMap<&str, &ItemState> = m.items.iter().map(|(k, s)| (k.as_str(), s)).collect();
    let mut problems = vec![];

    for (key, there) in &m.items {
        if !store::is_key(key) {
            continue;
        }
        if let Err(e) = follow(ep, main, &own, key, there, &m.unpinned).await {
            let name = names.get(key).unwrap_or(key);
            problems.push(format!("`{name}`: {e:#}"));
        }
    }
    for (key, here) in items_of(&own) {
        let item = format!("key:{key}");
        if m.tombstones.contains_key(&key) && !theirs.contains_key(key.as_str()) {
            own.remove(&item)?;
            continue;
        }
        if here.pending_delete.is_some() || m.tombstones.contains_key(&key) {
            continue;
        }
        let there = theirs.get(key.as_str()).copied();
        // The safety copy first: once the main has a backup it may be the only one left.
        for slot in ["pinned", "current"] {
            let Some(mine) = slot_meta(&here, slot) else {
                continue;
            };
            let missing = match there.and_then(|t| slot_meta(t, slot)) {
                Some(t) => slot == "current" && t.created_unix < mine.created_unix,
                None => slot == "current" || m.unpinned.get(&key) < Some(&mine.created_unix),
            };
            if !missing {
                continue;
            }
            let sent = async {
                let (path, _) = if slot == "pinned" {
                    own.pinned_verified(&item)?
                } else {
                    own.current_verified(&item)?
                };
                let req = Req::Put {
                    key: key.clone(),
                    slot: slot.into(),
                    sha256: mine.sha256.clone(),
                    size: mine.size,
                    created: mine.created_unix,
                    name: names.get(&key).cloned(),
                    putter: names.get(&key).and_then(|n| putters.get(n).cloned()),
                };
                call(ep, main, &req, Some(&path), None).await
            };
            if let Err(e) = sent.await {
                let name = names.get(&key).unwrap_or(&key);
                problems.push(format!("`{name}`: {e:#}"));
            }
        }
    }

    // The records. Never replaced by nothing.
    for (name, text) in &m.home {
        if HOME_FILES.contains(&name.as_str()) && !text.is_empty() {
            home::write_private(&home.0.join(name), text)?;
        }
    }
    for (name, text) in &m.own {
        if OWN_FILES.contains(&name.as_str()) && !text.is_empty() {
            home::write_private(&dir.join("own").join(name), text)?;
        }
    }
    home::write_private(
        &dir.join("tombstones.json"),
        &serde_json::to_string(&m.tombstones)?,
    )?;
    home::write_private(
        &dir.join("unpinned.json"),
        &serde_json::to_string(&m.unpinned)?,
    )?;
    let me = side_key(home)?.public().to_string();
    home.edit_config(|c| {
        c.alert_url = m.settings.alert_url.clone();
        Ok(())
    })?;
    edit(home, |s| {
        s.epoch = m.epoch;
        s.server = Some(m.settings.clone());
        s.peers.truncate(1);
        s.peers
            .extend(m.extras.iter().filter(|p| p.id != me).cloned());
        Ok(())
    })?;
    Ok(problems)
}

/// A peer that is serving in our place (a higher epoch), and whether only as a stand-in.
async fn serving_instead(home: &Home, ep: &Endpoint) -> Option<(Peer, u64, bool)> {
    let st = load(home);
    let me = side_key(home).ok()?.public().to_string();
    for p in st.peers {
        if let Ok(Resp::Epoch {
            serving,
            epoch,
            standin,
        }) = call(ep, &p, &Req::Epoch, None, None).await
        {
            // Two that took over at once: the lower ID keeps serving.
            if serving && (epoch > st.epoch || (epoch == st.epoch && epoch > 0 && p.id < me)) {
                return Some((p, epoch, standin));
            }
        }
    }
    None
}

/// The main is back and a stand-in has been serving: take over what happened there, then raise
/// the epoch so it steps back. Nothing changed here is lost: see `merge`.
async fn rejoin(home: &Home, ep: &Endpoint, standin: &Peer) -> Result<()> {
    let Resp::Manifest(m) = call(ep, standin, &Req::Manifest, None, None).await? else {
        bail!("unexpected answer");
    };
    let base = m.base.clone().map(|b| *b).unwrap_or_default();
    let node = home.node_cfg()?;
    let own = LocalStore::open(node.store.join("own"))?;
    let gone: HashMap<String, u64> = read_json(&node.store.join("tombstones.json"));
    for (key, there) in &m.items {
        if !store::is_key(key) {
            continue;
        }
        let item = format!("key:{key}");
        for slot in ["current", "pinned"] {
            let Some(want) = slot_meta(there, slot) else {
                continue;
            };
            // Deleted here since that copy was made.
            if gone.get(key).is_some_and(|t| *t >= want.created_unix) {
                continue;
            }
            let here = own.state(&item);
            if slot_meta(&here, slot)
                .is_some_and(|h| h.sha256 == want.sha256 || h.created_unix >= want.created_unix)
            {
                continue;
            }
            // One bad copy doesn't hold up the rest; the stand-in sends it again as an extra.
            if let Err(e) = fetch(ep, standin, &own, key, slot, want.created_unix).await {
                eprintln!("couldn't get a copy back from {}: {e:#}", standin.name);
            }
        }
        let before = base.items.iter().find(|(k, _)| k == key);
        let was_pending = before.is_some_and(|(_, s)| s.pending_delete.is_some());
        if there.pending_delete.is_some() && !was_pending && own.has_current(&item) {
            own.mark_delete(&item, home::now())?;
        } else if there.pending_delete.is_none() && was_pending {
            own.undelete(&item)?;
        }
        let pin = own.state(&item).pinned;
        if pin.is_some_and(|p| m.unpinned.get(key) >= Some(&p.created_unix)) {
            own.unpin(&item)?;
        }
    }
    let theirs: std::collections::HashSet<&String> = m.items.iter().map(|(k, _)| k).collect();
    for (key, here) in items_of(&own) {
        let made = here.current.as_ref().map_or(0, |c| c.created_unix);
        if !theirs.contains(&key) && m.tombstones.get(&key).is_some_and(|t| *t >= made) {
            own.remove(&format!("key:{key}"))?;
        }
    }

    let merge_in = |p: PathBuf, was: Option<&String>, new: Option<String>| -> Result<()> {
        let mine = std::fs::read_to_string(&p).ok();
        match crate::merge::texts(was.map(String::as_str), mine.as_deref(), new.as_deref()) {
            Some(t) if Some(&t) != mine.as_ref() => home::write_private(&p, &t),
            // Never removed outright: an empty record is still a record.
            _ => Ok(()),
        }
    };
    home.locked(|| {
        for n in HOME_FILES {
            if let Some(t) = m.home.get(*n) {
                merge_in(home.0.join(n), base.home.get(*n), Some(t.clone()))?;
            }
        }
        for n in OWN_FILES {
            if let Some(t) = m.own.get(*n) {
                merge_in(
                    node.store.join("own").join(n),
                    base.own.get(*n),
                    Some(t.clone()),
                )?;
            }
        }
        merge_in(
            node.store.join("tombstones.json"),
            base.tombstones.as_ref(),
            Some(serde_json::to_string(&m.tombstones)?),
        )?;
        merge_in(
            node.store.join("unpinned.json"),
            base.unpinned.as_ref(),
            Some(serde_json::to_string(&m.unpinned)?),
        )?;
        sort_activity(&home.0.join("activity.json"))
    })?;
    // Settings changed on the stand-in.
    if let Some(was) = &base.settings {
        let new = &m.settings;
        home.edit_config(|c| {
            if let Some(n) = c.node.as_mut() {
                if new.quota_bytes != was.quota_bytes {
                    n.quota_bytes = new.quota_bytes;
                }
                if new.copies != was.copies {
                    n.copies = new.copies;
                }
                if new.name != was.name {
                    n.name = new.name.clone();
                }
            }
            if new.alert_url != was.alert_url {
                c.alert_url = new.alert_url.clone();
            }
            Ok(())
        })?;
    }
    let me = side_key(home)?.public().to_string();
    edit(home, |s| {
        s.epoch = m.epoch + 1;
        // Extras added while it stood in.
        for p in &m.extras {
            if p.id != me && !s.removed.contains(&p.id) && !s.peers.iter().any(|x| x.id == p.id) {
                s.peers.push(p.clone());
            }
        }
        Ok(())
    })?;
    // Tell it to step back, and give it a moment, so there aren't two at once.
    let epoch = load(home).epoch;
    if call(ep, standin, &Req::HandBack { epoch }, None, None)
        .await
        .is_ok()
    {
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if matches!(
                ask(ep, standin, &Req::Epoch, None, None).await,
                Ok(Resp::Epoch { serving: false, .. })
            ) {
                break;
            }
        }
    }
    crate::alerts::notify(
        home,
        "Buddybackup: your server is back",
        &format!(
            "It took over again from {}, with everything that happened there meanwhile.",
            standin.name
        ),
        false,
    );
    Ok(())
}

/// Lines from two servers, newest first again.
fn sort_activity(p: &Path) -> Result<()> {
    let Ok(text) = std::fs::read(p) else {
        return Ok(());
    };
    let Ok(mut v) = serde_json::from_slice::<Vec<serde_json::Value>>(&text) else {
        return Ok(());
    };
    v.sort_by_key(|e| std::cmp::Reverse(e["at"].as_u64()));
    v.truncate(200);
    home::write_private(p, &serde_json::to_string(&v)?)
}

/// Another server is serving with a higher epoch: take back from a stand-in, or give way.
/// Returns whether this one stepped down.
async fn settle_with(
    home: &Home,
    ep: &Endpoint,
    peer: Peer,
    epoch: u64,
    standin: bool,
) -> Result<bool> {
    if standin && !load(home).standing_in() {
        rejoin(home, ep, &peer).await?;
        return Ok(false);
    }
    step_down(home, peer, epoch)?;
    Ok(true)
}

/// On the server that took over: it stays the main, and the old one becomes its extra.
pub fn keep(home: &Home) -> Result<String> {
    ensure!(
        load(home).took_over_at.is_some(),
        "this server didn't take over from another one"
    );
    edit(home, |s| {
        s.for_good = true;
        Ok(())
    })?;
    Ok("This is your main server now. If the old one comes back it becomes an extra copy of this one.".into())
}

/// From one of the owner's devices, when the main can't be reached: tell an extra to take over.
pub async fn tell_to_take_over(ep: &Endpoint, extra: &Peer) -> Result<String> {
    call(ep, extra, &Req::TakeOver { for_good: false }, None, None)
        .await
        .with_context(|| {
            format!(
                "couldn't ask {}. On that computer you can run `bb extra --take-over`",
                extra.name
            )
        })?;
    Ok(format!("{} is taking over. Give it a minute.", extra.name))
}

/// `bb extra --take-over`: picked up by the running service at its next check.
pub fn ask_take_over(home: &Home, for_good: bool) -> Result<String> {
    let st = load(home);
    ensure!(
        !is_serving(home) && !st.peers.is_empty(),
        "this computer isn't an extra server"
    );
    ensure!(st.server.is_some(), "it hasn't copied anything yet");
    edit(home, |s| {
        s.take_now = Some(for_good);
        Ok(())
    })?;
    Ok("Taking over within a minute.".into())
}

/// Serve as the main from now on, under the main's ID.
fn take_over(home: &Home) -> Result<()> {
    let st = load(home);
    let store = st.store.clone().context("this extra has no folder")?;
    let settings = st.server.clone().context("nothing was copied yet")?;
    let idp = home.0.join("identity.txt");
    let text = std::fs::read_to_string(&idp).context("the key was never copied here")?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("AGE-SECRET-KEY-PQ-"))
        .context("no key in the identity file")?;
    let key = bb_core::recovery::node_key_from_identity(line)?;
    home::write_private(&home.0.join("secret.key"), &hex::encode(key))?;
    let base = Base {
        home: read_texts(&home.0, HOME_FILES),
        own: read_texts(&store.join("own"), OWN_FILES),
        items: items_of(&LocalStore::open(store.join("own"))?),
        tombstones: std::fs::read_to_string(store.join("tombstones.json")).ok(),
        unpinned: std::fs::read_to_string(store.join("unpinned.json")).ok(),
        settings: Some(settings.clone()),
    };
    home::write_private(&home.0.join(BASE), &serde_json::to_string(&base)?)?;
    let now = home::now();
    edit(home, |s| {
        s.epoch += 1;
        s.took_over_at = Some(now);
        s.for_good = s.take_now.take() == Some(true);
        s.orphaned = false;
        Ok(())
    })?;
    home.edit_config(|c| {
        c.node = Some(NodeCfg {
            store,
            quota_bytes: settings.quota_bytes,
            copies: settings.copies,
            name: settings.name.clone(),
            identity: Some(idp),
        });
        c.roles = vec!["node".into()];
        Ok(())
    })
}

/// Stop serving: `main` does it now. This server keeps its copy and becomes an extra.
fn step_down(home: &Home, main: Peer, epoch: u64) -> Result<()> {
    let node = home.node_cfg()?;
    let cfg = home.config()?;
    edit(home, |s| {
        s.store = Some(node.store.clone());
        s.server = Some(Settings {
            name: node.name.clone(),
            quota_bytes: node.quota_bytes,
            copies: node.copies,
            alert_url: cfg.alert_url.clone(),
            addr: None,
        });
        s.epoch = epoch;
        s.took_over_at = None;
        s.handed_back = None;
        s.for_good = false;
        s.take_now = None;
        s.orphaned = false;
        s.peers = vec![main.clone()];
        s.removed.clear();
        s.dropped = false;
        Ok(())
    })?;
    home.edit_config(|c| {
        c.node = None;
        c.roles = vec!["extra".into()];
        Ok(())
    })?;
    // The shared key must not be used by two at once; it is made again from the identity
    // if this server ever takes over.
    let _ = std::fs::remove_file(home.0.join("secret.key"));
    // An extra does nothing else: say so if this machine backed up things of its own.
    let own_items: Vec<String> = cfg
        .agent
        .iter()
        .flat_map(|a| a.items.iter().map(|i| i.name.clone()))
        .collect();
    let lost = if own_items.is_empty() {
        String::new()
    } else {
        format!(" It no longer backs up its own: {}.", own_items.join(", "))
    };
    crate::alerts::notify(
        home,
        "Buddybackup: now an extra server",
        &format!(
            "{} is your server. This one is an extra copy of it.{lost}",
            main.name
        ),
        !own_items.is_empty(),
    );
    Ok(())
}

/// Before serving: has another server been serving while this one was away? Returns whether
/// this one now is an extra.
pub async fn check_replaced(home: &Home) -> Result<bool> {
    if load(home).peers.is_empty() {
        return Ok(false);
    }
    let ep = side_endpoint(home, vec![]).await?;
    let r = match serving_instead(home, &ep).await {
        Some((p, epoch, standin)) => settle_with(home, &ep, p, epoch, standin).await,
        None => Ok(false),
    };
    ep.close().await;
    r
}

/// Start this program afresh, to serve in its new role.
fn restart() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    Err(crate::update::reexec(&args, &[])).context("restarting; the service manager will")
}

/// The main's side of this, alongside its normal work: answer its extras, and notice if one of
/// them has taken its place.
pub fn spawn_main(home: Arc<Home>) {
    tokio::spawn(async move {
        // Nothing to run until there is an extra or a code for one.
        loop {
            let s = load(&home);
            if !s.peers.is_empty() || !s.tokens.is_empty() || !s.removed.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let ep = loop {
            match side_endpoint(&home, vec![ALPN.to_vec()]).await {
                Ok(ep) => break ep,
                Err(e) => eprintln!("couldn't listen for extra servers: {e:#}"),
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        };
        let _router = Router::builder(ep.clone())
            .accept(ALPN, Handler(home.clone()))
            .spawn();
        loop {
            // At once if the main says it is back.
            let until = Instant::now() + every();
            while Instant::now() < until && load(&home).handed_back.is_none() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let st = load(&home);
            let found = match (st.handed_back, st.peers.first()) {
                (Some(epoch), Some(main)) => Some((main.clone(), epoch, false)),
                _ => serving_instead(&home, &ep).await,
            };
            if let Some((p, epoch, standin)) = found {
                match settle_with(&home, &ep, p, epoch, standin).await {
                    Ok(false) => {}
                    Ok(true) => {
                        if let Err(e) = restart() {
                            eprintln!("couldn't step down: {e:#}");
                            std::process::exit(75);
                        }
                    }
                    Err(e) => eprintln!("couldn't sort out who serves (trying again): {e:#}"),
                }
            }
        }
    });
}

async fn online(ep: &Endpoint) -> bool {
    std::env::var_os("BB_LOCAL").is_some()
        || tokio::time::timeout(Duration::from_secs(20), ep.online())
            .await
            .is_ok()
}

/// Whether anything answers under the shared ID: the main itself, or one rebuilt from the words.
async fn main_id_answers(home: &Home, ep: &Endpoint) -> Result<bool> {
    let text = std::fs::read_to_string(home.0.join("identity.txt"))?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("AGE-SECRET-KEY-PQ-"))
        .context("no key in the identity file")?;
    let id =
        iroh::SecretKey::from_bytes(&bb_core::recovery::node_key_from_identity(line)?).public();
    let mut addr = EndpointAddr::new(id);
    if let Some(a) = load(home).server.and_then(|s| s.addr) {
        if let Ok(a) = a.parse() {
            addr = addr.with_ip_addr(a);
        }
    }
    let c = tokio::time::timeout(
        Duration::from_secs(20),
        ep.connect(addr, crate::node::OWNER_ALPN),
    )
    .await;
    Ok(matches!(c, Ok(Ok(_))))
}

/// One round on an extra. `silent_since` is when this run first found the main silent (time
/// this computer was off says nothing about the main). Returns true when it has just taken over.
async fn round(home: &Home, ep: &Endpoint, silent_since: &mut Option<Instant>) -> Result<bool> {
    let st = load(home);
    if st.dropped {
        return Ok(false);
    }
    let main = st
        .peers
        .first()
        .context("this extra has no main server")?
        .clone();
    let answer = ask(ep, &main, &Req::Epoch, None, None).await;
    if st.take_now.is_some() {
        // Asked for. One last copy if the main still answers.
        if answer.is_ok() {
            let _ = pull(home, ep, &main).await;
        }
        return step_up(home, &main.name).map(|()| true);
    }
    let why = match answer {
        Ok(Resp::Removed) => {
            edit(home, |s| {
                s.dropped = true;
                Ok(())
            })?;
            eprintln!(
                "{} removed this extra server; it copies nothing more",
                main.name
            );
            return Ok(false);
        }
        // It answered, so it isn't gone, whatever goes wrong from here.
        Ok(Resp::Epoch {
            serving: true,
            epoch,
            ..
        }) if epoch >= st.epoch => {
            *silent_since = None;
            if st.orphaned {
                edit(home, |s| {
                    s.orphaned = false;
                    Ok(())
                })?;
            }
            let problem = match pull(home, ep, &main).await {
                Ok(p) if p.is_empty() => None,
                Ok(p) => Some(p.join("; ")),
                Err(e) => Some(format!("{e:#}")),
            };
            if let Some(p) = &problem {
                eprintln!("couldn't copy everything from {}: {p}", main.name);
            }
            let _ = ask(ep, &main, &Req::Copied { problem }, None, None).await;
            return Ok(false);
        }
        Ok(Resp::Epoch { .. }) => anyhow::anyhow!("{} isn't serving", main.name),
        // Refused (this extra isn't known there): leave things as they are.
        Ok(Resp::Err(e)) => bail!("{}: {e}", main.name),
        Ok(_) => bail!("unexpected answer"),
        Err(e) => e,
    };
    eprintln!("couldn't reach {}: {why:#}", main.name);
    // Another extra may have taken over already: copy from that one.
    if let Some((p, epoch, _)) = serving_instead(home, ep).await {
        *silent_since = None;
        edit(home, |s| {
            s.epoch = epoch;
            s.peers.retain(|x| x.id != p.id);
            s.peers.insert(0, p);
            Ok(())
        })?;
        return Ok(false);
    }
    let silent = silent_since.get_or_insert_with(Instant::now).elapsed();
    let after = takeover_after();
    // Several extras take turns, so that only one steps in.
    let me = side_key(home)?.public().to_string();
    let ahead = st.peers.iter().skip(1).filter(|p| p.id < me).count() as u64;
    let due = st.server.is_some() && silent.as_secs() >= after + ahead * (after / 4);
    if !due || !online(ep).await {
        return Ok(false);
    }
    if main_id_answers(home, ep).await? {
        if !st.orphaned {
            crate::alerts::notify(
                home,
                "Buddybackup: check your extra server",
                &format!("{} is running, but this extra server can't copy from it. Add it as an extra again.", main.name),
                true,
            );
            edit(home, |s| {
                s.orphaned = true;
                Ok(())
            })?;
        }
        return Ok(false);
    }
    if st.orphaned {
        return Ok(false);
    }
    step_up(home, &main.name).map(|()| true)
}

fn step_up(home: &Home, main: &str) -> Result<()> {
    take_over(home)?;
    let then = if load(home).for_good {
        "It stays the main one."
    } else {
        "When the old one is back it takes over again by itself."
    };
    crate::alerts::notify(
        home,
        "Buddybackup: an extra server took over",
        &format!("This computer is your server now, in place of {main}. {then}"),
        true,
    );
    Ok(())
}

/// `bb run` on an extra server.
pub async fn run(home: Arc<Home>) -> Result<()> {
    let ep = side_endpoint(&home, vec![ALPN.to_vec()]).await?;
    let id = side_key(&home)?.public().to_string();
    let router = Router::builder(ep.clone())
        .accept(ALPN, Handler(home.clone()))
        .spawn();
    crate::update::spawn_settle(home.clone());
    let busy: crate::update::Busy = Arc::default();
    crate::update::spawn_auto(home.clone(), id.clone(), vec![busy.clone()]);
    println!("running as an extra server. side id: {id}");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    // Stopping doesn't wait for a round that is busy trying a server that is gone.
    let stop = async {
        tokio::select! {
            r = tokio::signal::ctrl_c() => { let _ = r; }
            _ = term.recv() => {}
        }
    };
    let work = async {
        let mut silent_since = None;
        loop {
            let took = {
                let _g = busy.lock().await;
                round(&home, &ep, &mut silent_since).await
            };
            match took {
                Ok(true) => break,
                Ok(false) => {}
                Err(e) => eprintln!("{e:#}"),
            }
            // Sooner if the owner asks to take over now.
            let until = Instant::now() + every();
            while Instant::now() < until && load(&home).take_now.is_none() {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    };
    let took_over = tokio::select! {
        _ = stop => false,
        _ = work => true,
    };
    if took_over {
        let _ = tokio::time::timeout(Duration::from_secs(3), router.shutdown()).await;
        return restart();
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), router.shutdown()).await;
    Ok(())
}

/// `bb extra --code ...`: make this computer an extra server.
pub async fn join(
    home: &Home,
    code: &str,
    name: Option<String>,
    store: Option<PathBuf>,
) -> Result<String> {
    let body = code
        .trim()
        .strip_prefix(PREFIX)
        .context("that isn't an extra-server code (they start with bbext1-)")?;
    let c: Code = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(body)
            .context("the code is damaged")?,
    )
    .context("the code is damaged")?;
    let cfg = home.config()?;
    ensure!(
        cfg.node.is_none() && cfg.agent.is_none(),
        "this computer already does something in Buddybackup; an extra server needs a fresh one (or a fresh --home)"
    );
    std::fs::create_dir_all(&home.0)?;
    let store = store.unwrap_or_else(|| home.0.join("store"));
    std::fs::create_dir_all(store.join("own"))?;
    let name = name.unwrap_or_else(crate::service::machine_name);
    let main = Peer {
        id: c.id,
        name: "your server".into(),
        addr: c.addr,
        last_seen: None,
        problem: None,
    };
    let ep = side_endpoint(home, vec![]).await?;
    let joined = call(
        &ep,
        &main,
        &Req::Join {
            token: c.token,
            name,
            addr: std::env::var("BB_SIDE_ADDR").ok().filter(|a| !a.is_empty()),
        },
        None,
        None,
    )
    .await;
    ep.close().await;
    let Resp::Joined {
        name: main_name,
        epoch,
    } = joined.context("couldn't join your server (is it on and up to date?)")?
    else {
        bail!("unexpected answer");
    };
    edit(home, |s| {
        s.epoch = epoch;
        s.store = Some(store);
        s.dropped = false;
        s.peers = vec![Peer {
            name: main_name.clone(),
            ..main
        }];
        Ok(())
    })?;
    home.edit_config(|c| {
        c.roles = vec!["extra".into()];
        Ok(())
    })?;
    Ok(format!(
        "This computer is now an extra server for {main_name}: it copies everything from it, and stands in for it if it goes away. It holds your key, so only use a computer you control."
    ))
}
