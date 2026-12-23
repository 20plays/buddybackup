//! Extra servers: more always-on computers of the same owner that hold a full copy of the main
//! server, and take its place if it stays away.
//!
//! Each server has a permanent "side" key of its own, used only for this. An extra pulls from
//! the main: the owner's encrypted copies, the records about computers and friends, and the
//! owner's key. Agents, friends and controllers all dial the main by its node ID, which comes
//! from that key, so an extra that takes over under the same ID needs no changes anywhere else.
//!
//! - Nothing is removed from an extra just because the main no longer has it: only what the
//!   main's records say was deleted. A main that lost its disk is refilled, not copied.
//! - Every takeover raises `epoch`. A server that finds a peer serving with a higher one (the
//!   old main coming back) stops serving under the shared ID and becomes an extra.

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
use std::time::Duration;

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

/// How long the main must be silent before an extra takes over.
fn takeover_after() -> u64 {
    secs("BB_TAKEOVER_SECS", 48 * 3600)
}

fn every() -> Duration {
    Duration::from_secs(secs("BB_EXTRA_EVERY", 300))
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
    #[serde(default)]
    main_answered: u64,
    #[serde(default)]
    alerted: bool,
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
}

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
        extras: st.peers,
        unpinned: read_json(&node.store.join("unpinned.json")),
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
            Req::Join { .. } | Req::Epoch => unreachable!("answered above"),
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

/// A peer that is serving in our place (a higher epoch).
async fn serving_instead(home: &Home, ep: &Endpoint) -> Option<(Peer, u64)> {
    let st = load(home);
    let me = side_key(home).ok()?.public().to_string();
    for p in st.peers {
        if let Ok(Resp::Epoch { serving, epoch }) = call(ep, &p, &Req::Epoch, None, None).await {
            // Two that took over at once: the lower ID keeps serving.
            if serving && (epoch > st.epoch || (epoch == st.epoch && epoch > 0 && p.id < me)) {
                return Some((p, epoch));
            }
        }
    }
    None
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
    let now = home::now();
    edit(home, |s| {
        s.epoch += 1;
        s.took_over_at = Some(now);
        s.alerted = false;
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
        s.main_answered = home::now();
        s.alerted = false;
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
        "Buddybackup: your old server is back",
        &format!(
            "{} stays your server. The old one is now an extra copy of it.{lost}",
            main.name
        ),
        !own_items.is_empty(),
    );
    Ok(())
}

/// Before serving: has another server taken this one's place while it was away? Then step down.
/// Returns whether it did.
pub async fn check_replaced(home: &Home) -> Result<bool> {
    if load(home).peers.is_empty() {
        return Ok(false);
    }
    let ep = side_endpoint(home, vec![]).await?;
    let found = serving_instead(home, &ep).await;
    ep.close().await;
    match found {
        Some((p, epoch)) => {
            step_down(home, p, epoch)?;
            Ok(true)
        }
        None => Ok(false),
    }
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
            tokio::time::sleep(every()).await;
            if let Some((p, epoch)) = serving_instead(&home, &ep).await {
                match step_down(&home, p, epoch).and_then(|()| restart()) {
                    Ok(()) => {}
                    Err(e) => {
                        eprintln!("couldn't step down: {e:#}");
                        std::process::exit(75);
                    }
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

/// One round on an extra. Returns true when it has just taken over.
async fn round(home: &Home, ep: &Endpoint) -> Result<bool> {
    let st = load(home);
    if st.dropped {
        return Ok(false);
    }
    let main = st
        .peers
        .first()
        .context("this extra has no main server")?
        .clone();
    let why = match ask(ep, &main, &Req::Epoch, None, None).await {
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
        }) if epoch >= st.epoch => {
            edit(home, |s| {
                s.main_answered = home::now();
                s.alerted = false;
                Ok(())
            })?;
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
    if let Some((p, epoch)) = serving_instead(home, ep).await {
        edit(home, |s| {
            s.epoch = epoch;
            s.main_answered = home::now();
            s.peers.retain(|x| x.id != p.id);
            s.peers.insert(0, p);
            Ok(())
        })?;
        return Ok(false);
    }
    let silent = home::now().saturating_sub(st.main_answered);
    let after = takeover_after();
    // Several extras take turns, so that only one steps in.
    let me = side_key(home)?.public().to_string();
    let ahead = st.peers.iter().skip(1).filter(|p| p.id < me).count() as u64;
    let due = st.server.is_some() && silent >= after + ahead * (after / 4);
    if silent < after / 8 || !online(ep).await {
        return Ok(false);
    }
    let answers = due && main_id_answers(home, ep).await?;
    if !due || answers {
        if !st.alerted {
            let what = if answers {
                format!("{} is running, but this extra server can't copy from it. Add it as an extra again.", main.name)
            } else {
                format!(
                    "{} hasn't answered. If it stays away, this extra server takes over in about {} hours.",
                    main.name,
                    after.saturating_sub(silent) / 3600
                )
            };
            crate::alerts::notify(home, "Buddybackup: check your server", &what, true);
            edit(home, |s| {
                s.alerted = true;
                Ok(())
            })?;
        }
        return Ok(false);
    }
    take_over(home)?;
    crate::alerts::notify(
        home,
        "Buddybackup: an extra server took over",
        &format!(
            "{} stayed away, so this computer is your server now. Nothing else needs changing.",
            main.name
        ),
        true,
    );
    Ok(true)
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
        loop {
            let took = {
                let _g = busy.lock().await;
                round(&home, &ep).await
            };
            match took {
                Ok(true) => break,
                Ok(false) => {}
                Err(e) => eprintln!("{e:#}"),
            }
            tokio::time::sleep(every()).await;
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
        s.main_answered = home::now();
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
        "This computer is now an extra server for {main_name}: it copies everything from it, and takes over if it stays away for two days. It holds your key, so only use a computer you control."
    ))
}
