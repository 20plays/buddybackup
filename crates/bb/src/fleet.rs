//! Your own machines, seen from your server: the devices that may manage everything (several,
//! if you like), the computers that back up here, and how a device gets back in after it was
//! reset.
//!
//! Your server is the one place that knows who your devices are. Each of your computers asks
//! it now and then (and at once when a device it doesn't know knocks) and follows its answer,
//! so a new device can manage everything after being added once, and a removed one is refused
//! everywhere. This adds no new power to lose: the server already holds the key that decrypts
//! your backups.
//!
//! Three ways in for a new or reset device, all ending in the same pairing code:
//!   - a code made by another of your devices (`OwnerReq::PairCode`);
//!   - a code printed by `bb server` on the server;
//!   - your 24 words: they derive the server's own key, so the device signs a one-time
//!     challenge with it (`REGAIN_ALPN`). The words themselves are never sent.

use crate::home::{self, AgentRef, Controller, Home, ItemCfg};
use crate::net;
use crate::node::{self, read_msg, write_msg, Node, OwnerReq, OwnerResp};
use anyhow::{bail, ensure, Context, Result};
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const REGAIN_ALPN: &[u8] = b"buddybackup/regain/0";

// -------------------------------------------------------------------- wire

/// Who may manage the owner's computers, as the server sees it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Roster {
    pub controllers: Vec<Controller>,
    /// Devices and computers whose access was taken away.
    #[serde(default)]
    pub revoked: Vec<String>,
}

/// One item as a computer has it set up, kept on the server so a replacement computer can
/// carry on with it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupItem {
    pub cfg: ItemCfg,
    #[serde(default)]
    pub github_account: Option<String>,
    /// The chosen repositories, when not all of them.
    #[serde(default)]
    pub github_repos: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Setup {
    name: String,
    at: u64,
    items: Vec<SetupItem>,
}

/// A computer that backs up to the server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Machine {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub addr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// The computer (its backing-up half) this device runs on, if it has one.
    pub machine: Option<String>,
    pub last_seen: Option<u64>,
    /// The device that is asking.
    pub me: bool,
}

/// A computer another one can take the place of: what it protected.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Replaceable {
    pub id: String,
    pub name: String,
    pub items: Vec<String>,
    pub last_seen: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub at: u64,
    /// "backup", "copy", "received", "check", "friend" or "problem".
    pub kind: String,
    pub text: String,
    /// For "received": who sent, how many backups and how much.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub who: String,
    #[serde(default)]
    pub n: u64,
    #[serde(default)]
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Fleet {
    pub devices: Vec<Device>,
    pub machines: Vec<Machine>,
    pub replaceable: Vec<Replaceable>,
    /// Devices and computers whose access was taken away.
    #[serde(default)]
    pub gone: Vec<String>,
    /// The latest things that happened, newest first.
    #[serde(default)]
    pub activity: Vec<Event>,
}

// ------------------------------------------------------------ server's records

#[derive(Debug, Default, Serialize, Deserialize)]
struct Book {
    #[serde(default)]
    machines: BTreeMap<String, Machine>,
    #[serde(default)]
    revoked: Vec<String>,
    #[serde(default)]
    setups: BTreeMap<String, Setup>,
}

fn read<T: serde::de::DeserializeOwned + Default>(home: &Home, f: &str) -> T {
    std::fs::read(home.0.join(f))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write<T: Serialize>(home: &Home, f: &str, v: &T) -> Result<()> {
    home::write_private(&home.0.join(f), &serde_json::to_string(v)?)
}

const BOOK: &str = "fleet.json";
const SEEN: &str = "seen.json";
const ACTIVITY: &str = "activity.json";
const KEEP_EVENTS: usize = 200;
/// Of those, this many places stay for what friends did: it is rare, while hourly backups
/// of your own would push it out within days.
const KEEP_THEIRS: usize = 20;

/// The newest `keep` events, without losing the latest from friends.
fn trim(v: &mut Vec<Event>, keep: usize) {
    let theirs = |e: &Event| matches!(e.kind.as_str(), "received" | "friend");
    let mut spare = keep.saturating_sub(v.iter().filter(|e| theirs(e)).count().min(KEEP_THEIRS));
    let mut kept = 0;
    v.retain(|e| {
        if theirs(e) && kept < KEEP_THEIRS {
            kept += 1;
            true
        } else if spare > 0 {
            spare -= 1;
            true
        } else {
            false
        }
    });
}

fn edit_book<T>(home: &Home, f: impl FnOnce(&mut Book) -> Result<T>) -> Result<T> {
    home.locked(|| {
        let mut b: Book = read(home, BOOK);
        let r = f(&mut b)?;
        write(home, BOOK, &b)?;
        Ok(r)
    })
}

/// Someone the server just let in (again): forget that their access was once taken away.
/// Call inside `home.locked`.
pub fn welcome_back(home: &Home, id: &str) -> Result<()> {
    let mut b: Book = read(home, BOOK);
    if b.revoked.iter().any(|r| r == id) {
        b.revoked.retain(|r| r != id);
        write(home, BOOK, &b)?;
    }
    Ok(())
}

/// Remember when one of the owner's machines last called (written at most once a minute each).
pub fn saw(home: &Home, id: &str) {
    let now = home::now();
    let seen: HashMap<String, u64> = read(home, SEEN);
    if seen.get(id).is_some_and(|t| now.saturating_sub(*t) < 60) {
        return;
    }
    let _ = home.locked(|| {
        let mut seen: HashMap<String, u64> = read(home, SEEN);
        seen.insert(id.to_string(), now);
        write(home, SEEN, &seen)
    });
}

/// Note something worth showing under "Recent activity".
pub fn log(home: &Home, kind: &str, text: impl Into<String>) {
    let e = Event {
        at: home::now(),
        kind: kind.into(),
        text: text.into(),
        who: String::new(),
        n: 0,
        bytes: 0,
    };
    let _ = home.locked(|| {
        let mut v: Vec<Event> = read(home, ACTIVITY);
        v.insert(0, e);
        trim(&mut v, KEEP_EVENTS);
        write(home, ACTIVITY, &v)
    });
}

/// A friend's backup arrived. Ones sent close together make one line.
pub fn received(home: &Home, who: &str, size: u64) {
    let now = home::now();
    let _ = home.locked(|| {
        let mut v: Vec<Event> = read(home, ACTIVITY);
        let recent = v.iter().position(|e| {
            e.kind == "received" && e.who == who && now.saturating_sub(e.at) < 10 * 60
        });
        let (mut n, mut bytes) = (1, size);
        if let Some(i) = recent {
            let e = v.remove(i);
            n += e.n;
            bytes += e.bytes;
        }
        let what = if n == 1 {
            "a backup".to_string()
        } else {
            format!("{n} backups")
        };
        v.insert(
            0,
            Event {
                at: now,
                kind: "received".into(),
                text: format!(
                    "Received {what} from {who} ({})",
                    crate::ui::human_size(bytes)
                ),
                who: who.into(),
                n,
                bytes,
            },
        );
        trim(&mut v, KEEP_EVENTS);
        write(home, ACTIVITY, &v)
    });
}

// --------------------------------------------------------- server: requests

fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

pub fn roster(home: &Home) -> Roster {
    let b: Book = read(home, BOOK);
    Roster {
        controllers: home
            .controllers()
            .into_iter()
            // Not the server's own controller half: it is no device of the owner's.
            .filter(|c| !c.is_agent() && c.name != "this computer")
            .collect(),
        revoked: b.revoked,
    }
}

/// An agent tells the server how it is set up.
pub fn save_setup(home: &Home, agent: &str, name: &str, items: Vec<SetupItem>) -> Result<()> {
    edit_book(home, |b| {
        b.setups.insert(
            agent.to_string(),
            Setup {
                name: name.to_string(),
                at: home::now(),
                items,
            },
        );
        Ok(())
    })
}

/// A device tells the server which computers it knows, and learns the rest.
pub fn fleet(
    node: &Node,
    caller: &str,
    me: Option<String>,
    host: &str,
    mine: Vec<Machine>,
) -> Result<Fleet> {
    let home = &node.home;
    let agents: Vec<Controller> = home
        .controllers()
        .into_iter()
        .filter(Controller::is_agent)
        .collect();
    let is_agent = |id: &str| agents.iter().any(|a| a.id == id);
    let (machines, gone) = edit_book(home, |b| {
        // Only computers that back up here: they follow this server on who may manage them.
        for m in mine {
            if !is_agent(&m.id) {
                continue;
            }
            let e = b.machines.entry(m.id.clone()).or_insert_with(|| m.clone());
            if e.addr.is_none() {
                e.addr = m.addr;
            }
        }
        // Every computer that backs up here, even if no device ever named it.
        for a in &agents {
            b.machines.entry(a.id.clone()).or_insert_with(|| Machine {
                id: a.id.clone(),
                name: a.name.clone(),
                addr: None,
            });
        }
        b.machines.retain(|id, _| is_agent(id));
        Ok((
            b.machines.values().cloned().collect::<Vec<_>>(),
            b.revoked.clone(),
        ))
    })?;
    // Remember which computer this device runs on (older pairings didn't say).
    home.locked(|| {
        let mut cs = home.controllers();
        if let Some(c) = cs.iter_mut().find(|c| c.id == caller) {
            if c.machine != me || (!host.is_empty() && c.name != host) {
                c.machine = me.clone();
                if !host.is_empty() {
                    c.name = host.to_string();
                }
                home.save_controllers(&cs)?;
            }
        }
        Ok(())
    })?;
    let seen: HashMap<String, u64> = read(home, SEEN);
    let devices = home
        .controllers()
        .into_iter()
        // The server's own controller half isn't a device of its own.
        .filter(|c| !c.is_agent() && c.name != "this computer")
        .map(|c| Device {
            last_seen: seen.get(&c.id).copied(),
            me: c.id == caller,
            id: c.id,
            name: c.name,
            machine: c.machine,
        })
        .collect();
    let mut activity: Vec<Event> = read(home, ACTIVITY);
    trim(&mut activity, 60);
    Ok(Fleet {
        devices,
        machines,
        gone,
        replaceable: replaceable(node, me.as_deref(), &seen),
        activity,
    })
}

fn replaceable(node: &Node, me: Option<&str>, seen: &HashMap<String, u64>) -> Vec<Replaceable> {
    let book: Book = read(&node.home, BOOK);
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (item, id) in node.putters() {
        // Without its setup (a computer from before 0.5) there is nothing to hand over once
        // its access is gone; adding the item again by name still finds the backup.
        if !book.revoked.contains(&id) || book.setups.contains_key(&id) {
            by.entry(id).or_default().push(item);
        }
    }
    for (id, s) in &book.setups {
        let v = by.entry(id.clone()).or_default();
        for i in &s.items {
            if !v.contains(&i.cfg.name) && !i.cfg.is_stopped() {
                v.push(i.cfg.name.clone());
            }
        }
    }
    let agents = node.home.controllers();
    by.into_iter()
        .filter(|(id, v)| Some(id.as_str()) != me && !v.is_empty())
        .map(|(id, mut items)| {
            items.sort();
            let name = book
                .machines
                .get(&id)
                .map(|m| m.name.clone())
                .or_else(|| book.setups.get(&id).map(|s| s.name.clone()))
                .or_else(|| agents.iter().find(|a| a.id == id).map(|a| a.name.clone()))
                .unwrap_or_else(|| format!("a computer ({})", short(&id)));
            Replaceable {
                last_seen: seen.get(&id).copied(),
                id,
                name,
                items,
            }
        })
        .collect()
}

pub fn rename(home: &Home, id: &str, name: &str, addr: Option<String>) -> Result<()> {
    edit_book(home, |b| {
        let m = b.machines.entry(id.to_string()).or_insert_with(|| Machine {
            id: id.to_string(),
            name: String::new(),
            addr: None,
        });
        m.name = name.to_string();
        if addr.is_some() {
            m.addr = addr;
        }
        Ok(())
    })
}

/// Take away a device's or computer's access, here and (through the roster) everywhere.
/// What a computer backed up stays, and another one can still take its place.
pub fn forget(home: &Home, caller: &str, id: &str) -> Result<String> {
    home.locked(|| {
        let mut cs = home.controllers();
        let who = cs
            .iter()
            .find(|c| c.id == id)
            .cloned()
            .context("that device isn't in the list any more")?;
        ensure!(
            id != caller,
            "this is the device you're using. Remove it from another one of your devices"
        );
        let me = cs.iter().find(|c| c.id == caller).cloned();
        ensure!(
            who.id != caller && me.and_then(|m| m.machine).as_deref() != Some(id),
            "that is the computer you're using"
        );
        // A device and the computer it runs on go together.
        let mut out = vec![who.id.clone()];
        out.extend(who.machine.clone());
        out.extend(
            cs.iter()
                .filter(|c| c.machine.as_deref() == Some(id))
                .map(|c| c.id.clone()),
        );
        cs.retain(|c| !out.contains(&c.id));
        home.save_controllers(&cs)?;
        let mut b: Book = read(home, BOOK);
        for o in &out {
            b.machines.remove(o);
            if !b.revoked.contains(o) {
                b.revoked.push(o.clone());
            }
        }
        write(home, BOOK, &b)?;
        Ok(format!(
            "{} can't manage anything or back up here any more. What it backed up is still kept.",
            who.name
        ))
    })
}

/// `new` takes the place of `old`: its backups become the new computer's, and the old one
/// loses its access. Returns how the old one was set up.
pub fn replace(node: &Node, old: &str, new: &str) -> Result<Vec<SetupItem>> {
    let home = &node.home;
    ensure!(old != new, "that is this computer itself");
    ensure!(
        home.controllers()
            .iter()
            .any(|c| c.is_agent() && c.id == new),
        "this computer isn't connected to the server yet"
    );
    let mine: Vec<String> = node
        .putters()
        .into_iter()
        .filter(|(_, id)| id == new)
        .map(|(i, _)| i)
        .collect();
    let book: Book = read(home, BOOK);
    let mut items: Vec<SetupItem> = book
        .setups
        .get(old)
        .map(|s| s.items.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.cfg.is_stopped() && !mine.contains(&i.cfg.name))
        .collect();
    // Items we have no setup for (from before 0.5) stay with the old computer's ID: adding one
    // again under the same name then finds the backup and waits for its files (`assign`).
    for i in &mut items {
        let has = node.has_copy(&i.cfg.name)?;
        i.cfg.await_restore = has;
        if has {
            node.set_putter(&i.cfg.name, new)?;
        }
    }
    home.locked(|| {
        let mut cs = home.controllers();
        let out: Vec<String> = cs
            .iter()
            .filter(|c| c.id == old || c.machine.as_deref() == Some(old))
            .map(|c| c.id.clone())
            .chain([old.to_string()])
            .collect();
        cs.retain(|c| !out.contains(&c.id));
        home.save_controllers(&cs)?;
        let mut b: Book = read(home, BOOK);
        for o in out {
            b.machines.remove(&o);
            if !b.revoked.contains(&o) {
                b.revoked.push(o);
            }
        }
        // The old setup goes only when the new computer has confirmed its own (`save_setup`):
        // until then a retry finds it again.
        write(home, BOOK, &b)
    })?;
    Ok(items)
}

/// The new computer has everything the old one had: drop the old record.
pub fn replaced(home: &Home, old: &str) -> Result<()> {
    edit_book(home, |b| {
        b.setups.remove(old);
        Ok(())
    })
}

/// May a computer back up something called `item`? "new": nothing is kept under that name;
/// "mine": it already is this computer's; "orphan": there is a backup nobody looks after any
/// more (its computer is gone, or the server was rebuilt from the words). With `take`, an
/// orphan becomes this computer's.
pub fn assign(node: &Node, item: &str, to: &str, take: bool) -> Result<&'static str> {
    if let Some(p) = node.putter(item).filter(|p| p != to) {
        let linked = node
            .home
            .controllers()
            .iter()
            .any(|c| c.is_agent() && c.id == p);
        ensure!(!linked, "another computer already backs up something called `{item}`. If that computer is gone, use Devices, then \"This computer replaces an old one\"; otherwise give this one a different name");
    }
    // The server's own items: another computer mustn't take one over by using its name.
    let own = node.ep.id().to_string();
    let on_server = node
        .home
        .agent_cfg()
        .is_ok_and(|a| a.items.iter().any(|i| i.name == item));
    ensure!(
        !on_server || to == own,
        "your server already backs up something called `{item}`; give this one a different name"
    );
    if node.putter(item).as_deref() == Some(to) {
        return Ok("mine");
    }
    if !node.has_copy(item)? {
        return Ok("new");
    }
    if take {
        node.set_putter(item, to)?;
    }
    Ok("orphan")
}

// ------------------------------------------------- agents: following the server

/// A computer's copy of who may manage it, kept in step with its server.
pub struct Follow {
    home: Arc<Home>,
    ep: Endpoint,
    last: tokio::sync::Mutex<Option<Instant>>,
}

impl Follow {
    pub fn new(home: Arc<Home>, ep: Endpoint) -> Arc<Self> {
        Arc::new(Follow {
            home,
            ep,
            last: Default::default(),
        })
    }

    fn known(&self, peer: &str) -> bool {
        self.home
            .controllers()
            .iter()
            .any(|c| c.id == peer && !c.is_agent())
    }

    /// May `peer` manage this computer? Someone unknown is looked up on the server first
    /// (at most every few seconds, so strangers can't use us to bother it).
    pub async fn allowed(&self, peer: &str) -> bool {
        if self.known(peer) {
            return true;
        }
        let mut last = self.last.lock().await;
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
            return self.known(peer);
        }
        *last = Some(Instant::now());
        let _ = tokio::time::timeout(Duration::from_secs(10), self.refresh()).await;
        self.known(peer)
    }

    fn server(&self) -> Option<home::NodeRef> {
        self.home
            .agent_cfg()
            .ok()?
            .node
            .filter(|n| n.id != self.ep.id().to_string())
    }

    async fn ask(&self, req: OwnerReq) -> Result<OwnerResp> {
        let n = self.server().context("no server")?;
        let mut addr = EndpointAddr::new(n.id.parse::<EndpointId>()?);
        if let Some(a) = &n.addr {
            addr = addr.with_ip_addr(a.parse()?);
        }
        node::owner_call(&self.ep, &addr, &req, None, None, Duration::from_secs(20)).await
    }

    /// Get the roster and follow it.
    async fn refresh(&self) -> Result<()> {
        if self.server().is_none() {
            return Ok(());
        }
        let OwnerResp::Roster(r) = self.ask(OwnerReq::Roster).await? else {
            bail!("unexpected answer");
        };
        self.home.follow_roster(&r)
    }

    /// Keep following, and keep the server's record of our setup current.
    pub fn spawn(self: &Arc<Self>) {
        let me = self.clone();
        let every = std::env::var("BB_ROSTER_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(60);
        tokio::spawn(async move {
            let mut sent = String::new();
            loop {
                let mut failed = false;
                if me.server().is_some() {
                    if me.refresh().await.is_err() {
                        // Unreachable, or a server from before 0.5.
                        failed = true;
                    } else {
                        let items = my_setup(&me.home);
                        let text = serde_json::to_string(&items).unwrap_or_default();
                        if text != sent {
                            let req = OwnerReq::Setup {
                                name: crate::service::machine_name(),
                                items,
                            };
                            if matches!(me.ask(req).await, Ok(OwnerResp::Ok { .. })) {
                                sent = text;
                            } else {
                                failed = true;
                            }
                        }
                    }
                }
                // Something newly protected is told at once: this computer may be reset any time.
                let again = Instant::now() + Duration::from_secs(every);
                while Instant::now() < again {
                    tokio::time::sleep(
                        Duration::from_secs(2).min(again.saturating_duration_since(Instant::now())),
                    )
                    .await;
                    if !failed
                        && me.server().is_some()
                        && serde_json::to_string(&my_setup(&me.home)).unwrap_or_default() != sent
                    {
                        break;
                    }
                }
            }
        });
    }
}

fn my_setup(home: &Home) -> Vec<SetupItem> {
    home.agent_cfg()
        .map(|a| a.items)
        .unwrap_or_default()
        .into_iter()
        .map(|cfg| SetupItem {
            github_account: crate::github::info(home, &cfg)
                .and_then(|g| g["account"].as_str().map(String::from))
                .filter(|a| !a.is_empty()),
            github_repos: crate::github::picked(&crate::github::dir(home, &cfg.name))
                .ok()
                .flatten(),
            cfg,
        })
        .collect()
}

/// Take over what another computer protected. Each item waits until its files are back (or
/// the owner says to start from what is here), so an empty folder never replaces the backup.
pub fn adopt(home: &Home, items: Vec<SetupItem>) -> Result<String> {
    let mut n = 0;
    for s in items {
        let mut it = s.cfg;
        net::check_item_name(&it.name)?;
        if it.plugin == crate::github::PLUGIN {
            let d = crate::github::dir(home, &it.name);
            crate::github::configure(
                &d,
                s.github_account.as_deref(),
                None,
                s.github_repos.as_deref(),
            )?;
            it.data_dir = Some(d);
        }
        it.stopped_at = None;
        n += home.edit_config(|c| {
            let a = c.agent.as_mut().context("this machine runs no agent")?;
            if a.items.iter().any(|i| i.name == it.name) {
                return Ok(0);
            }
            a.items.push(it);
            Ok(1)
        })?;
    }
    Ok(n.to_string())
}

// ------------------------------------------------------------ devices: joining in

/// Learn the owner's other computers from the server, and tell it about the ones we know.
/// Returns the server's view and the names of computers that are new here.
pub async fn sync(home: &Home, server: &str) -> Result<(Fleet, Vec<String>)> {
    let me = home.secret_key()?.public().to_string();
    let sid = home.agent_ref(server)?.id;
    let has_agent = home.config()?.agent.is_some();
    let mine = home
        .agents()
        .into_iter()
        .filter(|a| a.id != me && a.id != sid)
        .map(|a| Machine {
            id: a.id,
            name: a.name,
            addr: a.addr,
        })
        .collect();
    let req = OwnerReq::Fleet {
        me: has_agent.then(|| me.clone()),
        host: crate::service::machine_name(),
        mine,
    };
    let r = tokio::time::timeout(
        Duration::from_secs(20),
        net::ask_node(home, server, req, None),
    )
    .await
    .context("the server took too long to answer")??;
    let f = match r {
        OwnerResp::Fleet(f) => f,
        OwnerResp::Err(e) => bail!("{e}"),
        _ => bail!("unexpected answer"),
    };
    let mut new = vec![];
    home.locked(|| {
        let mut v = home.agents();
        let before = serde_json::to_string(&v)?;
        // Computers that were removed (or replaced) on another device go here too.
        v.retain(|a| a.id == me || a.id == sid || !f.gone.contains(&a.id));
        for m in f.machines.iter().filter(|m| m.id != me) {
            let taken = |v: &[AgentRef], n: &str| v.iter().any(|a| a.name == n && a.id != m.id);
            let base = match m.name.trim() {
                "" | "this computer" | "localhost" => "computer".to_string(),
                n => n.to_string(),
            };
            let name = std::iter::once(base.clone())
                .chain((2..).map(|i| format!("{base}-{i}")))
                .find(|n| !taken(&v, n))
                .unwrap();
            match v.iter_mut().find(|a| a.id == m.id) {
                Some(a) => a.name = name,
                None => {
                    new.push(name.clone());
                    v.push(AgentRef {
                        name,
                        id: m.id.clone(),
                        addr: m.addr.clone(),
                    });
                }
            }
        }
        if serde_json::to_string(&v)? != before {
            home.save_agents(&v)?;
        }
        Ok(())
    })?;
    Ok((f, new))
}

// ------------------------------------------------------- the 24 words as a way in

#[derive(Debug, Serialize, Deserialize)]
struct Hello {}
#[derive(Debug, Serialize, Deserialize)]
struct Challenge {
    nonce: String,
}
#[derive(Debug, Serialize, Deserialize)]
struct Proof {
    sig: String,
}
#[derive(Debug, Serialize, Deserialize)]
enum RegainResp {
    /// A pairing code, as `bb server` prints.
    Code(String),
    Err(String),
}

/// What is signed: only good for this server, this caller and this one challenge.
fn regain_bytes(server: &str, caller: &str, nonce: &str) -> Vec<u8> {
    format!("buddybackup-regain-v1\n{server}\n{caller}\n{nonce}\n").into_bytes()
}

#[derive(Clone, Debug)]
pub struct RegainHandler(pub Node);

impl ProtocolHandler for RegainHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id();
        let node = self.0.clone();
        let r: Result<()> = tokio::time::timeout(Duration::from_secs(30), async {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let _: Hello = read_msg(&mut recv).await?;
            let nonce = hex::encode(home::random_token()?) + &hex::encode(home::random_token()?);
            write_msg(
                &mut send,
                &Challenge {
                    nonce: nonce.clone(),
                },
            )
            .await?;
            let p: Proof = read_msg(&mut recv).await?;
            let me = node.ep.id();
            let ok = hex::decode(&p.sig)
                .ok()
                .and_then(|b| <[u8; 64]>::try_from(b).ok())
                .is_some_and(|b| {
                    me.verify(
                        &regain_bytes(&me.to_string(), &peer.to_string(), &nonce),
                        &iroh::Signature::from_bytes(&b),
                    )
                    .is_ok()
                });
            let resp = if ok {
                eprintln!("a device proved it has the 24 words; letting it in");
                match net::make_pair_code(&node.home) {
                    Ok(c) => {
                        log(&node.home, "device", "A device got in with your 24 words");
                        RegainResp::Code(c)
                    }
                    Err(e) => RegainResp::Err(format!("{e:#}")),
                }
            } else {
                RegainResp::Err("those aren't this server's words".into())
            };
            write_msg(&mut send, &resp).await?;
            send.finish()?;
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
            anyhow::Ok(())
        })
        .await
        .map_err(|_| anyhow::anyhow!("took too long"))
        .and_then(|r| r);
        if let Err(e) = r {
            eprintln!("a request to get back in failed: {e:#}");
        }
        Ok(())
    }
}

/// With the 24 words: find the server (the words derive its ID), prove we have them, and get
/// a pairing code. The words never leave this computer.
pub async fn regain(home: &Home, words: &str, addr: Option<String>) -> Result<String> {
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let d = bb_core::recovery::derive(&words.to_lowercase())?;
    let key = iroh::SecretKey::from_bytes(&d.node_key);
    let server = key.public();
    let ep = net::ctl_ep(home).await?;
    let r = tokio::time::timeout(Duration::from_secs(45), async {
        let mut a = EndpointAddr::new(server);
        if let Some(s) = addr.as_deref().filter(|s| !s.is_empty()) {
            a = a.with_ip_addr(s.parse().with_context(|| format!("bad address {s}"))?);
        }
        let conn = ep.connect(a, REGAIN_ALPN).await.map_err(|e| {
            let t = format!("{e:#}");
            if t.contains("support any known protocol") {
                anyhow::anyhow!("your server was found, but it runs a version from before 0.5, which can't do this yet. It updates itself within about 12 hours; or run the install command on it again and use the code it prints")
            } else {
                anyhow::anyhow!("these words are valid, but the server they belong to can't be reached. Is it on and online? If the server is gone too, use \"My server is gone too\"")
            }
        })?;
        let (mut send, mut recv) = conn.open_bi().await?;
        write_msg(&mut send, &Hello {}).await?;
        let c: Challenge = read_msg(&mut recv).await?;
        let msg = regain_bytes(&server.to_string(), &ep.id().to_string(), &c.nonce);
        write_msg(
            &mut send,
            &Proof {
                sig: hex::encode(key.sign(&msg).to_bytes()),
            },
        )
        .await?;
        send.finish()?;
        let r: RegainResp = read_msg(&mut recv).await?;
        conn.close(0u32.into(), b"done");
        match r {
            RegainResp::Code(c) => Ok(c),
            RegainResp::Err(e) => bail!("{e}"),
        }
    })
    .await
    .unwrap_or_else(|_| Err(anyhow::anyhow!("these words are valid, but the server they belong to didn't answer. Is it on and online?")));
    net::ctl_done(ep).await;
    r
}

/// Whether the node has a current copy of an item (used before handing it to a computer).
impl Node {
    pub fn has_copy(&self, item: &str) -> Result<bool> {
        Ok(self.own()?.state(item).current.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp() -> (tempfile::TempDir, Home) {
        let d = tempfile::tempdir().unwrap();
        let h = Home(d.path().to_path_buf());
        (d, h)
    }
    fn c(id: &str, kind: &str, machine: Option<&str>) -> Controller {
        Controller {
            id: id.into(),
            name: id.into(),
            kind: kind.into(),
            machine: machine.map(String::from),
            via_server: false,
        }
    }
    #[test]
    fn following_the_server_adds_and_removes_but_never_the_directly_added() {
        let (_d, h) = tmp();
        h.save_controllers(&[
            c("direct", "controller", None),
            c("gone", "controller", None),
        ])
        .unwrap();
        h.follow_roster(&Roster {
            controllers: vec![c("laptop", "controller", None)],
            revoked: vec!["gone".into()],
        })
        .unwrap();
        let ids = |h: &Home| {
            let mut v: Vec<String> = h.controllers().into_iter().map(|c| c.id).collect();
            v.sort();
            v
        };
        assert_eq!(ids(&h), ["direct", "laptop"]);
        // The laptop is dropped from the server's list: gone here too. "direct" stays.
        h.follow_roster(&Roster::default()).unwrap();
        assert_eq!(ids(&h), ["direct"]);
    }
    #[test]
    fn forgetting_a_device_takes_its_computer_along_and_never_yourself() {
        let (_d, h) = tmp();
        h.save_controllers(&[
            c("me", "controller", Some("me-pc")),
            c("me-pc", "agent", None),
            c("lap", "controller", Some("lap-pc")),
            c("lap-pc", "agent", None),
        ])
        .unwrap();
        assert!(forget(&h, "me", "me").is_err());
        assert!(forget(&h, "me", "me-pc").is_err());
        forget(&h, "me", "lap").unwrap();
        assert_eq!(h.controllers().len(), 2);
        assert_eq!(roster(&h).revoked, ["lap", "lap-pc"]);
        welcome_back(&h, "lap").unwrap();
        assert_eq!(roster(&h).revoked, ["lap-pc"]);
    }
    #[test]
    fn a_regain_signature_is_only_good_once_for_one_device_and_server() {
        let k = iroh::SecretKey::from_bytes(&[3; 32]);
        let s = k.public().to_string();
        let sig = k.sign(&regain_bytes(&s, "a", "n1"));
        let ok = |srv: &str, who: &str, n: &str| {
            k.public().verify(&regain_bytes(srv, who, n), &sig).is_ok()
        };
        assert!(ok(&s, "a", "n1"));
        assert!(!ok(&s, "b", "n1") && !ok(&s, "a", "n2") && !ok("other", "a", "n1"));
    }
    #[test]
    fn adopted_items_wait_for_their_files() {
        let (_d, h) = tmp();
        h.edit_config(|c| {
            c.agent = Some(home::AgentCfg {
                store: "/x".into(),
                recipient: "r".into(),
                node: None,
                identity: None,
                items: vec![ItemCfg::new("mine", "files")],
            });
            Ok(())
        })
        .unwrap();
        let s = |n: &str| {
            let mut cfg = ItemCfg::new(n, "keepassxc");
            cfg.await_restore = true;
            SetupItem {
                cfg,
                github_account: None,
                github_repos: None,
            }
        };
        assert_eq!(adopt(&h, vec![s("keepass"), s("mine")]).unwrap(), "1");
        let items = h.agent_cfg().unwrap().items;
        assert!(
            !items[0].await_restore,
            "an item already here is left alone"
        );
        assert!(items[1].await_restore);
        assert!(!crate::sched::due(&items[1], &Default::default(), 9, true));
    }

    #[test]
    fn friends_events_survive_many_of_your_own() {
        let e = |at, kind: &str| Event {
            at,
            kind: kind.into(),
            text: String::new(),
            who: String::new(),
            n: 0,
            bytes: 0,
        };
        let mut v: Vec<Event> = (0..300).map(|i| e(1000 - i, "backup")).collect();
        v.push(e(1, "received"));
        trim(&mut v, 60);
        assert_eq!(v.len(), 60);
        assert_eq!((v[0].at, v[59].kind.as_str()), (1000, "received"));
    }
}
