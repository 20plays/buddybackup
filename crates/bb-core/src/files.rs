//! The built-in loose-files plugin: named sets of paths (game saves, notes, configs) that
//! aren't an app. Limits here are guardrails, never failures:
//!  * an oversize file is skipped and reported once; the run still succeeds;
//!  * a set that suddenly grows, shrinks (files vanish) or changes wholesale is held and
//!    the owner is asked, instead of overwriting friends' good copies;
//!  * unchanged sets upload nothing.
//!
//! Held sets send nothing, so friends' copies (and their 6-hour delete clocks) are untouched.

use crate::restore::{self, Input, Mode};
use crate::snapshot::{self, SnapshotInfo};
use anyhow::{bail, Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const DEFAULT_MAX_FILE_MB: u64 = 100;
const GROWTH_FACTOR: u64 = 10;
const GROWTH_BYTES: u64 = 200 * 1024 * 1024;

/// Built-in excludes: regenerable or noisy data nobody needs backed up.
const DEFAULT_EXCLUDES: &[&str] = &[
    "**/.cache/**",
    "**/cache/**",
    "**/Cache/**",
    "**/tmp/**",
    "**/temp/**",
    "**/.tmp/**",
    "**/thumbnails/**",
    "**/.thumbnails/**",
    "**/logs/**",
    "**/*.log",
    "**/node_modules/**",
    "**/target/**",
    "**/build/**",
    "**/dist/**",
    "**/__pycache__/**",
    "**/*.pyc",
    "**/*.tmp",
    "**/*.swp",
    "**/.DS_Store",
    "**/Thumbs.db",
    "**/.Trash*/**",
    "**/*.bb-aside-*",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileSetCfg {
    /// Files, directories or globs. `~` is the home directory.
    pub paths: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Per-file sanity limit in MB (default 100). Oversize files are skipped, not failed.
    #[serde(default)]
    pub max_file_mb: Option<u64>,
    /// Lower numbers wait first when a friend's quota is tight (0 = lowest). Default 0.
    #[serde(default)]
    pub priority: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetState {
    /// Oversize files the owner said to back up anyway (paths or globs).
    #[serde(default)]
    pub allow: Vec<String>,
    /// Never back these up (paths or globs). Decided once, remembered.
    #[serde(default)]
    pub never: Vec<String>,
    #[serde(default)]
    pub limit_mb: Option<u64>,
    /// Oversize files already reported, so they're mentioned once, not every run.
    #[serde(default)]
    pub reported: Vec<String>,
    #[serde(default)]
    pub last: Option<Last>,
    #[serde(default)]
    pub held: Option<Held>,
    /// The owner said "go ahead" to the current hold; the next run proceeds once.
    #[serde(default)]
    pub confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Last {
    pub files: usize,
    pub bytes: u64,
    pub fingerprint: String,
    pub at: u64,
    /// path -> "size:mtime", for noticing when everything changed at once.
    pub per_file: BTreeMap<String, String>,
    /// Packed but not yet stored. Until it is, the set isn't "unchanged": otherwise a server
    /// that was off would leave the changes unsent for good.
    #[serde(default)]
    pub unsent: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Held {
    /// "growth", "shrink" or "mass-change".
    pub kind: String,
    pub reason: String,
    pub since: u64,
}

pub fn state_path(dir: &Path, set: &str) -> PathBuf {
    dir.join(format!("{set}.json"))
}

pub fn load_state(dir: &Path, set: &str) -> SetState {
    std::fs::read(state_path(dir, set))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_state(dir: &Path, set: &str, st: &SetState) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = state_path(dir, set).with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(st)?)?;
    std::fs::rename(&tmp, state_path(dir, set))?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: u64,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub files: Vec<Entry>,
    pub oversize: Vec<Entry>,
    pub total: u64,
}

fn expand_home(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(h) = std::env::var_os("HOME") {
            return format!("{}/{rest}", h.to_string_lossy());
        }
    }
    p.to_string()
}

fn set_of(pats: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in pats {
        let p = expand_home(p);
        b.add(Glob::new(&p).with_context(|| format!("bad pattern `{p}`"))?);
        // A plain directory pattern also means everything under it.
        b.add(Glob::new(&format!("{}/**", p.trim_end_matches('/')))?);
    }
    Ok(b.build()?)
}

/// The directory to start walking from for one pattern (everything before the first glob char).
fn walk_root(pat: &str) -> PathBuf {
    let mut root = PathBuf::new();
    for c in Path::new(pat).components() {
        let s = c.as_os_str().to_string_lossy();
        if s.contains(['*', '?', '[', '{']) {
            break;
        }
        root.push(c);
    }
    root
}

fn mtime_of(m: &std::fs::Metadata) -> u64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn scan(cfg: &FileSetCfg, st: &SetState) -> Result<Scan> {
    // Built-in excludes are matched below the set's own root, so a set that lives in /tmp
    // or a `build` folder isn't wiped out by them.
    let mut b0 = GlobSetBuilder::new();
    for p in DEFAULT_EXCLUDES {
        b0.add(Glob::new(p)?);
    }
    let builtin = b0.build()?;
    let mut default_ex: Vec<String> = cfg.exclude.clone();
    default_ex.extend(st.never.iter().cloned());
    let mut b = GlobSetBuilder::new();
    for p in &default_ex {
        let p = expand_home(p);
        b.add(Glob::new(&p).with_context(|| format!("bad exclude `{p}`"))?);
        b.add(Glob::new(&format!("{}/**", p.trim_end_matches('/')))?);
    }
    let excluded = b.build()?;
    let allowed = set_of(&st.allow)?;
    let limit = st
        .limit_mb
        .or(cfg.max_file_mb)
        .unwrap_or(DEFAULT_MAX_FILE_MB)
        * 1024
        * 1024;
    let mut out = Scan::default();
    let mut seen = std::collections::HashSet::new();
    for pat in &cfg.paths {
        let pat = expand_home(pat);
        let matcher = set_of(std::slice::from_ref(&pat))?;
        let root = walk_root(&pat);
        for ent in WalkDir::new(&root).follow_links(false).sort_by_file_name() {
            let Ok(ent) = ent else { continue }; // vanished or unreadable: not a failure
            let rel = ent.path().strip_prefix(&root).unwrap_or(ent.path());
            if !ent.file_type().is_file()
                || !matcher.is_match(ent.path())
                || excluded.is_match(ent.path())
                || builtin.is_match(rel)
            {
                continue;
            }
            let Ok(md) = std::fs::symlink_metadata(ent.path()) else {
                continue;
            };
            if !seen.insert(ent.path().to_path_buf()) {
                continue;
            }
            let e = Entry {
                path: ent.path().to_path_buf(),
                size: md.len(),
                mtime: mtime_of(&md),
            };
            if e.size > limit && !allowed.is_match(&e.path) {
                out.oversize.push(e);
            } else {
                out.total += e.size;
                out.files.push(e);
            }
        }
    }
    Ok(out)
}

fn fingerprint(files: &[Entry]) -> (String, BTreeMap<String, String>) {
    let mut h = Sha256::new();
    let mut map = BTreeMap::new();
    for f in files {
        let v = format!("{}:{}", f.size, f.mtime);
        h.update(f.path.to_string_lossy().as_bytes());
        h.update(b"\0");
        h.update(v.as_bytes());
        h.update(b"\n");
        map.insert(f.path.to_string_lossy().to_string(), v);
    }
    (hex::encode(h.finalize()), map)
}

/// What the guards say about going from `last` to `now`, or None to proceed.
pub fn check_guards(
    last: &Last,
    files: &[Entry],
    total: u64,
    per_file: &BTreeMap<String, String>,
) -> Option<Held> {
    let held = |kind: &str, reason: String| {
        Some(Held {
            kind: kind.into(),
            reason,
            since: now(),
        })
    };
    if last.bytes > 0
        && ((total >= last.bytes * GROWTH_FACTOR && total - last.bytes >= 1024 * 1024)
            || total >= last.bytes + GROWTH_BYTES)
    {
        return held(
            "growth",
            format!("this set grew from {} to {}", mb(last.bytes), mb(total)),
        );
    }
    // Everything gone at once is never a normal edit: a missing mount or a moved folder. This
    // also covers small sets, where losing half isn't unusual but losing all of it is.
    if last.files > 0 && files.is_empty() {
        return held("shrink", format!("all {} file(s) are gone (a drive not mounted, or the folder moved?). Friends' copies are untouched", last.files));
    }
    if last.files >= 5 && files.len() * 2 < last.files {
        return held(
            "shrink",
            format!("{} of {} files are gone (a missing mount or a bulk delete?). Friends' copies are untouched", last.files - files.len(), last.files),
        );
    }
    if files.len() >= 10 && last.files >= 10 {
        let changed = per_file
            .iter()
            .filter(|(k, v)| last.per_file.get(*k).is_some_and(|o| o != *v))
            .count();
        let shared = per_file
            .keys()
            .filter(|k| last.per_file.contains_key(*k))
            .count()
            .max(1);
        if changed * 10 >= shared * 9 {
            return held(
                "mass-change",
                format!("{changed} of {shared} files changed at once (ransomware or a bulk edit?)"),
            );
        }
    }
    None
}

fn mb(b: u64) -> String {
    format!("{:.1} MB", b as f64 / 1_000_000.0)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug)]
pub enum Outcome {
    BackedUp(SnapshotInfo),
    /// Nothing changed since the last backup; nothing was sent.
    Unchanged,
    /// Held for the owner's decision; nothing was sent.
    Held(Held),
}

pub struct Run {
    pub outcome: Outcome,
    /// Things to tell the owner once (skipped files, files that kept changing).
    pub notes: Vec<String>,
}

/// Record that the last backup really reached the store or the server.
pub fn mark_sent(state_dir: &Path, set: &str) -> Result<()> {
    crate::changes::mark_sent(state_dir, set)?;
    let mut st = load_state(state_dir, set);
    match &mut st.last {
        Some(l) if l.unsent => l.unsent = false,
        _ => return Ok(()),
    }
    save_state(state_dir, set, &st)
}

/// Send the set again at the next backup even if nothing changed: the server may not have it.
pub fn mark_unsent(state_dir: &Path, set: &str) -> Result<()> {
    let mut st = load_state(state_dir, set);
    match &mut st.last {
        Some(l) if !l.unsent => l.unsent = true,
        _ => return Ok(()),
    }
    save_state(state_dir, set, &st)
}

/// Scan, apply guards, copy consistently, and pack into `out` (only when there is something to send).
pub fn backup(
    set: &str,
    cfg: &FileSetCfg,
    state_dir: &Path,
    recipient: &age::pq::Recipient,
    out: &Path,
) -> Result<Run> {
    let mut st = load_state(state_dir, set);
    let sc = scan(cfg, &st)?;
    let mut notes = vec![];

    let fresh: Vec<&Entry> = sc
        .oversize
        .iter()
        .filter(|e| !st.reported.contains(&e.path.to_string_lossy().to_string()))
        .collect();
    if !fresh.is_empty() {
        let limit = st
            .limit_mb
            .or(cfg.max_file_mb)
            .unwrap_or(DEFAULT_MAX_FILE_MB);
        let list: Vec<String> = fresh
            .iter()
            .take(5)
            .map(|e| format!("{} ({})", e.path.display(), mb(e.size)))
            .collect();
        notes.push(format!(
            "skipped {} file(s) over {limit} MB: {}{}",
            fresh.len(),
            list.join(", "),
            if fresh.len() > 5 { ", ..." } else { "" }
        ));
        for e in fresh {
            st.reported.push(e.path.to_string_lossy().to_string());
        }
    }

    let (fp, per_file) = fingerprint(&sc.files);
    let unchanged = st
        .last
        .as_ref()
        .is_some_and(|l| !l.unsent && l.fingerprint == fp);
    if unchanged && st.held.is_none() {
        st.confirmed = false; // a go-ahead only covers the situation it was given for
        save_state(state_dir, set, &st)?;
        return Ok(Run {
            outcome: Outcome::Unchanged,
            notes,
        });
    }

    if !st.confirmed {
        if let Some(last) = &st.last {
            if let Some(h) = check_guards(last, &sc.files, sc.total, &per_file) {
                st.held = Some(h.clone());
                save_state(state_dir, set, &st)?;
                return Ok(Run {
                    outcome: Outcome::Held(h),
                    notes,
                });
            }
        }
    }
    if sc.files.is_empty() && st.last.is_none() {
        save_state(state_dir, set, &st)?;
        bail!("nothing in `{set}` matched yet; check which files and folders it includes");
    }

    // Copy each file to staging, retrying if it changes while being copied.
    let stage = tempfile::tempdir()?;
    let mut entries: Vec<(String, PathBuf)> = vec![];
    let mut busy = vec![];
    for (i, f) in sc.files.iter().enumerate() {
        let dst = stage.path().join(format!("f{i}"));
        let mut ok = false;
        for _ in 0..3 {
            let Ok(before) = std::fs::metadata(&f.path) else {
                break;
            }; // vanished: skip quietly
            if std::fs::copy(&f.path, &dst).is_err() {
                break;
            }
            let Ok(after) = std::fs::metadata(&f.path) else {
                break;
            };
            if before.len() == after.len()
                && mtime_of(&before) == mtime_of(&after)
                && std::fs::metadata(&dst)?.len() == before.len()
            {
                ok = true;
                break;
            }
        }
        if ok {
            entries.push((
                f.path.to_string_lossy().trim_start_matches('/').to_string(),
                dst,
            ));
        } else if f.path.exists() {
            busy.push(f.path.display().to_string());
        }
    }
    if !busy.is_empty() {
        notes.push(format!(
            "{} file(s) kept changing while being copied and were left for the next run: {}",
            busy.len(),
            busy.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let mut info = snapshot::pack("files", 1, &entries, recipient, out)?;
    info.warnings = notes.clone();

    st.last = Some(Last {
        files: sc.files.len(),
        bytes: sc.total,
        fingerprint: fp,
        at: now(),
        per_file,
        unsent: true,
    });
    st.held = None;
    st.confirmed = false;
    save_state(state_dir, set, &st)?;
    Ok(Run {
        outcome: Outcome::BackedUp(info),
        notes,
    })
}

/// A cheap fingerprint of the set's current files (for change watching).
pub fn current_fingerprint(set: &str, cfg: &FileSetCfg, state_dir: &Path) -> Result<String> {
    let st = load_state(state_dir, set);
    Ok(fingerprint(&scan(cfg, &st)?.files).0)
}

/// `bb files preview`: what would go, the total, the largest files, and what is skipped.
pub struct Preview {
    pub files: usize,
    pub total: u64,
    pub largest: Vec<Entry>,
    pub oversize: Vec<Entry>,
    pub held: Option<Held>,
}

pub fn preview(set: &str, cfg: &FileSetCfg, state_dir: &Path) -> Result<Preview> {
    let st = load_state(state_dir, set);
    let sc = scan(cfg, &st)?;
    let mut largest = sc.files.clone();
    largest.sort_by_key(|a| std::cmp::Reverse(a.size));
    largest.truncate(5);
    let (_, per_file) = fingerprint(&sc.files);
    let held = st.held.clone().or_else(|| {
        st.last
            .as_ref()
            .and_then(|l| check_guards(l, &sc.files, sc.total, &per_file))
    });
    Ok(Preview {
        files: sc.files.len(),
        total: sc.total,
        largest,
        oversize: sc.oversize,
        held,
    })
}

/// What a file-set restore did.
pub struct SetRestore {
    pub files: usize,
    /// Where replaced files went (the first one), if any were moved aside.
    pub aside: Option<PathBuf>,
    pub warnings: Vec<String>,
}

/// Restore a set: to its original paths (existing files moved aside, never overwritten), or
/// into `to`. Verify just unpacks and checks.
pub fn restore(input: Input<'_>, mode: Mode) -> Result<SetRestore> {
    let stage = tempfile::tempdir()?;
    let meta = restore::unpack(input, stage.path())?;
    anyhow::ensure!(
        meta.plugin == "files",
        "this backup is for `{}`, not a file set",
        meta.plugin
    );
    for rel in &meta.files {
        anyhow::ensure!(
            stage.path().join(rel).is_file(),
            "snapshot is missing `{rel}` listed in its index"
        );
    }
    let n = meta.files.len();
    match mode {
        Mode::VerifyOnly => Ok(SetRestore {
            files: n,
            aside: None,
            warnings: vec![],
        }),
        Mode::ExtractTo(dest) => {
            if dest.exists() {
                anyhow::ensure!(
                    dest.is_dir() && std::fs::read_dir(&dest)?.next().is_none(),
                    "{} exists and is not empty",
                    dest.display()
                );
            }
            restore::make_private_dir(&dest)?;
            for rel in &meta.files {
                let to = dest.join(rel);
                std::fs::create_dir_all(to.parent().unwrap())?;
                std::fs::copy(stage.path().join(rel), &to)?;
            }
            Ok(SetRestore {
                files: n,
                aside: None,
                warnings: vec![],
            })
        }
        Mode::InPlace => {
            let stamp = now();
            let mut first: Option<PathBuf> = None;
            let mut moved = 0usize;
            for rel in &meta.files {
                let to = Path::new("/").join(rel);
                if to.symlink_metadata().is_ok() {
                    let aside = PathBuf::from(format!("{}.bb-aside-{stamp}", to.display()));
                    std::fs::rename(&to, &aside)
                        .with_context(|| format!("moving {} aside", to.display()))?;
                    first.get_or_insert(aside);
                    moved += 1;
                }
                std::fs::create_dir_all(to.parent().unwrap())?;
                std::fs::copy(stage.path().join(rel), &to)
                    .with_context(|| format!("restoring {}", to.display()))?;
            }
            let warnings = if moved > 0 {
                vec![format!("{moved} file(s) that were there were kept next to the restored ones, ending in .bb-aside-{stamp}")]
            } else {
                vec![]
            };
            Ok(SetRestore {
                files: n,
                aside: first,
                warnings,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn cfg(dir: &Path) -> FileSetCfg {
        FileSetCfg {
            paths: vec![format!("{}/**", dir.display())],
            ..Default::default()
        }
    }
    fn write(p: PathBuf, n: usize) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![b'x'; n]).unwrap();
    }

    #[test]
    fn skips_noise_and_oversize_but_never_fails() {
        let d = tempfile::tempdir().unwrap();
        write(d.path().join("notes/a.txt"), 10);
        write(d.path().join("node_modules/x/y.js"), 10);
        write(d.path().join("x.log"), 10);
        write(d.path().join("big.bin"), 3 * 1024 * 1024);
        let mut c = cfg(d.path());
        c.max_file_mb = Some(1);
        let sc = scan(&c, &SetState::default()).unwrap();
        assert_eq!(sc.files.len(), 1);
        assert_eq!(sc.oversize.len(), 1);
        // The owner allows it once: now it's included.
        let st = SetState {
            allow: vec![sc.oversize[0].path.to_string_lossy().to_string()],
            ..Default::default()
        };
        assert_eq!(scan(&c, &st).unwrap().files.len(), 2);
    }

    fn last_for(files: usize, bytes: u64) -> Last {
        Last {
            files,
            bytes,
            fingerprint: "x".into(),
            at: 0,
            per_file: BTreeMap::new(),
            unsent: false,
        }
    }
    fn fake(n: usize) -> Vec<Entry> {
        (0..n)
            .map(|i| Entry {
                path: PathBuf::from(format!("/f{i}")),
                size: 1,
                mtime: 1,
            })
            .collect()
    }

    #[test]
    fn guards_hold_surprising_changes() {
        assert!(check_guards(&last_for(10, 100), &fake(9), 90, &BTreeMap::new()).is_none());
        // a small set whose files all vanish (an unmounted drive) is held, not wiped
        assert_eq!(
            check_guards(&last_for(3, 30), &fake(0), 0, &BTreeMap::new())
                .unwrap()
                .kind,
            "shrink"
        );
        assert!(check_guards(&last_for(3, 30), &fake(2), 20, &BTreeMap::new()).is_none());
        assert_eq!(
            check_guards(&last_for(10, 100), &fake(2), 20, &BTreeMap::new())
                .unwrap()
                .kind,
            "shrink"
        );
        assert_eq!(
            check_guards(
                &last_for(10, 1_000_000),
                &fake(10),
                20_000_000,
                &BTreeMap::new()
            )
            .unwrap()
            .kind,
            "growth"
        );
        // tiny sets growing from nothing-much are not "surprising growth"
        assert!(check_guards(&last_for(2, 100), &fake(2), 5000, &BTreeMap::new()).is_none());
        let mut l = last_for(10, 10);
        let mut now_map = BTreeMap::new();
        for i in 0..10 {
            l.per_file.insert(format!("/f{i}"), "1:1".into());
            now_map.insert(format!("/f{i}"), "1:2".into());
        }
        assert_eq!(
            check_guards(&l, &fake(10), 10, &now_map).unwrap().kind,
            "mass-change"
        );
    }
}
