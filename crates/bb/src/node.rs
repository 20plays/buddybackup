//! The node role: keeps this owner's own copies, replicates them to friends' nodes over
//! iroh, and stores friends' copies. Three kinds of caller, told apart by node ID:
//!   - the owner's own machines (enrolled with a ticket): put, fetch, pin, delete, status;
//!   - group members (friends): put/get/list *their own* items in a folder keyed by their
//!     node ID, so one friend can never read or touch another's;
//!   - strangers with an invite token: may join the group once.

use crate::home::{self, Home, Member, NodeCfg};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use bb_core::store::{self, ItemState, LocalStore};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;

pub const OWNER_ALPN: &[u8] = b"buddybackup/node/0";
pub const PEER_ALPN: &[u8] = b"buddybackup/peer/0";
pub const JOIN_ALPN: &[u8] = b"buddybackup/join/0";
const INVITE_PREFIX: &str = "bbinv1-";
const MAX_HEADER: u32 = 1024 * 1024;
const TOMBSTONE_KEEP_SECS: u64 = 7 * 24 * 3600;
const SYNC_EVERY: Duration = Duration::from_secs(300);
/// A status younger than this is served from memory; an older one is refreshed in the background.
const STATUS_FRESH_SECS: u64 = 60;
/// The encrypted list of item names, kept as an ordinary item so friends hold it too. After a
/// total loss, `bb recover` gets it back, so items can be found by name again.
pub const NAMES_ITEM: &str = "__bb_names__";

/// Item names starting with this are bb's own and can't be used by anyone else.
pub fn is_reserved(item: &str) -> bool {
    item.starts_with("__bb")
}

/// A file in the node's scratch space that must be deleted once it has been sent
/// (decrypted copies and copies fetched from friends).
pub fn is_scratch_blob(p: &Path) -> bool {
    p.file_name().is_some_and(|n| {
        let n = n.to_string_lossy();
        n.starts_with("plain.") || n.starts_with("fetched.")
    })
}

// -------------------------------------------------------------------- wire

#[derive(Debug, Serialize, Deserialize)]
pub enum PeerReq {
    /// Followed by `size` raw bytes.
    Put {
        key: String,
        slot: String,
        sha256: String,
        size: u64,
        /// Low-priority data (loose files) waits when this friend is nearly full; app data never does.
        #[serde(default)]
        low: bool,
    },
    /// Answered with `PeerResp::Blob` then raw bytes.
    Get {
        key: String,
        slot: String,
    },
    Delete {
        key: String,
    },
    Undelete {
        key: String,
    },
    Unpin {
        key: String,
    },
    List,
    /// The group's signed member list.
    Members,
    /// A member pushes the group as it holds it; others take what verifies.
    SetMembers {
        members: Vec<Member>,
        meta: crate::group::GroupMeta,
        /// Who may invite, and signed invites, removals and leaves (missing before 0.4).
        #[serde(default)]
        extra: crate::group::Extra,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum PeerResp {
    Ok,
    Full {
        used: u64,
        quota: u64,
    },
    Err(String),
    List {
        items: Vec<(String, ItemState)>,
        used: u64,
        quota: u64,
        /// The friend's bb version (missing from versions before 0.3).
        #[serde(default)]
        version: Option<String>,
    },
    Group {
        members: Vec<Member>,
        meta: Option<crate::group::GroupMeta>,
        #[serde(default)]
        extra: crate::group::Extra,
    },
    Blob {
        sha256: String,
        size: u64,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum OwnerReq {
    /// Followed by `size` raw bytes.
    Put {
        item: String,
        sha256: String,
        size: u64,
        #[serde(default)]
        low: bool,
    },
    Get {
        item: String,
        pinned: bool,
    },
    /// Like Get, but the node decrypts first (for agents that hold no key). The answer is the
    /// plain snapshot stream, sent over the encrypted connection only to enrolled machines.
    GetPlain {
        item: String,
        pinned: bool,
    },
    Status,
    Pin {
        item: String,
        /// Replace an existing pin (which is then lost).
        #[serde(default)]
        replace: bool,
    },
    Unpin {
        item: String,
    },
    Delete {
        item: String,
    },
    Undelete {
        item: String,
    },
    Sync,
    /// A one-time invite for a friend (creator only).
    Invite,
    /// A ticket a friend can use to recover after losing everything.
    RecoveryTicket,
    /// The 24 recovery words, kept here until the owner confirms they wrote them down.
    Phrase,
    /// The owner wrote the words down: delete them from this server.
    PhraseDone,
    /// Join a friend's group with their invite (done by this node, so it can live on the server).
    Join {
        invite: String,
        name: String,
        addr: Option<String>,
    },
    /// A one-time ticket so one of the owner's own machines (an agent in a container) can use this node.
    MachineTicket,
    /// Has the machine given this machine ticket connected? (Its host name and a ticket for us.)
    Joined {
        code: String,
    },
    /// Remove a friend from the group (the creator, or someone they appointed).
    Remove {
        name: String,
    },
    /// Leave the group this node is in, and start a group of one.
    Leave,
    /// Creator only: who may invite (owner, appointed, everyone) and whom they appoint (names).
    GroupSettings {
        policy: String,
        admins: Vec<String>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum OwnerResp {
    Ok { note: String },
    Err(String),
    Blob { sha256: String, size: u64 },
    Status(NodeStatus),
}

/// What one friend holds for us: item states, bytes used, quota, their bb version.
type PeerList = (HashMap<String, ItemState>, u64, u64, Option<String>);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeStatus {
    pub items: Vec<ItemCoverage>,
    pub peers: Vec<PeerInfo>,
    pub wanted_copies: usize,
    pub warnings: Vec<String>,
    /// This node holds the group key and can decrypt for key-less agents.
    #[serde(default)]
    pub has_key: bool,
    /// Who runs the group and what this node may do in it (missing before 0.4).
    #[serde(default)]
    pub group: Option<GroupView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupView {
    /// The creator's name.
    pub creator: String,
    /// "creator", "appointed" or "member".
    pub role: String,
    /// owner, appointed or everyone.
    pub policy: String,
    /// Names of the people the creator appointed.
    pub admins: Vec<String>,
    pub can_invite: bool,
    /// Names this node may remove.
    pub can_remove: Vec<String>,
}

pub fn group_view(home: &Home) -> Option<GroupView> {
    let st = crate::group::State::load(home)?;
    let me = home.secret_key().ok()?.public().to_string();
    let eff = st.effective();
    let name = |id: &str| eff.iter().find(|m| m.id == id).map(|m| m.name.clone());
    let admins = st.admins();
    Some(GroupView {
        creator: name(st.creator()).unwrap_or_else(|| "the creator".into()),
        role: if me == st.creator() {
            "creator"
        } else if admins.contains(&me) {
            "appointed"
        } else {
            "member"
        }
        .into(),
        policy: st.policy().as_str().into(),
        admins: admins.iter().filter_map(|a| name(a)).collect(),
        can_invite: st.can_invite(&me),
        can_remove: eff
            .iter()
            .filter(|m| st.can_remove(&me, &m.id))
            .map(|m| m.name.clone())
            .collect(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub name: String,
    pub reachable: bool,
    pub used: u64,
    pub quota: u64,
    /// What this friend holds for you.
    pub holding: usize,
    /// Their bb version, when they could be reached (None: unreachable, or older than 0.3).
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemCoverage {
    pub name: String,
    /// The opaque store key (so a cached status can be refreshed from the store).
    #[serde(default)]
    pub key: String,
    pub state: ItemState,
    /// Friends holding a verified-hash match of the current copy.
    pub holders: Vec<String>,
    pub pin_holders: Vec<String>,
}

pub(crate) async fn write_msg<T: Serialize>(
    send: &mut iroh::endpoint::SendStream,
    m: &T,
) -> Result<()> {
    let b = serde_json::to_vec(m)?;
    send.write_all(&(b.len() as u32).to_be_bytes()).await?;
    send.write_all(&b).await?;
    Ok(())
}

pub(crate) async fn read_msg<T: for<'a> Deserialize<'a>>(
    recv: &mut iroh::endpoint::RecvStream,
) -> Result<T> {
    let mut l = [0u8; 4];
    recv.read_exact(&mut l).await?;
    let n = u32::from_be_bytes(l);
    ensure!(n <= MAX_HEADER, "message too large");
    let mut b = vec![0u8; n as usize];
    recv.read_exact(&mut b).await?;
    Ok(serde_json::from_slice(&b)?)
}

/// A transfer may take as long as it needs while it keeps moving; it fails after this long
/// with nothing moving (so a big backup over a slow relay isn't cut off, but a dead link is noticed).
fn stall_limit() -> Duration {
    Duration::from_secs(
        std::env::var("BB_STALL_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(120),
    )
}

/// How long to wait for an answer (not counting the time a body takes to move).
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(600);

/// Copy everything from `r` to `w`, failing only if nothing moves for `stall_limit()`.
async fn copy_moving<R, W>(r: &mut R, w: &mut W) -> Result<u64>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    copy_moving_within(r, w, stall_limit()).await
}

async fn copy_moving_within<R, W>(r: &mut R, w: &mut W, stall: Duration) -> Result<u64>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;
    let stalled = || {
        anyhow::anyhow!(
            "the transfer stalled (nothing moved for {} seconds)",
            stall.as_secs()
        )
    };
    let mut buf = vec![0u8; 256 * 1024];
    let mut n = 0u64;
    loop {
        let k = tokio::time::timeout(stall, r.read(&mut buf))
            .await
            .map_err(|_| stalled())??;
        if k == 0 {
            break;
        }
        tokio::time::timeout(stall, w.write_all(&buf[..k]))
            .await
            .map_err(|_| stalled())??;
        n += k as u64;
    }
    Ok(n)
}

pub(crate) async fn send_file(send: &mut iroh::endpoint::SendStream, path: &Path) -> Result<()> {
    let mut f = tokio::fs::File::open(path).await?;
    copy_moving(&mut f, send).await?;
    Ok(())
}

/// Read exactly `size` bytes of body into `dest`.
pub(crate) async fn recv_file(
    recv: &mut iroh::endpoint::RecvStream,
    dest: &Path,
    size: u64,
) -> Result<()> {
    let mut f = tokio::fs::File::create(dest).await?;
    let mut limited = recv.take(size);
    let n = copy_moving(&mut limited, &mut f).await?;
    ensure!(n == size, "the transfer ended early ({n} of {size} bytes)");
    f.sync_all().await?;
    Ok(())
}

/// One request and its answer on `conn`, with an optional body each way. Waiting for the
/// answer is limited to `answer_within`; a body takes as long as it needs while it moves.
pub(crate) async fn exchange<Q: Serialize, A: for<'a> Deserialize<'a>>(
    conn: &Connection,
    req: &Q,
    upload: Option<&Path>,
    answer_within: Duration,
    body_size: impl Fn(&A) -> Option<u64>,
    download: Option<&Path>,
) -> Result<A> {
    let slow = || anyhow::anyhow!("took too long to answer");
    let (mut send, mut recv) = tokio::time::timeout(answer_within, conn.open_bi())
        .await
        .map_err(|_| slow())??;
    tokio::time::timeout(answer_within, write_msg(&mut send, req))
        .await
        .map_err(|_| slow())??;
    if let Some(p) = upload {
        send_file(&mut send, p).await?;
    }
    send.finish()?;
    let resp: A = tokio::time::timeout(answer_within, read_msg(&mut recv))
        .await
        .map_err(|_| slow())??;
    if let (Some(size), Some(d)) = (body_size(&resp), download) {
        recv_file(&mut recv, d, size).await?;
    }
    Ok(resp)
}

/// Machines on different releases may not understand each other fully. Everyone updates
/// themselves from 0.3 on (each within about 12 hours of a release), so a small difference is
/// normal for a while; a friend on a version that can't update itself has to do it once by hand.
pub fn version_warning(name: &str, reachable: bool, theirs: Option<&str>) -> Option<String> {
    if !reachable {
        return None;
    }
    let mine = crate::version::current();
    let Some(t) = theirs else {
        return Some(format!("{name} runs an old bb (before 0.3) that can't update itself. Ask them to click \"Update all\" on the Computers page of their app once; after that it keeps itself up to date"));
    };
    let minor = |v: &str| {
        crate::version::parse_parts(v)
            .into_iter()
            .take(2)
            .collect::<Vec<_>>()
    };
    if minor(t) == minor(mine) {
        return None;
    }
    Some(match crate::version::cmp(t, mine) {
        std::cmp::Ordering::Less => format!("{name} is on bb {t} and this server on {mine}. Theirs updates itself, usually within 12 hours; until then some things may not work between you"),
        _ => format!("{name} is already on bb {t} and this server on {mine}. This one updates itself, usually within 12 hours"),
    })
}

// -------------------------------------------------------------- node state

#[derive(Clone)]
pub struct Node {
    pub home: Arc<Home>,
    pub ep: Endpoint,
    pub(crate) lock: Arc<tokio::sync::Mutex<()>>, // serialises group.json / invites / sync passes
    /// The last sync's result, so a status request doesn't have to call every friend.
    last: Arc<std::sync::Mutex<Option<(u64, NodeStatus)>>>,
    syncing: Arc<std::sync::atomic::AtomicBool>,
    /// Per friend: when they were last reachable, and whether an alert went out about them.
    seen: Arc<std::sync::Mutex<HashMap<String, (u64, bool)>>>,
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Node")
    }
}

#[derive(Clone, Debug)]
pub struct OwnerHandler(pub Node);
#[derive(Clone, Debug)]
pub struct PeerHandler(pub Node);
#[derive(Clone, Debug)]
pub struct JoinHandler(pub Node);

impl Node {
    pub fn new(home: Arc<Home>, ep: Endpoint) -> Self {
        Node {
            home,
            ep,
            lock: Arc::new(tokio::sync::Mutex::new(())),
            last: Arc::default(),
            syncing: Arc::default(),
            seen: Arc::default(),
        }
    }

    fn cfg(&self) -> Result<NodeCfg> {
        self.home.node_cfg()
    }

    fn own(&self) -> Result<LocalStore> {
        LocalStore::open(self.cfg()?.store.join("own"))
    }

    fn replicas(&self, owner: &str) -> Result<LocalStore> {
        ensure!(
            owner.len() == 64 && owner.bytes().all(|b| b.is_ascii_hexdigit()),
            "bad owner id"
        );
        LocalStore::open(
            self.cfg()?
                .store
                .join("replicas")
                .join(owner.to_ascii_lowercase()),
        )
    }

    fn me(&self) -> String {
        self.ep.id().to_string()
    }

    fn names_path(&self) -> Result<PathBuf> {
        Ok(self.cfg()?.store.join("own").join("names.json"))
    }

    fn names(&self) -> HashMap<String, String> {
        self.names_path()
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn putters_path(&self) -> Result<PathBuf> {
        Ok(self.cfg()?.store.join("own").join("putters.json"))
    }

    /// Which linked agent (node ID) put this item here, if one did.
    pub fn putter(&self, item: &str) -> Option<String> {
        let m: HashMap<String, String> = self
            .putters_path()
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        m.get(item).cloned()
    }

    fn set_putter(&self, item: &str, id: &str) -> Result<()> {
        let p = self.putters_path()?;
        self.home.locked(|| {
            let mut m: HashMap<String, String> = std::fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            if m.get(item).map(String::as_str) == Some(id) {
                return Ok(());
            }
            m.insert(item.to_string(), id.to_string());
            home::write_private(&p, &serde_json::to_string(&m)?)
        })
    }

    fn low_path(&self) -> Result<PathBuf> {
        Ok(self.cfg()?.store.join("own").join("lowprio.json"))
    }

    fn low_keys(&self) -> Vec<String> {
        self.low_path()
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn set_low(&self, item: &str, low: bool) -> Result<()> {
        let key = store::item_key(item);
        let mut v = self.low_keys();
        let had = v.contains(&key);
        if low && !had {
            v.push(key);
        } else if !low && had {
            v.retain(|k| k != &key);
        } else {
            return Ok(());
        }
        let p = self.low_path()?;
        std::fs::create_dir_all(p.parent().unwrap())?;
        home::write_private(&p, &serde_json::to_string(&v)?)
    }

    fn remember_name(&self, item: &str) -> Result<()> {
        if item == NAMES_ITEM {
            return Ok(());
        }
        let mut n = self.names();
        if n.insert(store::item_key(item), item.to_string()).is_none() {
            let p = self.names_path()?;
            std::fs::create_dir_all(p.parent().unwrap())?;
            home::write_private(&p, &serde_json::to_string_pretty(&n)?)?;
            self.publish_names(&n)?;
        }
        Ok(())
    }

    /// Store the name list, encrypted to the owner's key, as an item friends keep too.
    /// Needs this node to hold the key (a server always does); otherwise it is skipped.
    fn publish_names(&self, names: &HashMap<String, String>) -> Result<()> {
        let Some(idp) = self.cfg()?.identity else {
            return Ok(());
        };
        let rec = bb_core::crypto::parse_recipient(
            &bb_core::crypto::recipient_from_identity_file(&idp)?,
        )?;
        let blob = bb_core::crypto::encrypt_bytes(&rec, serde_json::to_string(names)?.as_bytes())?;
        let own = self.own()?;
        let inc = own.begin(NAMES_ITEM)?;
        std::fs::write(&inc.path, &blob)?;
        let (sha, size) = store::sha256_file(&inc.path)?;
        own.commit(inc, &sha, size)?;
        Ok(())
    }

    fn tombstones(&self) -> HashMap<String, u64> {
        self.cfg()
            .ok()
            .and_then(|c| std::fs::read(c.store.join("tombstones.json")).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_tombstones(&self, t: &HashMap<String, u64>) -> Result<()> {
        home::write_private(
            &self.cfg()?.store.join("tombstones.json"),
            &serde_json::to_string(t)?,
        )
    }

    fn member_addr(&self, m: &Member) -> Result<EndpointAddr> {
        let id: EndpointId = m.id.parse().context("bad member id")?;
        let mut a = EndpointAddr::new(id);
        if let Some(s) = &m.addr {
            a = a.with_ip_addr(s.parse().with_context(|| format!("bad address {s}"))?);
        }
        Ok(a)
    }

    /// Other members, in this item's deterministic placement order.
    pub fn placement(&self, key: &str) -> Vec<Member> {
        let me = self.me();
        let mut v: Vec<Member> = self
            .home
            .members()
            .into_iter()
            .filter(|m| m.id != me)
            .collect();
        v.sort_by_key(|m| {
            let mut h = Sha256::new();
            h.update(key.as_bytes());
            h.update(m.id.as_bytes());
            h.finalize().to_vec()
        });
        v
    }

    // ----------------------------------------------------- calling friends

    async fn connect(&self, m: &Member, alpn: &[u8]) -> Result<Connection> {
        let addr = self.member_addr(m)?;
        match tokio::time::timeout(Duration::from_secs(10), self.ep.connect(addr, alpn)).await {
            Err(_) => bail!("{} didn't answer", m.name),
            Ok(Err(e)) => bail!("couldn't reach {}: {e:#}", m.name),
            Ok(Ok(c)) => Ok(c),
        }
    }

    /// One request to a friend. `upload` streams a file after the header; `download`
    /// receives the raw body that follows a `Blob` answer.
    async fn call(
        &self,
        m: &Member,
        req: &PeerReq,
        upload: Option<&Path>,
        download: Option<&Path>,
    ) -> Result<PeerResp> {
        let conn = self.connect(m, PEER_ALPN).await?;
        let blob = |r: &PeerResp| match r {
            PeerResp::Blob { size, .. } => Some(*size),
            _ => None,
        };
        let r = exchange(&conn, req, upload, ANSWER_WITHIN, blob, download).await;
        conn.close(0u32.into(), b"done");
        r.map_err(|e| anyhow::anyhow!("{}: {e:#}", m.name))
    }

    async fn peer_list(&self, m: &Member) -> Result<PeerList> {
        match self.call(m, &PeerReq::List, None, None).await? {
            PeerResp::List {
                items,
                used,
                quota,
                version,
            } => Ok((items.into_iter().collect(), used, quota, version)),
            PeerResp::Err(e) => bail!("{e}"),
            _ => bail!("unexpected answer"),
        }
    }

    // ------------------------------------------------------------- syncing

    /// Make friends match this node's own store: copies where missing, delete countdowns,
    /// pins. Returns what it saw. Safe to run any time and as often as wanted.
    pub async fn sync(&self) -> Result<NodeStatus> {
        let _g = self.lock.lock().await;
        let cfg = self.cfg()?;
        let own = self.own()?;
        let now = home::now();
        // Local housekeeping first: finish expired deletes, remember them so friends that
        // were offline are told too.
        let swept = own.sweep(now)?;
        let mut tombs = self.tombstones();
        for k in swept {
            tombs.insert(k, now);
        }
        tombs.retain(|_, t| *t + TOMBSTONE_KEEP_SECS > now);
        self.save_tombstones(&tombs)?;

        self.merge_members().await;
        let members = self.home.members();
        let me = self.me();
        let friends: Vec<Member> = members.into_iter().filter(|m| m.id != me).collect();
        let names = self.names();
        if !names.is_empty() && own.state(NAMES_ITEM).current.is_none() {
            if let Err(e) = self.publish_names(&names) {
                eprintln!("couldn't save the list of item names: {e:#}");
            }
        }
        let names_key = store::item_key(NAMES_ITEM);
        let keys: Vec<String> = own.keys();
        let mut warnings = vec![];

        // What each friend holds for us.
        let mut views: HashMap<String, Option<PeerList>> = HashMap::new();
        for m in &friends {
            match self.peer_list(m).await {
                Ok(v) => {
                    views.insert(m.id.clone(), Some(v));
                }
                Err(e) => {
                    warnings.push(format!("{} is unreachable: {e:#}", m.name));
                    views.insert(m.id.clone(), None);
                }
            }
        }

        let low_keys = self.low_keys();
        let mut coverage = vec![];
        for key in &keys {
            let st = own.state(&format!("key:{key}"));
            let item_ref = format!("key:{key}");
            let order = self.placement(key);
            let want = cfg.copies;
            let mut cur_holders: Vec<String> = vec![];
            let mut pin_holders: Vec<String> = vec![];

            // Current copy.
            if let Some(cur) = &st.current {
                let mut have = 0usize;
                for m in &order {
                    let Some(Some((theirs, _, _, _))) = views.get(&m.id) else {
                        continue;
                    };
                    let t = theirs.get(key);
                    let holds = t
                        .and_then(|t| t.current.as_ref())
                        .is_some_and(|c| c.sha256 == cur.sha256);
                    if holds {
                        have += 1;
                        cur_holders.push(m.name.clone());
                    } else if have < want && st.pending_delete.is_none() {
                        // placement spill: a failed friend is skipped, the next one is tried
                        match own.current_verified(&item_ref) {
                            Ok((blob, _)) => {
                                match self
                                    .call(
                                        m,
                                        &PeerReq::Put {
                                            key: key.clone(),
                                            slot: "current".into(),
                                            sha256: cur.sha256.clone(),
                                            size: cur.size,
                                            low: low_keys.contains(key),
                                        },
                                        Some(&blob),
                                        None,
                                    )
                                    .await
                                {
                                    Ok(PeerResp::Ok) => {
                                        have += 1;
                                        cur_holders.push(m.name.clone());
                                    }
                                    Ok(PeerResp::Full { used, quota }) => warnings.push(format!(
                                        "{} is full ({} of {} bytes); using another friend",
                                        m.name, used, quota
                                    )),
                                    Ok(PeerResp::Err(e)) => {
                                        warnings.push(format!("{} refused a copy: {e}", m.name))
                                    }
                                    Ok(_) => {}
                                    Err(e) => {
                                        warnings.push(format!("copy to {} failed: {e:#}", m.name))
                                    }
                                }
                            }
                            Err(e) => {
                                warnings.push(format!(
                                    "local copy of {} is unusable: {e:#}",
                                    names.get(key).unwrap_or(key)
                                ));
                                break;
                            }
                        }
                    }
                }
                // Friends past the ones that are needed, still holding an older copy: it would
                // never be refreshed, so let it go (after the usual 6 hours).
                if have >= want {
                    for m in &order {
                        if cur_holders.contains(&m.name) {
                            continue;
                        }
                        let Some(Some((theirs, _, _, _))) = views.get(&m.id) else {
                            continue;
                        };
                        let stale = theirs.get(key).is_some_and(|t| {
                            t.pending_delete.is_none()
                                && t.current.as_ref().is_some_and(|c| c.sha256 != cur.sha256)
                        });
                        if stale {
                            let _ = self
                                .call(m, &PeerReq::Delete { key: key.clone() }, None, None)
                                .await;
                        }
                    }
                }
            }
            // Pin, delete countdown, tombstones: apply to every friend that holds something.
            for m in &order {
                let Some(Some((theirs, _, _, _))) = views.get(&m.id) else {
                    continue;
                };
                let t = theirs.get(key).cloned().unwrap_or(ItemState {
                    current: None,
                    pinned: None,
                    pending_delete: None,
                });
                // pin
                match (&st.pinned, &t.pinned) {
                    (Some(p), tp)
                        if tp.as_ref().map(|x| x.sha256.as_str()) != Some(p.sha256.as_str()) =>
                    {
                        // only the friends chosen for the current copy hold the pin, plus any who already do
                        let chosen = cur_holders.contains(&m.name) || tp.is_some();
                        if chosen {
                            if let Ok((blob, _)) = own.pinned_verified(&item_ref) {
                                match self
                                    .call(
                                        m,
                                        &PeerReq::Put {
                                            key: key.clone(),
                                            slot: "pinned".into(),
                                            sha256: p.sha256.clone(),
                                            size: p.size,
                                            low: low_keys.contains(key),
                                        },
                                        Some(&blob),
                                        None,
                                    )
                                    .await
                                {
                                    Ok(PeerResp::Ok) => pin_holders.push(m.name.clone()),
                                    Ok(PeerResp::Full { .. }) => warnings.push(format!(
                                        "{} has no room for the pinned copy",
                                        m.name
                                    )),
                                    Ok(PeerResp::Err(e)) => {
                                        warnings.push(format!("{} refused the pin: {e}", m.name))
                                    }
                                    Ok(_) => {}
                                    Err(e) => {
                                        warnings.push(format!("pin to {} failed: {e:#}", m.name))
                                    }
                                }
                            }
                        }
                    }
                    (Some(_), Some(_)) => pin_holders.push(m.name.clone()),
                    (None, Some(_)) => {
                        let _ = self
                            .call(m, &PeerReq::Unpin { key: key.clone() }, None, None)
                            .await;
                    }
                    _ => {}
                }
                // delete countdown
                if t.current.is_some() {
                    match (st.pending_delete.is_some(), t.pending_delete.is_some()) {
                        (true, false) => {
                            let _ = self
                                .call(m, &PeerReq::Delete { key: key.clone() }, None, None)
                                .await;
                        }
                        (false, true) if cur_holders.contains(&m.name) => {
                            let _ = self
                                .call(m, &PeerReq::Undelete { key: key.clone() }, None, None)
                                .await;
                        }
                        _ => {}
                    }
                }
            }
            if *key == names_key {
                continue; // bb's own name list: replicated like the rest, never shown
            }
            coverage.push(ItemCoverage {
                name: names.get(key).cloned().unwrap_or_else(|| key.clone()),
                key: key.clone(),
                state: st,
                holders: cur_holders,
                pin_holders,
            });
        }
        // Items swept here that some friend still holds: tell them to delete.
        for key in tombs.keys() {
            for m in &friends {
                if let Some(Some((theirs, _, _, _))) = views.get(&m.id) {
                    if theirs
                        .get(key)
                        .is_some_and(|t| t.current.is_some() && t.pending_delete.is_none())
                    {
                        let _ = self
                            .call(m, &PeerReq::Delete { key: key.clone() }, None, None)
                            .await;
                    }
                }
            }
        }
        let mut peers = vec![];
        for m in &friends {
            match views.get(&m.id) {
                Some(Some((theirs, used, quota, version))) => {
                    let holding = theirs
                        .values()
                        .filter(|t| t.current.is_some() || t.pinned.is_some())
                        .count();
                    peers.push(PeerInfo {
                        name: m.name.clone(),
                        reachable: true,
                        used: *used,
                        quota: *quota,
                        holding,
                        version: version.clone(),
                    });
                }
                _ => peers.push(PeerInfo {
                    name: m.name.clone(),
                    reachable: false,
                    used: 0,
                    quota: 0,
                    holding: 0,
                    version: None,
                }),
            }
        }
        self.alert_unreachable(&peers);
        // With no friends in the group yet, missing friend copies are expected, not a warning.
        if !friends.is_empty() {
            let reachable = peers.iter().filter(|p| p.reachable).count();
            if reachable < cfg.copies {
                warnings.insert(
                    0,
                    format!(
                        "Only {reachable} friend(s) reachable; {} copies wanted",
                        cfg.copies
                    ),
                );
            }
            for c in &coverage {
                if c.state.current.is_some()
                    && c.state.pending_delete.is_none()
                    && c.holders.len() < cfg.copies
                {
                    warnings.push(format!(
                        "`{}` has {} of {} friend copies",
                        c.name,
                        c.holders.len(),
                        cfg.copies
                    ));
                }
            }
        }
        for p in &peers {
            if let Some(w) = version_warning(&p.name, p.reachable, p.version.as_deref()) {
                warnings.push(w);
            }
        }
        for p in &peers {
            if p.reachable && p.quota > 0 && p.used * 5 >= p.quota * 4 {
                warnings.push(format!(
                    "{} is {}% full for you",
                    p.name,
                    p.used * 100 / p.quota
                ));
            }
        }
        let status = NodeStatus {
            items: coverage,
            peers,
            wanted_copies: cfg.copies,
            warnings,
            has_key: cfg.identity.is_some(),
            group: group_view(&self.home),
        };
        *self.last.lock().unwrap() = Some((home::now(), status.clone()));
        Ok(status)
    }

    /// Tell the owner once when a friend has been out of reach for a day, and once when they're back.
    fn alert_unreachable(&self, peers: &[PeerInfo]) {
        let after = std::env::var("BB_UNREACHABLE_ALERT_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(24 * 3600u64);
        let now = home::now();
        let mut out = vec![];
        // Kept on disk too, so a restart (an update) neither forgets an outage nor announces it twice.
        let file = self
            .cfg()
            .map(|c| c.store.join("own").join("friends-seen.json"))
            .ok();
        {
            let mut seen = self.seen.lock().unwrap();
            if seen.is_empty() {
                if let Some(m) = file
                    .as_ref()
                    .and_then(|f| std::fs::read(f).ok())
                    .and_then(|b| serde_json::from_slice(&b).ok())
                {
                    *seen = m;
                }
            }
            for p in peers {
                let e = seen.entry(p.name.clone()).or_insert((now, false));
                if p.reachable {
                    if e.1 {
                        out.push((format!("{} is reachable again", p.name), format!("{}'s server can be reached again; their copies of your backups are being checked.", p.name), false));
                    }
                    *e = (now, false);
                } else if !e.1 && now.saturating_sub(e.0) >= after {
                    e.1 = true;
                    out.push((format!("{} can't be reached", p.name), format!("{}'s server hasn't been reachable for {} hours, so it isn't keeping your copies up to date. It may be off or offline; ask them.", p.name, now.saturating_sub(e.0) / 3600), true));
                }
            }
            if let (Some(f), Ok(text)) = (&file, serde_json::to_string(&*seen)) {
                let _ = home::write_private(f, &text);
            }
        }
        for (t, b, u) in out {
            crate::alerts::notify(&self.home, &t, &b, u);
        }
    }

    /// What friends hold, without calling them all every time: the last sync's answer with
    /// this node's own item states read fresh. A stale answer is refreshed in the background.
    pub async fn status(&self) -> Result<NodeStatus> {
        let cached = self.last.lock().unwrap().clone();
        let Some((at, mut s)) = cached else {
            return self.sync().await;
        };
        // Who is in the group, and what we may do in it, can change between syncs.
        s.group = group_view(&self.home);
        let names: Vec<String> = self.home.members().into_iter().map(|m| m.name).collect();
        s.peers.retain(|p| names.contains(&p.name));
        if home::now().saturating_sub(at) > STATUS_FRESH_SECS
            && !self.syncing.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let n = self.clone();
            tokio::spawn(async move {
                if let Err(e) = n.sync().await {
                    eprintln!("sync failed: {e:#}");
                }
                n.syncing.store(false, std::sync::atomic::Ordering::SeqCst);
            });
        }
        let own = self.own()?;
        for c in &mut s.items {
            if !c.key.is_empty() {
                c.state = own.state(&format!("key:{}", c.key));
            }
        }
        // Items stored since that sync aren't in it yet.
        let names = self.names();
        for k in own.keys() {
            if k != store::item_key(NAMES_ITEM) && !s.items.iter().any(|c| c.key == k) {
                let state = own.state(&format!("key:{k}"));
                s.items.push(ItemCoverage {
                    name: names.get(&k).cloned().unwrap_or_else(|| k.clone()),
                    key: k,
                    state,
                    holders: vec![],
                    pin_holders: vec![],
                });
            }
        }
        Ok(s)
    }

    /// Pull the member list from other members; adopt the newest one the creator signed.
    async fn merge_members(&self) {
        let me = self.me();
        for m in self.home.members() {
            if m.id == me {
                continue;
            }
            if let Ok(PeerResp::Group {
                members,
                meta: Some(meta),
                extra,
            }) = self.call(&m, &PeerReq::Members, None, None).await
            {
                let _ = crate::group::adopt(&self.home, members, meta, extra);
            }
        }
        // The creator signs what is in effect as the new base list, so friends on older
        // versions (which only read that list) see invites, removals and leaves too.
        if let Ok(Some(st)) = crate::group::fold(&self.home) {
            push_members(self, &st, None).await;
        }
    }

    // ------------------------------------------------------- owner requests

    /// Take a finished encrypted blob from `src`, make it the current copy, replicate.
    async fn owner_put(
        &self,
        item: &str,
        sha: &str,
        size: u64,
        low: bool,
        src: &Path,
    ) -> Result<String> {
        let own = self.own()?;
        let inc = own.begin(item)?;
        if let Err(e) = std::fs::copy(src, &inc.path) {
            let _ = std::fs::remove_file(&inc.path);
            return Err(e.into());
        }
        own.commit(inc, sha, size)?;
        self.remember_name(item)?;
        self.set_low(item, low)?;
        // Replicate now rather than waiting for the timer.
        let st = self.sync().await?;
        let held = st
            .items
            .iter()
            .find(|c| c.name == item)
            .map(|c| c.holders.len())
            .unwrap_or(0);
        let mut note = format!(
            "stored; {held} of {} friend copies in place",
            st.wanted_copies
        );
        for w in st.warnings.iter().take(3) {
            note.push_str(&format!("\nwarning: {w}"));
        }
        Ok(note)
    }

    async fn owner_op(
        &self,
        item: &str,
        f: impl FnOnce(&LocalStore, &str) -> Result<String>,
    ) -> Result<String> {
        let own = self.own()?;
        let mut note = f(&own, item)?;
        let st = self.sync().await?;
        if let Some(c) = st.items.iter().find(|c| c.name == item) {
            note.push_str(&format!("; friends holding it: {}", c.holders.len()));
        }
        Ok(note)
    }
}

/// Who is asking the node. Agents linked to a node are less trusted than your controller.
#[derive(Debug, Clone)]
pub enum Caller {
    /// Same process (agent and node on one install), or the owner's own controller.
    Local,
    Controller,
    /// A linked agent, by node ID: confined to the items it put there itself.
    Agent(String),
}

impl ProtocolHandler for OwnerHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id().to_string();
        let Some(who) = self.0.home.controllers().into_iter().find(|c| c.id == peer) else {
            eprintln!("refused a non-owner machine at the node ({})", &peer[..8]);
            conn.close(1u32.into(), b"not one of your machines");
            return Ok(());
        };
        let caller = if who.is_agent() {
            Caller::Agent(peer.clone())
        } else {
            Caller::Controller
        };
        let node = self.0.clone();
        let r: Result<()> = async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let req: OwnerReq = read_msg(&mut recv).await?;
            let mut blob_to_send: Option<PathBuf> = None;
            let resp = match handle_owner(&node, req, &mut recv, &mut blob_to_send, caller.clone())
                .await
            {
                Ok(r) => r,
                Err(e) => OwnerResp::Err(format!("{e:#}")),
            };
            write_msg(&mut send, &resp).await?;
            if let Some(p) = blob_to_send {
                let sent = send_file(&mut send, &p).await;
                if is_scratch_blob(&p) {
                    let _ = std::fs::remove_file(&p); // decrypted or fetched scratch copy: never leave it behind, even if the link dropped
                }
                sent?;
            }
            send.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(10), conn.closed()).await;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            eprintln!("owner request failed: {e:#}");
        }
        Ok(())
    }
}

async fn handle_owner(
    node: &Node,
    req: OwnerReq,
    recv: &mut iroh::endpoint::RecvStream,
    out: &mut Option<PathBuf>,
    caller: Caller,
) -> Result<OwnerResp> {
    if let OwnerReq::Put { size, .. } = req {
        // Receive the body to a scratch file first, so a dropped connection never half-writes.
        let scratch = node.cfg()?.store.join("scratch");
        std::fs::create_dir_all(&scratch)?;
        let tmp = home::TempFile::new(scratch.join(format!("put.{}.tmp", home::unique())));
        recv_file(recv, tmp.path(), size).await?;
        return owner_local(node, req, Some(tmp.path()), out, caller).await;
    }
    owner_local(node, req, None, out, caller).await
}

/// Every owner operation, with a Put body given as a finished file. The network handler
/// and an agent on the same install both end up here.
pub async fn owner_local(
    node: &Node,
    req: OwnerReq,
    body: Option<&Path>,
    out: &mut Option<PathBuf>,
    caller: Caller,
) -> Result<OwnerResp> {
    let named = match &req {
        OwnerReq::Put { item, .. }
        | OwnerReq::Get { item, .. }
        | OwnerReq::GetPlain { item, .. }
        | OwnerReq::Pin { item, .. }
        | OwnerReq::Unpin { item }
        | OwnerReq::Delete { item }
        | OwnerReq::Undelete { item } => Some(item.as_str()),
        _ => None,
    };
    if named.is_some_and(is_reserved) {
        bail!("names starting with __bb are bb's own; pick another name");
    }
    if let Caller::Agent(id) = &caller {
        // A linked agent may only touch what it put here itself, and can't administer the node.
        let item = match &req {
            OwnerReq::Invite
            | OwnerReq::RecoveryTicket
            | OwnerReq::MachineTicket
            | OwnerReq::Joined { .. }
            | OwnerReq::Phrase
            | OwnerReq::PhraseDone
            | OwnerReq::Join { .. }
            | OwnerReq::Remove { .. }
            | OwnerReq::Leave
            | OwnerReq::GroupSettings { .. } => {
                bail!("only your controller can do that, not an agent")
            }
            OwnerReq::Put { item, .. }
            | OwnerReq::Get { item, .. }
            | OwnerReq::GetPlain { item, .. }
            | OwnerReq::Pin { item, .. }
            | OwnerReq::Unpin { item }
            | OwnerReq::Delete { item }
            | OwnerReq::Undelete { item } => Some(item.clone()),
            OwnerReq::Status | OwnerReq::Sync => None,
        };
        if let Some(item) = item {
            match node.putter(&item) {
                Some(p) if &p != id => bail!("another computer already backs up something called `{item}` here. Give this one a different name"),
                None if !matches!(req, OwnerReq::Put { .. }) => bail!("`{item}` isn't one of this agent's items"),
                None if node.names().contains_key(&store::item_key(&item)) => bail!("another computer already backs up something called `{item}` here. Give this one a different name"),
                _ => {}
            }
        }
    }
    let put_item = match (&req, &caller) {
        (OwnerReq::Put { item, .. }, Caller::Agent(_)) => Some(item.clone()),
        _ => None,
    };
    let resp = owner_local_inner(node, req, body, out).await?;
    if let (Some(item), Caller::Agent(id)) = (put_item, &caller) {
        node.set_putter(&item, id)?;
    }
    Ok(match (resp, &caller) {
        // An agent sees only its own items in status.
        (OwnerResp::Status(mut s), Caller::Agent(id)) => {
            s.items
                .retain(|c| node.putter(&c.name).as_deref() == Some(id.as_str()));
            OwnerResp::Status(s)
        }
        (r, _) => r,
    })
}

async fn owner_local_inner(
    node: &Node,
    req: OwnerReq,
    body: Option<&Path>,
    out: &mut Option<PathBuf>,
) -> Result<OwnerResp> {
    Ok(match req {
        OwnerReq::Put { item, sha256, size, low } => {
            let src = body.context("put without a body")?;
            OwnerResp::Ok { note: node.owner_put(&item, &sha256, size, low, src).await? }
        }
        OwnerReq::Get { item, pinned } => {
            let own = node.own()?;
            let local = if pinned { own.pinned_verified(&item) } else { own.current_verified(&item) };
            let (path, meta) = match local {
                Ok(x) => x,
                Err(_) => fetch_from_friends(node, &item, pinned).await?, // a scratch copy, deleted once sent
            };
            *out = Some(path);
            OwnerResp::Blob { sha256: meta.sha256, size: meta.size }
        }
        OwnerReq::GetPlain { item, pinned } => {
            let idp = node.cfg()?.identity.context("this node doesn't hold the group key. Give it one with `bb node key <identity file>`")?;
            let own = node.own()?;
            let local = if pinned { own.pinned_verified(&item) } else { own.current_verified(&item) };
            let (blob, _) = match local {
                Ok(x) => x,
                Err(_) => fetch_from_friends(node, &item, pinned).await?,
            };
            let _fetched = is_scratch_blob(&blob).then(|| home::TempFile::new(blob.clone()));
            let scratch = node.cfg()?.store.join("scratch");
            std::fs::create_dir_all(&scratch)?;
            // Decrypted data: deleted on any error here, and by the sender once it has gone out.
            let plain = home::TempFile::new(scratch.join(format!("plain.{}.tmp", home::unique())));
            let p2 = plain.path().to_path_buf();
            tokio::task::spawn_blocking(move || bb_core::restore::decrypt_to(&blob, &bb_core::ops::load_identity(&idp)?, &p2)).await??;
            let (sha256, size) = store::sha256_file(plain.path())?;
            *out = Some(plain.keep());
            OwnerResp::Blob { sha256, size }
        }
        OwnerReq::Status => OwnerResp::Status(node.status().await?),
        OwnerReq::Invite => OwnerResp::Ok { note: make_invite(&node.home)? },
        OwnerReq::Phrase => OwnerResp::Ok { note: std::fs::read_to_string(node.home.0.join("recovery-phrase.txt")).map(|t| t.trim().to_string()).unwrap_or_default() },
        OwnerReq::PhraseDone => {
            let _ = std::fs::remove_file(node.home.0.join("recovery-phrase.txt"));
            OwnerResp::Ok { note: String::new() }
        }
        OwnerReq::Join { invite, name, addr } => OwnerResp::Ok { note: join(&node.home, &invite, &name, addr.filter(|a| !a.is_empty())).await? },
        OwnerReq::RecoveryTicket => OwnerResp::Ok { note: make_recovery_ticket(&node.home)? },
        OwnerReq::MachineTicket => OwnerResp::Ok { note: crate::net::make_ticket(&node.home, crate::net::TicketFor::Agent)? },
        OwnerReq::Joined { code } => OwnerResp::Ok {
            note: match crate::net::find_join(&node.home, &code)? {
                Some((name, ticket)) => serde_json::json!({ "name": name, "ticket": ticket }).to_string(),
                None => String::new(),
            },
        },
        OwnerReq::Remove { name } => OwnerResp::Ok { note: remove_member(node, &name).await? },
        OwnerReq::Leave => OwnerResp::Ok { note: leave_group(node).await? },
        OwnerReq::GroupSettings { policy, admins } => OwnerResp::Ok { note: group_settings(node, &policy, &admins).await? },
        OwnerReq::Sync => {
            let s = node.sync().await?;
            OwnerResp::Ok { note: format!("synced; {} warning(s)", s.warnings.len()) }
        }
        OwnerReq::Pin { item, replace } => OwnerResp::Ok {
            note: node.owner_op(&item, move |own, i| {
                if let Some(p) = own.state(i).pinned {
                    ensure!(replace, "`{i}` already has a safety copy (from {} ago). Replacing it loses that copy for good, so it has to be asked for on purpose", fmt_secs(home::now().saturating_sub(p.created_unix)));
                }
                own.pin(i)?;
                Ok("pinned the current verified copy".into())
            }).await?,
        },
        OwnerReq::Unpin { item } => OwnerResp::Ok {
            note: node.owner_op(&item, |own, i| {
                own.unpin(i)?;
                Ok("unpinned".into())
            }).await?,
        },
        OwnerReq::Delete { item } => OwnerResp::Ok {
            note: node.owner_op(&item, |own, i| {
                let d = own.mark_delete(i, home::now())?;
                Ok(format!("pending delete; friends remove it in {} (undo any time before)", fmt_secs(d.saturating_sub(home::now()))))
            }).await?,
        },
        OwnerReq::Undelete { item } => OwnerResp::Ok {
            note: node.owner_op(&item, |own, i| {
                ensure!(own.undelete(i)?, "`{i}` is not pending delete (it may already be gone)");
                Ok("undeleted".into())
            }).await?,
        },
    })
}

fn fmt_secs(s: u64) -> String {
    format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
}

/// The local copy is missing or unusable: ask friends in placement order; skip any copy
/// whose bytes do not match the hash it advertises.
async fn fetch_from_friends(
    node: &Node,
    item: &str,
    pinned: bool,
) -> Result<(PathBuf, store::BlobMeta)> {
    let key = store::item_key(item);
    let cfg = node.cfg()?;
    let tmp_dir = cfg.store.join("scratch");
    std::fs::create_dir_all(&tmp_dir)?;
    let mut last = String::from("no friends in the group yet");
    for m in node.placement(&key) {
        let dest = tmp_dir.join(format!("fetched.{key}.{}.tmp", home::unique()));
        let slot = if pinned { "pinned" } else { "current" };
        match node
            .call(
                &m,
                &PeerReq::Get {
                    key: key.clone(),
                    slot: slot.into(),
                },
                None,
                Some(&dest),
            )
            .await
        {
            Ok(PeerResp::Blob { sha256, size }) => {
                let (sha, n) = store::sha256_file(&dest)?;
                if sha == sha256 && n == size {
                    return Ok((
                        dest,
                        store::BlobMeta {
                            sha256: sha,
                            size: n,
                            created_unix: home::now(),
                        },
                    ));
                }
                last = format!("{} sent a copy whose hash did not match; skipped", m.name);
                let _ = std::fs::remove_file(&dest);
            }
            Ok(PeerResp::Err(e)) => last = format!("{}: {e}", m.name),
            Ok(_) => {}
            Err(e) => last = format!("{e:#}"),
        }
        let _ = std::fs::remove_file(&dest);
    }
    bail!("couldn't get `{item}` from any friend: {last}")
}

// --------------------------------------------------------- friends' requests

impl ProtocolHandler for PeerHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id().to_string();
        if !self.0.home.members().iter().any(|m| m.id == peer) {
            eprintln!("refused a non-member ({})", &peer[..8]);
            conn.close(1u32.into(), b"not in this group");
            return Ok(());
        }
        let node = self.0.clone();
        let r: Result<()> = async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let req: PeerReq = read_msg(&mut recv).await?;
            let mut blob: Option<PathBuf> = None;
            let resp = match handle_peer(&node, &peer, req, &mut recv, &mut blob).await {
                Ok(r) => r,
                Err(e) => PeerResp::Err(format!("{e:#}")),
            };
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
            eprintln!("friend request from {} failed: {e:#}", &peer[..8]);
        }
        Ok(())
    }
}

fn check_key(k: &str) -> Result<String> {
    ensure!(store::is_key(k), "bad item key");
    Ok(format!("key:{k}"))
}

async fn handle_peer(
    node: &Node,
    peer: &str,
    req: PeerReq,
    recv: &mut iroh::endpoint::RecvStream,
    out: &mut Option<PathBuf>,
) -> Result<PeerResp> {
    let cfg = node.cfg()?;
    let st = node.replicas(peer)?; // this friend's own folder, nobody else's
    Ok(match req {
        PeerReq::Put {
            key,
            slot,
            sha256,
            size,
            low,
        } => {
            ensure!(slot == "current" || slot == "pinned", "bad slot");
            let item = check_key(&key)?;
            // Quota: only growth counts; replacing a copy frees its old bytes.
            let old = if slot == "pinned" {
                st.pinned_size(&item)
            } else {
                st.current_size(&item)
            };
            let used = st.usage();
            if used.saturating_sub(old) + size > cfg.quota_bytes {
                return Ok(PeerResp::Full {
                    used,
                    quota: cfg.quota_bytes,
                });
            }
            // Low-priority data (loose files) doesn't take the last 10%: it waits, so app data never has to.
            if low && old == 0 && used + size > cfg.quota_bytes / 10 * 9 {
                return Ok(PeerResp::Full {
                    used,
                    quota: cfg.quota_bytes,
                });
            }
            let inc = st.begin(&item)?;
            if let Err(e) = recv_file(recv, &inc.path, size).await {
                let _ = std::fs::remove_file(&inc.path);
                return Err(e);
            }
            st.commit_slot(inc, &sha256, size, &slot)?;
            PeerResp::Ok
        }
        PeerReq::Get { key, slot } => {
            let item = check_key(&key)?;
            let r = if slot == "pinned" {
                st.pinned_verified(&item)
            } else {
                st.current_verified(&item)
            };
            match r {
                Ok((p, m)) => {
                    *out = Some(p);
                    PeerResp::Blob {
                        sha256: m.sha256,
                        size: m.size,
                    }
                }
                Err(e) => PeerResp::Err(format!("{e:#}")),
            }
        }
        PeerReq::Delete { key } => {
            st.mark_delete(&check_key(&key)?, home::now())?;
            PeerResp::Ok
        }
        PeerReq::Undelete { key } => {
            st.undelete(&check_key(&key)?)?;
            PeerResp::Ok
        }
        PeerReq::Unpin { key } => {
            st.unpin(&check_key(&key)?)?;
            PeerResp::Ok
        }
        PeerReq::List => PeerResp::List {
            items: st
                .keys()
                .into_iter()
                .map(|k| {
                    let s = st.state(&format!("key:{k}"));
                    (k, s)
                })
                .collect(),
            used: st.usage(),
            quota: cfg.quota_bytes,
            version: Some(crate::version::current().to_string()),
        },
        PeerReq::Members => PeerResp::Group {
            members: node.home.group_base(),
            meta: node.home.group_meta(),
            extra: node.home.group_extra(),
        },
        PeerReq::SetMembers {
            members,
            meta,
            extra,
        } => {
            let _g = node.lock.lock().await;
            match crate::group::adopt(&node.home, members, meta, extra) {
                Ok(changed) => {
                    // On the creator's node, sign the change into the base list right away
                    // (friends on older versions only read that), and pass it on.
                    if changed {
                        if let Ok(Some(st)) = crate::group::fold(&node.home) {
                            let n = node.clone();
                            tokio::spawn(async move {
                                push_members(&n, &st, None).await;
                            });
                        }
                    }
                    // Answer with what we now hold, so a sender can see we kept it (versions
                    // before 0.4 answer a bare Ok and drop what they don't understand).
                    PeerResp::Group {
                        members: node.home.group_base(),
                        meta: node.home.group_meta(),
                        extra: node.home.group_extra(),
                    }
                }
                Err(e) => PeerResp::Err(format!("{e:#}")),
            }
        }
    })
}

/// Friends' replicas expire on their own clock: run this every minute. Copies held for
/// someone who is no longer in the group start their 6-hour countdown, and half-received
/// uploads older than a day are removed.
pub fn sweep_replicas(node: &Node) {
    let Ok(cfg) = node.cfg() else { return };
    let now = home::now();
    let members: Vec<String> = node
        .home
        .members()
        .into_iter()
        .map(|m| m.id.to_ascii_lowercase())
        .collect();
    let dir = cfg.store.join("replicas");
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let Ok(st) = LocalStore::open(e.path()) else {
                continue;
            };
            let owner = e.file_name().to_string_lossy().to_ascii_lowercase();
            if !members.is_empty() && !members.contains(&owner) {
                for k in st.keys() {
                    let _ = st.mark_delete(&format!("key:{k}"), now);
                }
            }
            let _ = st.sweep(now);
            st.clean_stale_temp(24 * 3600);
        }
    }
    if let Ok(o) = node.own() {
        let _ = o.sweep(now);
        o.clean_stale_temp(24 * 3600);
    }
}

pub fn spawn_background(node: Node) {
    let n = node.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let n2 = n.clone();
            let _ = tokio::task::spawn_blocking(move || sweep_replicas(&n2)).await;
        }
    });
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SYNC_EVERY).await;
            if let Err(e) = node.sync().await {
                eprintln!("sync failed: {e:#}");
            }
        }
    });
}

// ------------------------------------------------------------ joining a group

#[derive(Debug, Serialize, Deserialize)]
struct JoinReq {
    token: String,
    name: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)] // one answer per join
enum JoinResp {
    Ok {
        inviter: Member,
        members: Vec<Member>,
        meta: crate::group::GroupMeta,
        #[serde(default)]
        extra: crate::group::Extra,
    },
    Err(String),
}

impl ProtocolHandler for JoinHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id().to_string();
        let node = self.0.clone();
        let r: Result<()> = async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let req: JoinReq = read_msg(&mut recv).await?;
            let resp = match join_redeem(&node, &peer, req).await {
                Ok(r) => r,
                Err(e) => JoinResp::Err(format!("{e:#}")),
            };
            write_msg(&mut send, &resp).await?;
            send.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(10), conn.closed()).await;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            eprintln!("join from {} failed: {e:#}", &peer[..8]);
        }
        Ok(())
    }
}

async fn join_redeem(node: &Node, peer: &str, req: JoinReq) -> Result<JoinResp> {
    let new_member;
    let st;
    {
        let _g = node.lock.lock().await;
        let mut inv = node.home.invites();
        let Some(pos) = inv.iter().position(|t| t.token == req.token) else {
            bail!("this invite doesn't work: it was already used, it expired, or it was never made here");
        };
        inv.remove(pos);
        node.home.save_invites(&inv)?;
        new_member = Member {
            id: peer.to_string(),
            name: req.name,
            addr: None,
        };
        // The creator signs a new base list; anyone else the group lets invite signs a record.
        let me = node.me();
        st = if node.home.group_meta().is_some_and(|m| m.creator == me) {
            crate::group::change(&node.home, |v| {
                if !v.iter().any(|x| x.id == peer) {
                    v.push(new_member.clone());
                }
                Ok(())
            })?
        } else {
            crate::group::add_by_invite(&node.home, peer, &new_member.name)?
        };
    }
    eprintln!("`{}` joined the group", new_member.name);
    push_members(node, &st, Some(peer)).await;
    let me = node.me();
    let inviter = st
        .effective()
        .into_iter()
        .find(|m| m.id == me)
        .context("this node isn't in its own group")?;
    Ok(JoinResp::Ok {
        inviter,
        members: st.base,
        meta: st.meta,
        extra: st.extra,
    })
}

/// Tell every other member about the group as we now hold it (best effort; they also pull it
/// on sync). Returns how many took it.
async fn push_members(node: &Node, st: &crate::group::State, skip: Option<&str>) -> usize {
    let me = node.me();
    let mut ok = 0;
    for m in node
        .home
        .members()
        .iter()
        .filter(|m| m.id != me && Some(m.id.as_str()) != skip)
    {
        if let Ok(PeerResp::Ok | PeerResp::Group { .. }) = node
            .call(
                m,
                &PeerReq::SetMembers {
                    members: st.base.clone(),
                    meta: st.meta.clone(),
                    extra: st.extra.clone(),
                },
                None,
                None,
            )
            .await
        {
            ok += 1;
        }
    }
    ok
}

/// Drop a member (the creator, or someone they appointed). They are refused from the next
/// request on.
pub async fn remove_member(node: &Node, name: &str) -> Result<String> {
    let victim = node
        .home
        .members()
        .into_iter()
        .find(|m| m.name == name)
        .with_context(|| format!("no member called `{name}`"))?;
    let st = {
        let _g = node.lock.lock().await;
        crate::group::remove(&node.home, &victim.id)?
    };
    // The removed member hears it too, so their server stops counting on this group.
    push_members(node, &st, None).await;
    let _ = node
        .call(
            &victim,
            &PeerReq::SetMembers {
                members: st.base.clone(),
                meta: st.meta.clone(),
                extra: st.extra.clone(),
            },
            None,
            None,
        )
        .await;
    Ok(format!(
        "Removed {name}. Others learn it now or on their next sync."
    ))
}

/// Leave the group: tell the others (at least one must hear it, and they pass it on), then
/// start a group of one. Friends' copies of our backups, and ours of theirs, go after 6 hours.
pub async fn leave_group(node: &Node) -> Result<String> {
    let me = node.me();
    let mine = node
        .home
        .members()
        .into_iter()
        .find(|m| m.id == me)
        .map(|m| m.name)
        .unwrap_or_else(|| "me".into());
    let others = node.home.members().iter().filter(|m| m.id != me).count();
    if others == 0 {
        return Ok("You're the only one in your group; there's nothing to leave.".into());
    }
    let _g = node.lock.lock().await;
    let (st, rec) = crate::group::leave_record(&node.home)?;
    // Count only friends who kept the record: versions before 0.4 answer "ok" but drop it.
    let mut kept = 0;
    for m in node.home.members().iter().filter(|m| m.id != me) {
        let req = PeerReq::SetMembers {
            members: st.base.clone(),
            meta: st.meta.clone(),
            extra: st.extra.clone(),
        };
        if let Ok(PeerResp::Group { extra, .. }) = node.call(m, &req, None, None).await {
            if extra.records.iter().any(|r| r.sig == rec.sig) {
                kept += 1;
            }
        }
    }
    // At least one must have it; they pass it on to the rest.
    ensure!(
        kept > 0,
        "couldn't reach anyone in the group who can take this (friends on a version before 0.4 can't); try again when a friend's server is online and updated"
    );
    crate::group::first_list(&node.home, &mine)?;
    Ok("You left the group. Your friends delete their copies of your backups after 6 hours, and you delete theirs. Invite friends or join another group to have copies kept again.".into())
}

/// Creator only: who may invite, and whom they appoint (by name).
pub async fn group_settings(node: &Node, policy: &str, admins: &[String]) -> Result<String> {
    let policy = crate::group::Policy::parse(policy)?;
    let eff = node.home.members();
    let ids = admins
        .iter()
        .map(|n| {
            eff.iter()
                .find(|m| &m.name == n)
                .map(|m| m.id.clone())
                .with_context(|| format!("no member called `{n}`"))
        })
        .collect::<Result<Vec<_>>>()?;
    let st = {
        let _g = node.lock.lock().await;
        crate::group::set_charter(&node.home, policy, ids)?
    };
    push_members(node, &st, None).await;
    Ok(match policy {
        crate::group::Policy::Owner => "Only you can invite people now.".into(),
        crate::group::Policy::Appointed if admins.is_empty() => {
            "Only you can invite people now (no one is appointed).".into()
        }
        crate::group::Policy::Appointed => format!(
            "You and {} can invite people and remove members.",
            admins.join(", ")
        ),
        crate::group::Policy::Everyone => format!(
            "Everyone in the group can invite people now.{}",
            if admins.is_empty() {
                String::new()
            } else {
                format!(" {} can also remove members.", admins.join(", "))
            }
        ),
    })
}

pub fn make_invite(home: &Home) -> Result<String> {
    home.node_cfg()?;
    let id = home.secret_key()?.public();
    let st = crate::group::State::load(home).context("this node has no group yet")?;
    if !st.can_invite(&id.to_string()) {
        let v = group_view(home);
        let who = match st.policy() {
            crate::group::Policy::Appointed if v.as_ref().is_some_and(|v| !v.admins.is_empty()) => {
                let v = v.unwrap();
                format!("{} or {}", v.creator, v.admins.join(", "))
            }
            _ => v.map_or("the group's creator".into(), |v| v.creator),
        };
        bail!("in this group only some people can invite; ask {who} for an invite");
    }
    let token = home::random_token()?;
    let mut inv = home.invites();
    inv.push(home::Ticket {
        token: hex::encode(token),
        expires_unix: home::now() + 24 * 3600,
        kind: None,
    });
    home.save_invites(&inv)?;
    let mut raw = id.as_bytes().to_vec();
    raw.extend_from_slice(&token);
    Ok(format!(
        "{INVITE_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
    ))
}

/// `bb node join <invite>`: become a member; learn the group.
pub async fn join(
    home: &Home,
    invite: &str,
    my_name: &str,
    inviter_addr: Option<String>,
) -> Result<String> {
    home.node_cfg()?;
    let me = home.secret_key()?.public().to_string();
    ensure!(
        home.members().iter().all(|m| m.id == me),
        "you're already in a group with friends; leave it first (Friends, then More)"
    );
    let body = invite
        .trim()
        .strip_prefix(INVITE_PREFIX)
        .context("not a buddybackup invite (they start with bbinv1-)")?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .context("the invite is damaged")?;
    ensure!(raw.len() == 48, "the invite is incomplete; copy all of it");
    let id =
        EndpointId::from_bytes(raw[..32].try_into().unwrap()).context("the invite is damaged")?;
    let token = hex::encode(&raw[32..]);
    let ep = crate::net::endpoint(home, vec![]).await?;
    let mut addr = EndpointAddr::new(id);
    if let Some(a) = &inviter_addr {
        addr = addr.with_ip_addr(a.parse().with_context(|| format!("bad address {a}"))?);
    }
    let conn =
        match tokio::time::timeout(Duration::from_secs(15), ep.connect(addr, JOIN_ALPN)).await {
            Err(_) => bail!("the inviter didn't answer; is their node running?"),
            Ok(Err(e)) => bail!("couldn't reach the inviter: {e:#}"),
            Ok(Ok(c)) => c,
        };
    let (mut send, mut recv) = conn.open_bi().await?;
    write_msg(
        &mut send,
        &JoinReq {
            token,
            name: my_name.to_string(),
        },
    )
    .await?;
    send.finish()?;
    let resp: JoinResp = read_msg(&mut recv).await?;
    conn.close(0u32.into(), b"done");
    ep.close().await;
    match resp {
        JoinResp::Err(e) => bail!("{e}"),
        JoinResp::Ok {
            mut inviter,
            members,
            meta,
            extra,
        } => {
            // We pin the creator the inviter names; the base list must be signed by them, and
            // the inviter must be someone that group lets invite (checked by its members too).
            ensure!(
                inviter.id == id.to_string(),
                "the invite's answer came from someone else; refusing"
            );
            let creator = meta.creator.clone();
            let st = crate::group::adopt_fresh(home, members, meta, extra, &creator)?;
            let eff = st.effective();
            ensure!(
                eff.iter().any(|m| m.id == inviter.id),
                "the person who invited you isn't in that group; refusing"
            );
            inviter.addr = inviter_addr;
            let mut v = home.members();
            if let Some(m) = v.iter_mut().find(|m| m.id == inviter.id) {
                m.addr = inviter.addr.clone();
            }
            let n = v.len();
            home.save_members(&v)?;
            Ok(format!("Joined {}'s group ({n} members).", inviter.name))
        }
    }
}

// --------------------------------------------------- owner-machine client side

/// Talk to our node as one of the owner's machines.
pub async fn owner_call(
    ep: &Endpoint,
    node: &EndpointAddr,
    req: &OwnerReq,
    upload: Option<&Path>,
    download: Option<&Path>,
    timeout: Duration,
) -> Result<OwnerResp> {
    let conn = match tokio::time::timeout(
        Duration::from_secs(15),
        ep.connect(node.clone(), OWNER_ALPN),
    )
    .await
    {
        Err(_) => bail!("the node didn't answer; it may be off or unreachable"),
        Ok(Err(e)) => bail!("couldn't reach the node: {e:#}"),
        Ok(Ok(c)) => c,
    };
    let blob = |r: &OwnerResp| match r {
        OwnerResp::Blob { size, .. } => Some(*size),
        _ => None,
    };
    let r = exchange(&conn, req, upload, timeout, blob, download).await;
    conn.close(0u32.into(), b"done");
    match r {
        Err(e) if format!("{e:#}").contains("took too long to answer") => {
            bail!("the node took too long to answer")
        }
        Err(e) if format!("{e:#}").contains("not one of your machines") => {
            bail!(
                "the node doesn't know this machine. Enroll it with a ticket from `bb node ticket`"
            )
        }
        r => r,
    }
}

// ----------------------------------------------------------------- recovery

const RECOVERY_PREFIX: &str = "bbrec1-";

/// On a friend's node: a ticket that lets an owner whose machines are gone find the group again.
/// It holds no secret: the friend recognises the rebuilt node by its node ID (the recovery
/// phrase re-creates it), so the ticket only says where to knock and who signs the list.
pub fn make_recovery_ticket(home: &Home) -> Result<String> {
    home.node_cfg()?;
    let meta = home.group_meta().context("this node isn't in a group")?;
    let me = home.secret_key()?.public();
    let creator: EndpointId = meta.creator.parse()?;
    let mut raw = me.as_bytes().to_vec();
    raw.extend_from_slice(creator.as_bytes());
    Ok(format!(
        "{RECOVERY_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
    ))
}

/// `bb recover`: with the node key restored from the phrase, re-learn the group from one
/// friend, then pull back every encrypted copy friends hold for us.
pub async fn recover(home: &Home, ticket: &str, friend_addr: Option<String>) -> Result<String> {
    let body = ticket.trim().strip_prefix(RECOVERY_PREFIX).context("not a recovery ticket (they start with bbrec1-). Ask a friend to run `bb node recovery-ticket`")?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .context("the ticket is damaged")?;
    ensure!(raw.len() == 64, "the ticket is incomplete; copy all of it");
    let friend =
        EndpointId::from_bytes(raw[..32].try_into().unwrap()).context("the ticket is damaged")?;
    let creator =
        EndpointId::from_bytes(raw[32..].try_into().unwrap()).context("the ticket is damaged")?;
    let ep = crate::net::endpoint(home, vec![]).await?;
    let node = Node::new(Arc::new(Home(home.0.clone())), ep.clone());
    let r = async {
        let f = Member { id: friend.to_string(), name: "friend".into(), addr: friend_addr.clone() };
        let (members, meta, extra) = match node.call(&f, &PeerReq::Members, None, None).await {
            Ok(PeerResp::Group { members, meta: Some(meta), extra }) => (members, meta, extra),
            Ok(_) => bail!("that friend sent no member list"),
            Err(e) => bail!("couldn't reach the friend: {e:#}. They must be online and know this node's ID (is the phrase right?)"),
        };
        crate::group::adopt_recovered(home, members, meta, extra, &creator.to_string())?;
        // Keep the friend's direct address for LANs.
        let mut v = home.members();
        if let Some(m) = v.iter_mut().find(|m| m.id == f.id) {
            m.addr = friend_addr;
        }
        home.save_members(&v)?;
        let own = node.own()?;
        let me = node.me();
        let (mut got, mut skipped) = (0usize, 0usize);
        for m in home.members().into_iter().filter(|m| m.id != me) {
            let Ok((theirs, _, _, _)) = node.peer_list(&m).await else { continue };
            for (key, st) in theirs {
                for (slot, meta) in [("current", st.current.as_ref()), ("pinned", st.pinned.as_ref())] {
                    let Some(meta) = meta else { continue };
                    let item = format!("key:{key}");
                    let have = if slot == "pinned" { own.pinned_verified(&item).ok() } else { own.current_verified(&item).ok() };
                    if have.is_some_and(|(_, h)| h.sha256 == meta.sha256) {
                        continue;
                    }
                    let tmp = node.cfg()?.store.join("scratch");
                    std::fs::create_dir_all(&tmp)?;
                    let dest = tmp.join(format!("recover.{key}.{slot}.{}.tmp", home::unique()));
                    match node.call(&m, &PeerReq::Get { key: key.clone(), slot: slot.into() }, None, Some(&dest)).await {
                        Ok(PeerResp::Blob { sha256, size }) => {
                            let (sha, n) = store::sha256_file(&dest)?;
                            if sha == sha256 && n == size && sha == meta.sha256 {
                                let inc = own.begin(&item)?;
                                std::fs::copy(&dest, &inc.path)?;
                                own.commit_slot(inc, &sha, size, slot)?;
                                got += 1;
                            } else {
                                skipped += 1; // damaged in transit or on that friend: try the next one
                            }
                        }
                        _ => skipped += 1,
                    }
                    let _ = std::fs::remove_file(&dest);
                }
            }
        }
        // Get the item names back, so items can be restored by name again.
        let mut listed = String::new();
        if let Ok((blob, _)) = own.current_verified(NAMES_ITEM) {
            let idp = node.cfg()?.identity.context("this node has no key")?;
            let names: Option<HashMap<String, String>> = std::fs::read(&blob)
                .ok()
                .and_then(|b| bb_core::crypto::decrypt_bytes(&bb_core::ops::load_identity(&idp).ok()?, &b).ok())
                .and_then(|b| serde_json::from_slice(&b).ok());
            if let Some(n) = names {
                let p = node.names_path()?;
                std::fs::create_dir_all(p.parent().unwrap())?;
                home::write_private(&p, &serde_json::to_string_pretty(&n)?)?;
                let mut v: Vec<&String> = n.values().collect();
                v.sort();
                listed = format!("\nYour items: {}. Add each one again with the same name (in the app, or `bb agent add-item`) and restore it.", v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "));
            }
        }
        Ok(format!("Rejoined the group ({} members). Recovered {got} encrypted copies from friends{}.{listed}", home.members().len(), if skipped > 0 { format!("; {skipped} unusable copies skipped") } else { String::new() }))
    }
    .await;
    ep.close().await;
    r
}

#[cfg(test)]
mod version_tests {
    #[tokio::test]
    async fn a_slow_transfer_is_fine_but_a_stalled_one_fails() {
        use tokio::io::AsyncWriteExt;
        let stall = std::time::Duration::from_millis(300);
        // Slow but moving: 10 chunks, 100 ms apart (1 s in all, well past the stall limit).
        let (mut tx, mut rx) = tokio::io::duplex(64);
        tokio::spawn(async move {
            for _ in 0..10 {
                tx.write_all(b"chunk").await.unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        });
        let mut out = vec![];
        assert_eq!(
            super::copy_moving_within(&mut rx, &mut out, stall)
                .await
                .unwrap(),
            50
        );
        // Stalled: the sender stays connected but sends nothing.
        let (tx2, mut rx2) = tokio::io::duplex(64);
        let e = super::copy_moving_within(&mut rx2, &mut out, stall)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("stalled"));
        drop(tx2);
    }
    #[test]
    fn friend_versions_are_explained() {
        let me = crate::version::current();
        assert!(super::version_warning("Ana", true, Some(me)).is_none());
        assert!(
            super::version_warning("Ana", false, None).is_none(),
            "unreachable: nothing to say about versions"
        );
        assert!(super::version_warning("Ana", true, None)
            .unwrap()
            .contains("Update all"));
        assert!(super::version_warning("Ana", true, Some("0.0.1"))
            .unwrap()
            .contains("Theirs updates itself"));
        assert!(super::version_warning("Ana", true, Some("99.0.0"))
            .unwrap()
            .contains("This one updates itself"));
    }
}
