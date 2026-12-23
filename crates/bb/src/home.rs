//! The per-install home directory (`~/.bb`, or `--home` / `BB_HOME`): this machine's
//! network key, its role config, who may control it, and (for a controller) its agents.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub struct Home(pub PathBuf);

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Config {
    /// Roles this install runs with `bb run`: "agent" and/or "node".
    #[serde(default)]
    pub roles: Vec<String>,
    pub agent: Option<AgentCfg>,
    pub node: Option<NodeCfg>,
    /// Install new signed releases by itself (on unless turned off).
    #[serde(default)]
    pub auto_update: Option<bool>,
    /// Where to send alerts: an ntfy topic URL, or any URL that accepts a POSTed message.
    #[serde(default)]
    pub alert_url: Option<String>,
}

impl Config {
    pub fn auto_update_on(&self) -> bool {
        self.auto_update != Some(false)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeCfg {
    /// Where this node keeps its own copies (`own/`) and friends' replicas (`replicas/<owner>/`).
    pub store: PathBuf,
    /// How much one friend may store here (bytes). Default 2 GB.
    #[serde(default = "default_quota")]
    pub quota_bytes: u64,
    /// Copies of each item to keep on friends. Default 2.
    #[serde(default = "default_copies")]
    pub copies: usize,
    /// Name shown to friends.
    pub name: String,
    /// The group's age identity, if this node decrypts for agents that hold no key.
    #[serde(default)]
    pub identity: Option<PathBuf>,
}

pub fn default_quota() -> u64 {
    2_000_000_000
}
fn default_copies() -> usize {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    pub id: String,
    pub name: String,
    /// Optional direct address (LAN or tests); normally iroh finds the member by id.
    pub addr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeRef {
    pub id: String,
    pub addr: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentCfg {
    /// Where backups go when this agent isn't linked to a node (a local folder).
    pub store: PathBuf,
    /// Public key to encrypt to. The agent never needs the private half to back up.
    pub recipient: String,
    /// Send backups to this node instead of a local folder (the node replicates them).
    pub node: Option<NodeRef>,
    /// Optional identity file, only for single-box setups that restore locally.
    /// Without it the node does the decrypting for restores.
    pub identity: Option<PathBuf>,
    #[serde(default, rename = "item")]
    pub items: Vec<ItemCfg>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemCfg {
    pub name: String,
    pub plugin: String,
    pub data_dir: Option<PathBuf>,
    /// `host` (default), `lxc:<name>` or `docker:<name>`.
    #[serde(default)]
    pub target: Option<String>,
    /// For `plugin = "files"`: what the set contains.
    #[serde(default)]
    pub files: Option<bb_core::files::FileSetCfg>,
    /// Back up every this many seconds, and catch up when the machine was off.
    #[serde(default)]
    pub every_secs: Option<u64>,
    /// Git servers: `tips` (default) or `full`.
    #[serde(default)]
    pub repos_mode: Option<String>,
    /// Back up soon after the files change (debounced), e.g. a KeePassXC database.
    #[serde(default)]
    pub watch: bool,
    /// Restore commands that replace the plugin's (an app in Docker, say).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<bb_core::ops::HookOverride>,
    /// When the owner stopped protecting it. The item stays listed (not backed up) for the
    /// 6-hour undo window, so it can be brought back; then it is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<u64>,
    /// There is already a backup of this from an earlier computer, and its files haven't been
    /// brought back here yet. Nothing is backed up until they are (or the owner says to use
    /// what is here), so an empty folder can't replace the only good copy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub await_restore: bool,
    /// Only files directly in the folder, not in folders inside it (each KeePass folder found
    /// is its own item).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shallow: bool,
}

impl ItemCfg {
    pub fn new(name: &str, plugin: &str) -> Self {
        ItemCfg {
            name: name.into(),
            plugin: plugin.into(),
            data_dir: None,
            target: None,
            files: None,
            every_secs: None,
            repos_mode: None,
            watch: false,
            hooks: None,
            stopped_at: None,
            await_restore: false,
            shallow: false,
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped_at.is_some()
    }
}

impl ItemCfg {
    pub fn spec(&self, home: &Home) -> bb_core::ops::ItemSpec {
        bb_core::ops::ItemSpec {
            name: self.name.clone(),
            plugin: self.plugin.clone(),
            data_dir: self.data_dir.clone(),
            target: self.target.clone(),
            files: self.files.clone(),
            state_dir: home.0.join("files"),
            repos_mode: self.repos_mode.clone(),
            hooks: self.hooks.clone(),
            shallow: self.shallow,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Controller {
    pub id: String,
    pub name: String,
    /// "controller" (you, at a desktop: may do everything) or "agent" (an app's agent linked
    /// to this node: may only back up, restore and manage its *own* items, and can't update
    /// or reconfigure anything). A compromised app container must not be able to take over the node.
    #[serde(default = "controller_kind")]
    pub kind: String,
    /// For a device: the ID its own computer backs up with (a device has two identities).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// Allowed because this computer's server says so, not enrolled here directly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub via_server: bool,
}

fn controller_kind() -> String {
    "controller".into()
}

impl Controller {
    pub fn is_agent(&self) -> bool {
        self.kind == "agent"
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ticket {
    pub token: String,
    pub expires_unix: u64,
    /// What the ticket may be used for, decided when it is made: "agent" (back up to this
    /// machine only) or "controller" (manage it; may also be redeemed as an agent).
    /// Tickets without one (older files) count as "agent", the less powerful kind.
    #[serde(default)]
    pub kind: Option<String>,
}

impl Ticket {
    pub fn allows_controller(&self) -> bool {
        self.kind.as_deref() == Some("controller")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRef {
    pub name: String,
    pub id: String,
    /// Optional direct address (for LANs and tests); otherwise iroh discovery is used.
    pub addr: Option<String>,
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Home {
    /// Run `f` while holding this install's lock, so `bb run`, `bb ui` and the CLI never
    /// lose each other's changes to the same file (read, change, write).
    pub fn locked<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        // Taken again further down on the same thread (a change made of smaller ones): it is
        // already ours.
        thread_local!(static HELD: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(vec![]) });
        struct Held;
        impl Drop for Held {
            fn drop(&mut self) {
                HELD.with(|h| h.borrow_mut().pop());
            }
        }
        let path = self.p(".lock");
        if HELD.with(|h| h.borrow().contains(&path)) {
            return f();
        }
        let lf = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)?;
        lf.lock()?;
        HELD.with(|h| h.borrow_mut().push(path));
        let _held = Held;
        let r = f();
        let _ = lf.unlock();
        r
    }

    pub fn resolve(flag: Option<PathBuf>) -> Result<Home> {
        let p = match flag.or_else(|| std::env::var_os("BB_HOME").map(PathBuf::from)) {
            Some(p) => p,
            None => {
                PathBuf::from(std::env::var_os("HOME").context("no HOME; pass --home")?).join(".bb")
            }
        };
        fs::create_dir_all(&p)?;
        Ok(Home(p))
    }

    fn p(&self, f: &str) -> PathBuf {
        self.0.join(f)
    }

    /// Network identity. Created on first use, mode 0600.
    pub fn secret_key(&self) -> Result<iroh::SecretKey> {
        let path = self.p("secret.key");
        if path.exists() {
            let b =
                hex::decode(fs::read_to_string(&path)?.trim()).context("secret.key is not hex")?;
            let arr: [u8; 32] = b
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("secret.key must be 32 bytes"))?;
            return Ok(iroh::SecretKey::from_bytes(&arr));
        }
        let key = iroh::SecretKey::generate();
        write_private(&path, &hex::encode(key.to_bytes()))?;
        Ok(key)
    }

    /// The key this install uses when it acts as a *controller* (`bb ui`, `bb ctl`). An install
    /// that also runs an agent or node can't dial itself with the same identity, so it gets a
    /// separate controller identity; a controller-only install keeps its one key.
    pub fn controller_key(&self) -> Result<iroh::SecretKey> {
        let cfg = self.config()?;
        if cfg.agent.is_none() && cfg.node.is_none() {
            return self.secret_key();
        }
        let path = self.p("controller.key");
        if path.exists() {
            let b = hex::decode(fs::read_to_string(&path)?.trim())
                .context("controller.key is not hex")?;
            let arr: [u8; 32] = b
                .as_slice()
                .try_into()
                .map_err(|_| anyhow::anyhow!("controller.key must be 32 bytes"))?;
            return Ok(iroh::SecretKey::from_bytes(&arr));
        }
        let key = iroh::SecretKey::generate();
        write_private(&path, &hex::encode(key.to_bytes()))?;
        Ok(key)
    }

    /// On an install that runs the agent and/or node role, make this computer manageable by its
    /// own controller (`bb ui`) without tickets: trust the controller identity and list "this
    /// computer" as a machine. Safe to repeat; refreshes the local address `bb run` publishes.
    pub fn ensure_local_controller(&self) -> Result<()> {
        let cfg = self.config()?;
        if cfg.agent.is_none() && cfg.node.is_none() {
            return Ok(());
        }
        let cid = self.controller_key()?.public().to_string();
        let me = self.secret_key()?.public().to_string();
        self.locked(|| {
            let mut cs = self.controllers();
            if !cs.iter().any(|c| c.id == cid) {
                cs.push(Controller {
                    id: cid,
                    name: "this computer".into(),
                    kind: "controller".into(),
                    machine: None,
                    via_server: false,
                });
                self.save_controllers(&cs)?;
            }
            let addr = fs::read_to_string(self.p("local-addr"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let mut ags = self.agents();
            match ags.iter_mut().find(|a| a.id == me) {
                Some(a) => {
                    if a.addr != addr {
                        a.addr = addr;
                        self.save_agents(&ags)?;
                    }
                }
                None => {
                    ags.push(AgentRef {
                        name: "this computer".into(),
                        id: me,
                        addr,
                    });
                    self.save_agents(&ags)?;
                }
            }
            Ok(())
        })
    }

    /// Install a node key derived elsewhere (recovery). Refuses to replace a different one.
    pub fn set_secret_key(&self, bytes: &[u8; 32]) -> Result<()> {
        let path = self.p("secret.key");
        if path.exists() {
            let have = self.secret_key()?.to_bytes();
            if &have == bytes {
                return Ok(());
            }
            bail!("this install already has a different node key; use a fresh --home for recovery");
        }
        write_private(&path, &hex::encode(bytes))
    }

    pub fn config(&self) -> Result<Config> {
        let p = self.p("config.toml");
        if !p.exists() {
            return Ok(Config::default());
        }
        toml::from_str(&fs::read_to_string(&p)?).with_context(|| format!("parsing {}", p.display()))
    }

    pub fn save_config(&self, c: &Config) -> Result<()> {
        write_private(&self.p("config.toml"), &toml::to_string_pretty(c)?)
    }

    /// Change the config under the install lock (read, change, write), so concurrent
    /// changes from `bb run`, `bb ui` and the CLI are never lost.
    pub fn edit_config<T>(&self, f: impl FnOnce(&mut Config) -> Result<T>) -> Result<T> {
        self.locked(|| {
            let mut c = self.config()?;
            let r = f(&mut c)?;
            self.save_config(&c)?;
            Ok(r)
        })
    }

    pub fn agent_cfg(&self) -> Result<AgentCfg> {
        self.config()?
            .agent
            .context("this install has no agent role yet: run `bb agent init` first")
    }

    pub fn controllers(&self) -> Vec<Controller> {
        read_json(&self.p("controllers.json")).unwrap_or_default()
    }

    pub fn save_controllers(&self, v: &[Controller]) -> Result<()> {
        write_private(
            &self.p("controllers.json"),
            &serde_json::to_string_pretty(v)?,
        )
    }

    /// Do as this computer's server says about who may manage it: let its devices in, and
    /// refuse the ones it took off. Devices enrolled here directly stay unless they were
    /// taken off by name; this computer's own app always stays.
    pub fn follow_roster(&self, r: &crate::fleet::Roster) -> Result<()> {
        let own = self.controller_key()?.public().to_string();
        self.locked(|| {
            let old = self.controllers();
            let mut cs = old.clone();
            cs.retain(|c| {
                c.id == own
                    || c.is_agent()
                    || !(r.revoked.contains(&c.id)
                        || c.via_server && !r.controllers.iter().any(|x| x.id == c.id))
            });
            for c in &r.controllers {
                if !c.is_agent() && !cs.iter().any(|x| x.id == c.id) {
                    cs.push(Controller {
                        via_server: true,
                        ..c.clone()
                    });
                }
            }
            if cs != old {
                self.save_controllers(&cs)?;
            }
            Ok(())
        })
    }

    pub fn tickets(&self) -> Vec<Ticket> {
        let now = now();
        let v: Vec<Ticket> = read_json(&self.p("tickets.json")).unwrap_or_default();
        v.into_iter().filter(|t| t.expires_unix > now).collect()
    }

    pub fn save_tickets(&self, v: &[Ticket]) -> Result<()> {
        write_private(&self.p("tickets.json"), &serde_json::to_string_pretty(v)?)
    }

    pub fn node_cfg(&self) -> Result<NodeCfg> {
        self.config()?
            .node
            .context("this install has no node role yet: run `bb node init` first")
    }

    pub fn members(&self) -> Vec<Member> {
        read_json(&self.p("group.json")).unwrap_or_default()
    }

    pub fn save_members(&self, v: &[Member]) -> Result<()> {
        write_private(&self.p("group.json"), &serde_json::to_string_pretty(v)?)
    }

    /// The member list exactly as the group's creator signed it (`members()` is the list in
    /// effect, which also counts signed invites, removals and leaves). Before 0.4 the two
    /// were one file.
    pub fn group_base(&self) -> Vec<Member> {
        read_json(&self.p("group.base.json")).unwrap_or_else(|| self.members())
    }

    pub fn save_group_base(&self, v: &[Member]) -> Result<()> {
        write_private(
            &self.p("group.base.json"),
            &serde_json::to_string_pretty(v)?,
        )
    }

    /// Who may invite, and the signed invites, removals and leaves beside the base list.
    pub fn group_extra(&self) -> crate::group::Extra {
        read_json(&self.p("group.extra.json")).unwrap_or_default()
    }

    pub fn save_group_extra(&self, e: &crate::group::Extra) -> Result<()> {
        write_private(
            &self.p("group.extra.json"),
            &serde_json::to_string_pretty(e)?,
        )
    }

    pub fn group_meta(&self) -> Option<crate::group::GroupMeta> {
        read_json(&self.p("group.meta.json"))
    }

    pub fn save_group_meta(&self, m: &crate::group::GroupMeta) -> Result<()> {
        write_private(
            &self.p("group.meta.json"),
            &serde_json::to_string_pretty(m)?,
        )
    }

    pub fn invites(&self) -> Vec<Ticket> {
        let now = now();
        let v: Vec<Ticket> = read_json(&self.p("invites.json")).unwrap_or_default();
        v.into_iter().filter(|t| t.expires_unix > now).collect()
    }

    pub fn save_invites(&self, v: &[Ticket]) -> Result<()> {
        write_private(&self.p("invites.json"), &serde_json::to_string_pretty(v)?)
    }

    pub fn agents(&self) -> Vec<AgentRef> {
        read_json(&self.p("agents.json")).unwrap_or_default()
    }

    pub fn save_agents(&self, v: &[AgentRef]) -> Result<()> {
        write_private(&self.p("agents.json"), &serde_json::to_string_pretty(v)?)
    }

    pub fn agent_ref(&self, name: &str) -> Result<AgentRef> {
        self.agents()
            .into_iter()
            .find(|a| a.name == name)
            .with_context(|| format!("no agent called `{name}`; see `bb ctl agents`"))
    }
}

fn read_json<T: serde::de::DeserializeOwned>(p: &Path) -> Option<T> {
    let bytes = fs::read(p).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(e) => {
            // Don't fail silently: an unreadable file reads as empty, which can lock people out.
            eprintln!("warning: {} is damaged and was ignored ({e})", p.display());
            None
        }
    }
}

/// A name no other temp file in this process (or another process) will get.
pub fn unique() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{}.{nanos}.{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

/// A scratch file that is deleted when it goes out of scope, unless `keep` is called.
/// Used for anything that may hold decrypted data, so an error never leaves it behind.
pub struct TempFile(Option<PathBuf>);

impl TempFile {
    pub fn new(p: PathBuf) -> Self {
        TempFile(Some(p))
    }
    pub fn path(&self) -> &Path {
        self.0.as_deref().expect("temp file already kept")
    }
    /// Hand the file over to the caller, who now cleans it up.
    pub fn keep(mut self) -> PathBuf {
        self.0.take().expect("temp file already kept")
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// Delete everything in a scratch folder (left over from a crash). Run at start-up.
pub fn clear_dir(dir: &Path) {
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let _ = if p.is_dir() {
                fs::remove_dir_all(&p)
            } else {
                fs::remove_file(&p)
            };
        }
    }
}

/// Write a file only this user can read, replacing it atomically.
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        unique()
    ));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Some(d) = path.parent() {
        if let Ok(d) = fs::File::open(d) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

pub fn random_token() -> Result<[u8; 16]> {
    let mut b = [0u8; 16];
    if getrandom::fill(&mut b).is_err() {
        bail!("no system randomness available");
    }
    Ok(b)
}
