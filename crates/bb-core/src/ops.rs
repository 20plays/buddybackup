//! High-level operations shared by the CLI and the agent: back up an app into a store,
//! restore it, report its state. Everything here is synchronous.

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
    /// "backed-up", "unchanged" (nothing sent) or "held" (waiting for the owner).
    #[serde(default = "backed_up")]
    pub outcome: String,
    #[serde(default)]
    pub held: Option<String>,
}

fn backed_up() -> String {
    "backed-up".into()
}

impl BackupSummary {
    /// True when there is a new blob to hand to the store or node.
    pub fn has_blob(&self) -> bool {
        self.outcome == "backed-up"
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
}

impl ItemSpec {
    /// The plugin's manifest with this item's own settings applied.
    pub fn manifest(&self) -> Result<Manifest> {
        let mut m = Manifest::load(&self.plugin)?;
        if let Some(r) = &self.repos_mode {
            m.source.repos_mode = Some(r.clone());
        }
        Ok(m)
    }


    pub fn simple(plugin: &str, name: &str, data_dir: Option<&Path>) -> Self {
        ItemSpec { name: name.into(), plugin: plugin.into(), data_dir: data_dir.map(Path::to_path_buf), target: None, files: None, state_dir: std::env::temp_dir(), repos_mode: None }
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
pub fn snapshot_file(spec: &ItemSpec, recipient: &age::pq::Recipient, out: &Path) -> Result<BackupSummary> {
    let item = spec.name.clone();
    let mk = |info: snapshot::SnapshotInfo| BackupSummary {
        item: item.clone(), sqlite: info.sqlite, files: info.files, size: info.size, sha256: info.sha256, notes: info.warnings, outcome: backed_up(), held: None,
    };
    if spec.plugin == "files" {
        let cfg = spec.files.as_ref().context("this item is a file set but has no paths")?;
        let run = files::backup(&spec.name, cfg, &spec.state_dir, recipient, out).map_err(|e| {
            let _ = std::fs::remove_file(out);
            e.context("snapshot failed; the previous backup (if any) is untouched")
        })?;
        let blank = |outcome: &str, held: Option<String>, notes: Vec<String>| BackupSummary { item: item.clone(), sqlite: 0, files: 0, size: 0, sha256: String::new(), notes, outcome: outcome.into(), held };
        return Ok(match run.outcome {
            files::Outcome::BackedUp(info) => mk(info),
            files::Outcome::Unchanged => blank("unchanged", None, run.notes),
            files::Outcome::Held(h) => blank("held", Some(h.reason), run.notes),
        });
    }
    let manifest = spec.manifest()?;
    let info = snapshot::create(&manifest, spec.data_dir.as_deref(), &spec.tgt()?, recipient, out).map_err(|e| {
        let _ = std::fs::remove_file(out);
        e.context("snapshot failed; the previous backup (if any) is untouched")
    })?;
    Ok(mk(info))
}

/// Back up into a local folder store (safe atomic replace).
pub fn backup(spec: &ItemSpec, store: &Path, recipient: &age::pq::Recipient) -> Result<BackupSummary> {
    let store = LocalStore::open(store)?;
    let incoming = store.begin(&spec.name)?;
    let sum = snapshot_file(spec, recipient, &incoming.path)?;
    if !sum.has_blob() {
        let _ = std::fs::remove_file(&incoming.path);
        return Ok(sum);
    }
    let meta = store.commit(incoming, &sum.sha256, sum.size)?;
    Ok(BackupSummary { size: meta.size, sha256: meta.sha256, ..sum })
}

pub fn restore_item(spec: &ItemSpec, store: &Path, identity: &age::pq::Identity, kind: RestoreKind) -> Result<RestoreSummary> {
    let store = LocalStore::open(store)?;
    let (blob, _meta) = store.current_verified(&spec.name)?;
    restore_blob(spec, &blob, identity, kind)
}

/// Restore from an encrypted blob that is already on disk and hash-checked.
pub fn restore_blob(spec: &ItemSpec, blob: &Path, identity: &age::pq::Identity, kind: RestoreKind) -> Result<RestoreSummary> {
    restore_input(spec, restore::Input::Encrypted(blob, identity), kind)
}

/// Restore from a snapshot a node already decrypted (for agents that hold no key).
pub fn restore_plain(spec: &ItemSpec, plain: &Path, kind: RestoreKind) -> Result<RestoreSummary> {
    restore_input(spec, restore::Input::Plain(plain), kind)
}

fn restore_input(spec: &ItemSpec, input: restore::Input<'_>, kind: RestoreKind) -> Result<RestoreSummary> {
    let mode = match &kind {
        RestoreKind::Verify => restore::Mode::VerifyOnly,
        RestoreKind::Extract(p) => restore::Mode::ExtractTo(p.clone()),
        RestoreKind::InPlace => restore::Mode::InPlace,
    };
    if spec.plugin == "files" {
        let (n, aside) = files::restore(input, mode)?;
        return Ok(RestoreSummary { item: spec.name.clone(), kind, files: n, sqlite_checked: 0, healthy: false, aside, warnings: vec![] });
    }
    let manifest = spec.manifest()?;
    let rep = restore::restore(&manifest, spec.data_dir.as_deref(), &spec.tgt()?, input, mode)?;
    Ok(RestoreSummary {
        item: spec.name.clone(),
        kind,
        files: rep.files,
        sqlite_checked: rep.sqlite_checked,
        healthy: rep.health_checked,
        aside: rep.aside,
        warnings: rep.warnings,
    })
}

/// A cheap fingerprint of an item's source files (size and mtime), for watching for changes.
/// Only meaningful for items on this machine.
pub fn fingerprint(spec: &ItemSpec) -> Result<String> {
    use sha2::{Digest, Sha256};
    if spec.plugin == "files" {
        return files::current_fingerprint(&spec.name, spec.files.as_ref().context("no paths")?, &spec.state_dir);
    }
    let m = spec.manifest()?;
    let dir = spec.data_dir.clone().unwrap_or_else(|| m.source.data_dir.clone());
    let (inc, exc) = (m.include_set()?, m.exclude_set()?);
    let mut h = Sha256::new();
    for e in walkdir::WalkDir::new(&dir).sort_by_file_name().into_iter().filter_map(|e| e.ok()) {
        if !e.file_type().is_file() {
            continue;
        }
        let rel = e.path().strip_prefix(&dir)?.to_string_lossy().replace('\\', "/");
        if exc.is_match(&rel) || !(inc.is_match(&rel) || m.source.sqlite.contains(&rel)) {
            continue;
        }
        let md = e.metadata()?;
        let mt = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        h.update(format!("{rel}:{}:{mt}\n", md.len()).as_bytes());
    }
    // A live SQLite database in WAL mode keeps recent writes in "-wal" until a checkpoint, so the
    // main file can look unchanged while the data has changed.
    for db in &m.source.sqlite {
        let wal = dir.join(format!("{db}-wal"));
        if let Ok(md) = std::fs::metadata(&wal) {
            let mt = md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            h.update(format!("{db}-wal:{}:{mt}\n", md.len()).as_bytes());
        }
    }
    Ok(hex::encode(h.finalize()))
}

pub fn copy_status(item: &str, store: &Path) -> CopyStatus {
    let mut s = CopyStatus { item: item.to_string(), size: None, sha256: None, age_secs: None, error: None };
    let st = match LocalStore::open(store) {
        Ok(st) => st,
        Err(e) => {
            s.error = Some(format!("{e:#}"));
            return s;
        }
    };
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
        Err(e) => {
            // "no backup yet" is a state, not an error; corruption is an error.
            let m = format!("{e:#}");
            if !m.contains("no backup of") {
                s.error = Some(m);
            }
        }
    }
    s
}

/// Read an identity file for decrypting (kept here so callers need not import crypto).
pub fn load_identity(path: &Path) -> Result<age::pq::Identity> {
    crypto::read_identity_file(path).with_context(|| format!("reading identity {}", path.display()))
}
