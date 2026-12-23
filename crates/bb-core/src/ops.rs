//! High-level operations shared by the CLI and the agent: back up an app into a store,
//! restore it, report its state. Everything here is synchronous.

use crate::changes;
use crate::exec::Target;
use crate::files::{self, FileSetCfg};
use crate::{crypto, restore, snapshot, store::LocalStore, Manifest};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupSummary {
    pub item: String,
    pub sqlite: usize,
    pub files: usize,
    pub size: u64,
    pub sha256: String,
    /// Things worth telling the owner once (skipped files, repos over the cap, ...).
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub outcome: Outcome,
    #[serde(default)]
    pub held: Option<String>,
}

/// What a backup run did. Sent as "backed-up", "unchanged" or "held".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// A new encrypted copy was made.
    #[default]
    BackedUp,
    /// Nothing changed since the last backup; nothing was sent.
    Unchanged,
    /// Waiting for the owner's decision; nothing was sent.
    Held,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::BackedUp => "backed-up",
            Outcome::Unchanged => "unchanged",
            Outcome::Held => "held",
        }
    }
}

impl BackupSummary {
    /// True when there is a new blob to hand to the store or node.
    pub fn has_blob(&self) -> bool {
        self.outcome == Outcome::BackedUp
    }
}

/// Per-item replacements for a plugin's restore commands, e.g. for an app that runs in Docker
/// (`docker stop <name>`) where the plugin assumes systemd.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HookOverride {
    #[serde(default)]
    pub stop: Option<String>,
    #[serde(default)]
    pub start: Option<String>,
    #[serde(default)]
    pub health: Option<String>,
}

impl HookOverride {
    /// Hooks for an app running in the Docker container `name` (its data on this machine).
    pub fn docker(name: &str) -> Self {
        let n = crate::exec::shq(name);
        HookOverride {
            stop: Some(format!("docker stop {n}")),
            start: Some(format!("docker start {n}")),
            health: Some(format!(
                "docker inspect -f '{{{{.State.Running}}}}' {n} | grep -q true"
            )),
        }
    }
}

/// Everything needed to back up or restore one configured item.
#[derive(Debug, Clone)]
pub struct ItemSpec {
    pub name: String,
    /// Built-in plugin name, manifest path, or `files` for a loose-file set.
    pub plugin: String,
    pub data_dir: Option<PathBuf>,
    /// `host`, `lxc:<name>` or `docker:<name>`.
    pub target: Option<String>,
    pub files: Option<FileSetCfg>,
    /// Where loose-file sets remember their decisions.
    pub state_dir: PathBuf,
    /// Git servers: `tips` (default) or `full`; overrides the plugin's setting.
    pub repos_mode: Option<String>,
    /// Restore commands that replace the plugin's (an app in Docker, say).
    pub hooks: Option<HookOverride>,
    /// Only files directly in the data folder, not in folders inside it.
    pub shallow: bool,
}

/// Plugins say `systemctl stop app`. Where the app runs under runit instead (Void Linux), the
/// same thing is `sv stop app`; decided on the machine the command runs on. Anything more
/// elaborate than that is left exactly as written.
fn portable_service_cmd(cmd: &str) -> String {
    let w: Vec<&str> = cmd.split_whitespace().collect();
    match w[..] {
        ["systemctl", verb @ ("stop" | "start" | "restart"), svc]
            if svc
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c)) =>
        {
            let name = svc.trim_end_matches(".service");
            format!("if [ ! -d /run/systemd/system ] && command -v sv >/dev/null 2>&1; then sv -w 60 {verb} {name}; else {cmd}; fi")
        }
        _ => cmd.to_string(),
    }
}

impl ItemSpec {
    /// The plugin's manifest with this item's own settings applied.
    pub fn manifest(&self) -> Result<Manifest> {
        let mut m = Manifest::load(&self.plugin)?;
        if let Some(r) = &self.repos_mode {
            m.source.repos_mode = Some(r.clone());
        }
        m.source.shallow |= self.shallow;
        if let Some(h) = &self.hooks {
            if h.stop.is_some() {
                m.restore.stop = h.stop.clone();
            }
            if h.start.is_some() {
                m.restore.start = h.start.clone();
            }
            if h.health.is_some() {
                m.restore.health = h.health.clone();
            }
        }
        for c in [&mut m.restore.stop, &mut m.restore.start] {
            *c = c.take().map(|c| portable_service_cmd(&c));
        }
        Ok(m)
    }

    pub fn simple(plugin: &str, name: &str, data_dir: Option<&Path>) -> Self {
        ItemSpec {
            name: name.into(),
            plugin: plugin.into(),
            data_dir: data_dir.map(Path::to_path_buf),
            target: None,
            files: None,
            state_dir: std::env::temp_dir(),
            repos_mode: None,
            hooks: None,
            shallow: false,
        }
    }

    /// Whether watching files can notice changes to this item. Not for apps in another
    /// container (their files aren't here), and not for apps backed up through a dump
    /// command (a database server, a git server dump): their changes aren't files here.
    pub fn watchable(&self) -> bool {
        if self.plugin == "files" {
            return true;
        }
        if !self
            .target
            .as_deref()
            .is_none_or(|t| t.trim().is_empty() || t == "host")
        {
            return false;
        }
        self.manifest().is_ok_and(|m| {
            m.source.dump.is_none() && (!m.source.sqlite.is_empty() || !m.source.include.is_empty())
        })
    }
    fn tgt(&self) -> Result<Target> {
        Target::from_opt(self.target.as_deref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RestoreKind {
    /// Decrypt and check only; touch nothing live.
    Verify,
    /// Unpack into this new/empty directory.
    Extract(PathBuf),
    /// Replace the live data (stop, move aside, place, start, health).
    InPlace,
    /// Only list what the backup holds (paths and sizes).
    List,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreSummary {
    pub item: String,
    pub kind: RestoreKind,
    pub files: usize,
    pub sqlite_checked: usize,
    pub healthy: bool,
    pub aside: Option<PathBuf>,
    pub warnings: Vec<String>,
    /// For `RestoreKind::List`: every file in the backup and its size.
    #[serde(default)]
    pub listing: Vec<(String, u64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopyStatus {
    pub item: String,
    /// None when no verified copy exists yet.
    pub size: Option<u64>,
    pub sha256: Option<String>,
    pub age_secs: Option<u64>,
    pub error: Option<String>,
}

/// Snapshot to a plain file (no store); used when a node, not a folder, takes the blob.
/// For a held or unchanged loose-file set the file is not created and `has_blob()` is false.
pub fn snapshot_file(
    spec: &ItemSpec,
    recipient: &age::pq::Recipient,
    out: &Path,
    held: Option<&str>,
) -> Result<BackupSummary> {
    let item = spec.name.clone();
    let mk = |info: snapshot::SnapshotInfo| BackupSummary {
        item: item.clone(),
        sqlite: info.sqlite,
        files: info.files,
        size: info.size,
        sha256: info.sha256,
        notes: info.warnings,
        outcome: Outcome::BackedUp,
        held: None,
    };
    if spec.plugin == "files" {
        let cfg = spec
            .files
            .as_ref()
            .context("this item is a file set but has no paths")?;
        let run = files::backup(&spec.name, cfg, &spec.state_dir, recipient, out).map_err(|e| {
            let _ = std::fs::remove_file(out);
            e.context("snapshot failed; the previous backup (if any) is untouched")
        })?;
        let blank = |outcome: Outcome, held: Option<String>, notes: Vec<String>| BackupSummary {
            item: item.clone(),
            sqlite: 0,
            files: 0,
            size: 0,
            sha256: String::new(),
            notes,
            outcome,
            held,
        };
        return Ok(match run.outcome {
            files::Outcome::BackedUp(info) => mk(info),
            files::Outcome::Unchanged => blank(Outcome::Unchanged, None, run.notes),
            files::Outcome::Held(h) => blank(Outcome::Held, Some(h.reason), run.notes),
        });
    }
    let manifest = spec.manifest()?;
    // Skipped only if the server still holds the very copy that was sent last.
    let last = changes::last(&spec.state_dir, &spec.name);
    let same = last
        .as_ref()
        .filter(|l| held == Some(l.sha256.as_str()))
        .map(|l| &l.parts);
    let info = snapshot::create(
        &manifest,
        spec.data_dir.as_deref(),
        &spec.tgt()?,
        recipient,
        out,
        same,
    )
    .map_err(|e| {
        let _ = std::fs::remove_file(out);
        e.context("snapshot failed; the previous backup (if any) is untouched")
    })?;
    if info.unchanged {
        return Ok(BackupSummary {
            outcome: Outcome::Unchanged,
            ..mk(info)
        });
    }
    if let Some(l) = &last {
        // For the log: what made this one worth sending.
        let d = changes::differences(&l.parts, &info.parts);
        if !d.is_empty() {
            let more = d.len().saturating_sub(8);
            eprintln!(
                "`{}` changed: {}{}",
                spec.name,
                d[..d.len() - more].join(", "),
                if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                }
            );
        }
    }
    changes::packed(
        &spec.state_dir,
        &spec.name,
        &changes::Sent {
            parts: info.parts.clone(),
            sha256: info.sha256.clone(),
        },
    )?;
    Ok(mk(info))
}

/// Back up into a local folder store (safe atomic replace).
pub fn backup(
    spec: &ItemSpec,
    store: &Path,
    recipient: &age::pq::Recipient,
) -> Result<BackupSummary> {
    let store = LocalStore::open(store)?;
    let incoming = store.begin(&spec.name)?;
    let held = store.state(&spec.name).current.map(|c| c.sha256);
    let sum = snapshot_file(spec, recipient, &incoming.path, held.as_deref())?;
    if !sum.has_blob() {
        let _ = std::fs::remove_file(&incoming.path);
        return Ok(sum);
    }
    let meta = store.commit(incoming, &sum.sha256, sum.size)?;
    files::mark_sent(&spec.state_dir, &spec.name)?;
    Ok(BackupSummary {
        size: meta.size,
        sha256: meta.sha256,
        ..sum
    })
}

pub fn restore_item(
    spec: &ItemSpec,
    store: &Path,
    identity: &age::pq::Identity,
    kind: RestoreKind,
) -> Result<RestoreSummary> {
    let store = LocalStore::open(store)?;
    let (blob, _meta) = store.current_verified(&spec.name)?;
    restore_blob(spec, &blob, identity, kind)
}

/// Restore from an encrypted blob that is already on disk and hash-checked.
pub fn restore_blob(
    spec: &ItemSpec,
    blob: &Path,
    identity: &age::pq::Identity,
    kind: RestoreKind,
) -> Result<RestoreSummary> {
    restore_input(spec, restore::Input::Encrypted(blob, identity), kind)
}

/// Restore from a snapshot a node already decrypted (for agents that hold no key).
pub fn restore_plain(spec: &ItemSpec, plain: &Path, kind: RestoreKind) -> Result<RestoreSummary> {
    restore_input(spec, restore::Input::Plain(plain), kind)
}

fn restore_input(
    spec: &ItemSpec,
    input: restore::Input<'_>,
    kind: RestoreKind,
) -> Result<RestoreSummary> {
    if matches!(kind, RestoreKind::List) {
        let listing = restore::list(input)?;
        return Ok(RestoreSummary {
            item: spec.name.clone(),
            kind,
            files: listing.len(),
            sqlite_checked: 0,
            healthy: false,
            aside: None,
            warnings: vec![],
            listing,
        });
    }
    let mode = match &kind {
        RestoreKind::Verify => restore::Mode::VerifyOnly,
        RestoreKind::Extract(p) => restore::Mode::ExtractTo(p.clone()),
        RestoreKind::InPlace => restore::Mode::InPlace,
        RestoreKind::List => unreachable!("handled above"),
    };
    if spec.plugin == "files" {
        let r = files::restore(input, mode)?;
        return Ok(RestoreSummary {
            item: spec.name.clone(),
            kind,
            files: r.files,
            sqlite_checked: 0,
            healthy: false,
            aside: r.aside,
            warnings: r.warnings,
            listing: vec![],
        });
    }
    let manifest = spec.manifest()?;
    let rep = restore::restore(
        &manifest,
        spec.data_dir.as_deref(),
        &spec.tgt()?,
        input,
        mode,
    )?;
    Ok(RestoreSummary {
        item: spec.name.clone(),
        kind,
        files: rep.files,
        sqlite_checked: rep.sqlite_checked,
        healthy: rep.health_checked,
        aside: rep.aside,
        warnings: rep.warnings,
        listing: vec![],
    })
}

/// A cheap fingerprint of an item's source files (size and mtime), for watching for changes.
/// Only meaningful for items on this machine.
pub fn fingerprint(spec: &ItemSpec) -> Result<String> {
    use sha2::{Digest, Sha256};
    if spec.plugin == "files" {
        return files::current_fingerprint(
            &spec.name,
            spec.files.as_ref().context("no paths")?,
            &spec.state_dir,
        );
    }
    let m = spec.manifest()?;
    let dir = spec
        .data_dir
        .clone()
        .unwrap_or_else(|| m.source.data_dir.clone());
    let (inc, exc) = (m.include_set()?, m.exclude_set()?);
    let mut h = Sha256::new();
    for e in walkdir::WalkDir::new(&dir)
        .max_depth(m.source.depth())
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if !e.file_type().is_file() {
            continue;
        }
        let rel = e
            .path()
            .strip_prefix(&dir)?
            .to_string_lossy()
            .replace('\\', "/");
        if exc.is_match(&rel) || !(inc.is_match(&rel) || m.source.sqlite.contains(&rel)) {
            continue;
        }
        let md = e.metadata()?;
        let mt = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        h.update(format!("{rel}:{}:{mt}\n", md.len()).as_bytes());
    }
    // A live SQLite database in WAL mode keeps recent writes in "-wal" until a checkpoint, so the
    // main file can look unchanged while the data has changed.
    for db in &m.source.sqlite {
        let wal = dir.join(format!("{db}-wal"));
        if let Ok(md) = std::fs::metadata(&wal) {
            let mt = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            h.update(format!("{db}-wal:{}:{mt}\n", md.len()).as_bytes());
        }
    }
    Ok(hex::encode(h.finalize()))
}

pub fn copy_status(item: &str, store: &Path) -> CopyStatus {
    let mut s = CopyStatus {
        item: item.to_string(),
        size: None,
        sha256: None,
        age_secs: None,
        error: None,
    };
    let st = match LocalStore::open(store) {
        Ok(st) => st,
        Err(e) => {
            s.error = Some(format!("{e:#}"));
            return s;
        }
    };
    if !st.has_current(item) {
        return s; // no backup yet: a state, not an error
    }
    match st.current_verified(item) {
        Ok((_p, meta)) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            s.size = Some(meta.size);
            s.sha256 = Some(meta.sha256);
            s.age_secs = Some(now.saturating_sub(meta.created_unix));
        }
        Err(e) => s.error = Some(format!("{e:#}")),
    }
    s
}

/// Read an identity file for decrypting (kept here so callers need not import crypto).
pub fn load_identity(path: &Path) -> Result<age::pq::Identity> {
    crypto::read_identity_file(path).with_context(|| format!("reading identity {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_commands_work_with_runit_too() {
        let c = portable_service_cmd("systemctl stop vaultwarden");
        assert!(
            c.contains("sv -w 60 stop vaultwarden")
                && c.contains("else systemctl stop vaultwarden")
        );
        for same in [
            "true",
            "docker stop x",
            "systemctl stop a; rm -rf b",
            "systemctl --user stop a",
        ] {
            assert_eq!(portable_service_cmd(same), same);
        }
    }
}
