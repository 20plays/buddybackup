//! The store: a directory of encrypted blobs, used by a node for its own copies and for each
//! friend's replicas (and by a stand-alone agent as its backup folder).
//!
//! Layout (one directory per item, named by an opaque key so the store reveals no app names):
//!   <root>/<item_key>/current-<sha256>.bb   the encrypted snapshot
//!   <root>/<item_key>/current.json          { sha256, size, created_unix }
//!   <root>/<item_key>/pinned-<sha256>.bb/pinned.json  the owner's one frozen safety copy (optional)
//!   <root>/<item_key>/pending_delete.json   { deadline_unix }: current copy leaves at that time
//!
//! A new snapshot is received to a temp file, hash-checked and fsynced, then renamed to its own
//! content-named file. Only then is the metadata switched over (atomically), and only after
//! that is the old blob removed. At every moment the metadata names a complete blob, so a crash
//! or a failed upload never loses the last good copy.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlobMeta {
    pub sha256: String,
    pub size: u64,
    pub created_unix: u64,
}

static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How long friends keep a deleted item before removing it.
pub const DELETE_WINDOW_SECS: u64 = 6 * 3600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemState {
    pub current: Option<BlobMeta>,
    pub pinned: Option<BlobMeta>,
    pub pending_delete: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct LocalStore {
    root: PathBuf,
}

/// An incoming blob that has not replaced anything yet.
pub struct Incoming {
    pub path: PathBuf,
    item_dir: PathBuf,
}

pub fn item_key(item: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"buddybackup item v1:");
    h.update(item.as_bytes());
    hex::encode(&h.finalize()[..16])
}

pub fn is_key(k: &str) -> bool {
    k.len() == 32
        && k.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut n_total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        n_total += n as u64;
    }
    Ok((hex::encode(h.finalize()), n_total))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Write a small file so a crash leaves either the old or the new contents, never half.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("f"),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::write(&tmp, bytes)?;
    sync_file(&tmp)?;
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Some(d) = path.parent() {
        sync_dir(d);
    }
    Ok(())
}

fn read_meta(dir: &Path, slot: &str) -> Option<BlobMeta> {
    serde_json::from_slice(&fs::read(dir.join(format!("{slot}.json"))).ok()?).ok()
}

/// The blob file `meta` describes (also finds the older fixed-name layout).
fn blob_path(dir: &Path, slot: &str, meta: &BlobMeta) -> PathBuf {
    let named = dir.join(format!("{slot}-{}.bb", meta.sha256));
    let legacy = dir.join(format!("{slot}.bb"));
    if !named.exists() && legacy.exists() {
        legacy
    } else {
        named
    }
}

/// Also keep the blob under the older fixed name (`current.bb`), as a hardlink: no extra
/// space, and an older bb (after an automatic rollback) still finds the copy.
fn legacy_link(dir: &Path, slot: &str, blob: &Path) {
    let tmp = dir.join(format!(
        ".{slot}.bb.{}.link",
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if fs::hard_link(blob, &tmp).is_ok()
        && fs::rename(&tmp, dir.join(format!("{slot}.bb"))).is_err()
    {
        let _ = fs::remove_file(&tmp);
    }
}

/// Every blob file of a slot except `keep`.
fn other_blobs(dir: &Path, slot: &str, keep: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return vec![];
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            p != keep
                && n.ends_with(".bb")
                && (n == format!("{slot}.bb") || n.starts_with(&format!("{slot}-")))
        })
        .collect()
}

impl LocalStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root).with_context(|| format!("creating store {}", root.display()))?;
        Ok(Self { root })
    }

    /// `item` is a name, or `key:<32 hex>` when the caller already holds the opaque key
    /// (a friend's node only ever sees keys). Anything else that is not a valid key is
    /// hashed, so a hostile name can never escape the store.
    fn item_dir(&self, item: &str) -> PathBuf {
        match item.strip_prefix("key:") {
            Some(k) if is_key(k) => self.root.join(k),
            _ => self.root.join(item_key(item)),
        }
    }

    /// Start receiving a new blob for `item`.
    pub fn begin(&self, item: &str) -> Result<Incoming> {
        let dir = self.item_dir(item);
        fs::create_dir_all(&dir)?;
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("incoming.{}.{n}.tmp", std::process::id()));
        Ok(Incoming {
            path,
            item_dir: dir,
        })
    }

    /// Verify the received blob matches what the sender says it wrote, then make it the
    /// current copy. On any failure the temp file is removed and the old copy is untouched.
    /// A new current copy also cancels a pending delete: the item is wanted again.
    pub fn commit(
        &self,
        incoming: Incoming,
        expect_sha256: &str,
        expect_size: u64,
    ) -> Result<BlobMeta> {
        self.commit_slot(incoming, expect_sha256, expect_size, "current")
    }

    /// Same as `commit`, into the `current` or `pinned` slot.
    pub fn commit_slot(
        &self,
        incoming: Incoming,
        expect_sha256: &str,
        expect_size: u64,
        slot: &str,
    ) -> Result<BlobMeta> {
        self.commit_slot_at(incoming, expect_sha256, expect_size, slot, None)
    }

    /// Same as `commit_slot`, keeping a known creation time (a copy brought back from a friend).
    pub fn commit_slot_at(
        &self,
        incoming: Incoming,
        expect_sha256: &str,
        expect_size: u64,
        slot: &str,
        created: Option<u64>,
    ) -> Result<BlobMeta> {
        anyhow::ensure!(slot == "current" || slot == "pinned", "bad slot `{slot}`");
        let result = (|| -> Result<BlobMeta> {
            let (sha, size) = sha256_file(&incoming.path)?;
            if sha != expect_sha256 || size != expect_size {
                bail!("received blob does not match: expected {expect_sha256} ({expect_size} bytes), got {sha} ({size} bytes)");
            }
            sync_file(&incoming.path)?;
            let meta = BlobMeta {
                sha256: sha,
                size,
                created_unix: created.unwrap_or_else(now),
            };
            let dir = &incoming.item_dir;
            // 1. the blob under its own name (the old one is untouched), 2. switch the metadata,
            // 3. only then remove the old blob.
            let blob = dir.join(format!("{slot}-{}.bb", meta.sha256));
            fs::rename(&incoming.path, &blob)?;
            sync_dir(dir);
            write_atomic(
                &dir.join(format!("{slot}.json")),
                &serde_json::to_vec_pretty(&meta)?,
            )?;
            if slot == "current" {
                let _ = fs::remove_file(dir.join("pending_delete.json"));
            }
            legacy_link(dir, slot, &blob);
            let legacy = dir.join(format!("{slot}.bb"));
            for old in other_blobs(dir, slot, &blob) {
                if old != legacy {
                    let _ = fs::remove_file(old);
                }
            }
            Ok(meta)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&incoming.path);
        }
        result
    }

    fn verified(&self, item: &str, slot: &str) -> Result<(PathBuf, BlobMeta)> {
        let dir = self.item_dir(item);
        let what = if slot == "pinned" {
            "pinned copy"
        } else {
            "backup"
        };
        let meta = read_meta(&dir, slot)
            .with_context(|| format!("no {what} of `{item}` in this store"))?;
        let blob = blob_path(&dir, slot, &meta);
        let (sha, size) = sha256_file(&blob)?;
        if sha != meta.sha256 || size != meta.size {
            bail!("stored {what} of `{item}` is corrupt (hash/size mismatch); it must not be used");
        }
        Ok((blob, meta))
    }

    /// Path to the current blob, after re-verifying its hash against the stored metadata.
    pub fn current_verified(&self, item: &str) -> Result<(PathBuf, BlobMeta)> {
        self.verified(item, "current")
    }

    /// Whether there is a current copy at all (without checking it).
    pub fn has_current(&self, item: &str) -> bool {
        self.item_dir(item).join("current.json").exists()
    }

    /// What this store holds for an item, from metadata only (no hashing).
    pub fn state(&self, item: &str) -> ItemState {
        let dir = self.item_dir(item);
        ItemState {
            current: read_meta(&dir, "current"),
            pinned: read_meta(&dir, "pinned"),
            pending_delete: self.pending_delete(item),
        }
    }

    /// Keys of every item folder with anything in it.
    pub fn keys(&self) -> Vec<String> {
        fs::read_dir(&self.root)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|k| is_key(k))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn slot_size(&self, item: &str, slot: &str) -> u64 {
        let dir = self.item_dir(item);
        read_meta(&dir, slot)
            .and_then(|m| fs::metadata(blob_path(&dir, slot, &m)).ok())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    /// Size of the pinned copy (0 if none).
    pub fn pinned_size(&self, item: &str) -> u64 {
        self.slot_size(item, "pinned")
    }

    /// Bytes the *current* copy of `item` takes (0 if none), so a replacement can be
    /// quota-checked as growth only.
    pub fn current_size(&self, item: &str) -> u64 {
        self.slot_size(item, "current")
    }

    // ----------------------------------------------------------------- pins

    /// Freeze the current verified copy as the one pinned copy (replacing any earlier pin).
    pub fn pin(&self, item: &str) -> Result<BlobMeta> {
        let (blob, meta) = self.current_verified(item)?;
        let dir = self.item_dir(item);
        let tmp = dir.join(format!(
            "pinned.{}.tmp",
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::copy(&blob, &tmp)?;
        sync_file(&tmp)?;
        let (sha, size) = sha256_file(&tmp)?;
        if sha != meta.sha256 || size != meta.size {
            let _ = fs::remove_file(&tmp);
            bail!("pin copy did not match the verified copy; nothing was pinned");
        }
        let pinned = dir.join(format!("pinned-{}.bb", meta.sha256));
        fs::rename(&tmp, &pinned)?;
        sync_dir(&dir);
        write_atomic(&dir.join("pinned.json"), &serde_json::to_vec_pretty(&meta)?)?;
        legacy_link(&dir, "pinned", &pinned);
        let legacy = dir.join("pinned.bb");
        for old in other_blobs(&dir, "pinned", &pinned) {
            if old != legacy {
                let _ = fs::remove_file(old);
            }
        }
        Ok(meta)
    }

    pub fn unpin(&self, item: &str) -> Result<()> {
        let dir = self.item_dir(item);
        if !dir.join("pinned.json").exists() {
            bail!("`{item}` has no pinned copy here");
        }
        let _ = fs::remove_file(dir.join("pinned.json"));
        for b in other_blobs(&dir, "pinned", Path::new("")) {
            let _ = fs::remove_file(b);
        }
        // A pin outliving a swept item was the only reason the folder stayed.
        if !dir.join("current.json").exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        Ok(())
    }

    pub fn pinned_verified(&self, item: &str) -> Result<(PathBuf, BlobMeta)> {
        self.verified(item, "pinned")
    }

    // ------------------------------------------------------------- deletes

    /// Start the delete countdown for an item's current copy. Idempotent: an existing
    /// countdown keeps its original deadline.
    pub fn mark_delete(&self, item: &str, now: u64) -> Result<u64> {
        let dir = self.item_dir(item);
        if !dir.join("current.json").exists() {
            bail!("nothing to delete: no current copy of `{item}` here");
        }
        if let Some(d) = self.pending_delete(item) {
            return Ok(d);
        }
        let deadline = now + DELETE_WINDOW_SECS;
        write_atomic(
            &dir.join("pending_delete.json"),
            &serde_json::to_vec(&serde_json::json!({ "deadline_unix": deadline }))?,
        )?;
        Ok(deadline)
    }

    /// Cancel a pending delete. Returns false if none was pending.
    pub fn undelete(&self, item: &str) -> Result<bool> {
        let p = self.item_dir(item).join("pending_delete.json");
        if !p.exists() {
            return Ok(false);
        }
        fs::remove_file(p)?;
        Ok(true)
    }

    pub fn pending_delete(&self, item: &str) -> Option<u64> {
        let v: serde_json::Value = serde_json::from_slice(
            &fs::read(self.item_dir(item).join("pending_delete.json")).ok()?,
        )
        .ok()?;
        v.get("deadline_unix")?.as_u64()
    }

    /// Permanently remove current copies whose delete window has passed. A pinned copy is
    /// never removed. Returns the keys of the items swept.
    pub fn sweep(&self, now: u64) -> Result<Vec<String>> {
        let mut n = vec![];
        for e in fs::read_dir(&self.root)? {
            let dir = e?.path();
            let Ok(raw) = fs::read(dir.join("pending_delete.json")) else {
                continue;
            };
            let due = serde_json::from_slice::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v.get("deadline_unix").and_then(|d| d.as_u64()))
                .is_some_and(|d| d <= now);
            if !due {
                continue;
            }
            let _ = fs::remove_file(dir.join("current.json"));
            for b in other_blobs(&dir, "current", Path::new("")) {
                let _ = fs::remove_file(b);
            }
            let _ = fs::remove_file(dir.join("pending_delete.json"));
            if !dir.join("pinned.json").exists() {
                let _ = fs::remove_dir_all(&dir);
            }
            if let Some(k) = dir.file_name().and_then(|k| k.to_str()) {
                n.push(k.to_string());
            }
        }
        Ok(n)
    }

    /// Remove everything held for `item` at once: for a copy of another store that says it is gone.
    pub fn remove(&self, item: &str) -> Result<()> {
        match fs::remove_dir_all(self.item_dir(item)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Remove half-received uploads and other temp files older than `max_age` seconds
    /// (left behind when a connection dropped or the machine crashed).
    pub fn clean_stale_temp(&self, max_age: u64) {
        let Ok(rd) = fs::read_dir(&self.root) else {
            return;
        };
        for d in rd.flatten() {
            let Ok(files) = fs::read_dir(d.path()) else {
                continue;
            };
            for f in files.flatten() {
                let p = f.path();
                let is_tmp = p.extension().is_some_and(|x| x == "tmp");
                let old = f
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|a| a.as_secs() > max_age);
                if is_tmp && old {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }

    /// Bytes this store holds (current and pinned copies), for quota checks.
    /// Bytes stored. A blob and its hardlinked older name are counted once.
    pub fn usage(&self) -> u64 {
        use std::os::unix::fs::MetadataExt;
        fn walk(p: &Path, seen: &mut std::collections::HashSet<(u64, u64)>) -> u64 {
            let Ok(rd) = fs::read_dir(p) else { return 0 };
            let mut total = 0;
            for e in rd.flatten() {
                let path = e.path();
                if path.is_dir() {
                    total += walk(&path, seen);
                } else if path.extension().is_some_and(|x| x == "bb") {
                    if let Ok(m) = e.metadata() {
                        if seen.insert((m.dev(), m.ino())) {
                            total += m.len();
                        }
                    }
                }
            }
            total
        }
        walk(&self.root, &mut Default::default())
    }
}

/// Flush a finished file to disk.
fn sync_file(p: &Path) -> std::io::Result<()> {
    File::open(p)?.sync_all()
}

/// Flush a directory entry to disk so a rename survives a crash (best effort).
fn sync_dir(p: &Path) {
    if let Ok(d) = File::open(p) {
        let _ = d.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(st: &LocalStore, item: &str, data: &[u8]) {
        let inc = st.begin(item).unwrap();
        fs::write(&inc.path, data).unwrap();
        let mut h = Sha256::new();
        h.update(data);
        st.commit(inc, &hex::encode(h.finalize()), data.len() as u64)
            .unwrap();
    }

    #[test]
    fn pin_survives_replace_and_delete() {
        let t = tempfile::tempdir().unwrap();
        let st = LocalStore::open(t.path()).unwrap();
        put(&st, "a", b"one");
        st.pin("a").unwrap();
        put(&st, "a", b"two!");
        assert_eq!(
            fs::read(st.current_verified("a").unwrap().0).unwrap(),
            b"two!"
        );
        assert_eq!(
            fs::read(st.pinned_verified("a").unwrap().0).unwrap(),
            b"one"
        );
        assert_eq!(st.usage(), 3 + 4);
        let d = st.mark_delete("a", 1000).unwrap();
        assert_eq!(d, 1000 + DELETE_WINDOW_SECS);
        // still restorable during the window, and the deadline does not slide
        assert!(st.current_verified("a").is_ok());
        assert_eq!(st.mark_delete("a", 5000).unwrap(), d);
        assert_eq!(st.sweep(d - 1).unwrap().len(), 0);
        assert_eq!(st.sweep(d).unwrap().len(), 1);
        assert!(st.current_verified("a").is_err());
        assert!(
            st.pinned_verified("a").is_ok(),
            "pin must outlive the delete"
        );
        st.unpin("a").unwrap();
        assert_eq!(st.usage(), 0);
    }

    #[test]
    fn undelete_cancels() {
        let t = tempfile::tempdir().unwrap();
        let st = LocalStore::open(t.path()).unwrap();
        put(&st, "a", b"x");
        let d = st.mark_delete("a", 0).unwrap();
        assert!(st.undelete("a").unwrap());
        assert!(!st.undelete("a").unwrap());
        assert_eq!(st.sweep(d + 1).unwrap().len(), 0);
        assert!(st.current_verified("a").is_ok());
    }

    #[test]
    fn a_new_copy_cancels_a_pending_delete() {
        let t = tempfile::tempdir().unwrap();
        let st = LocalStore::open(t.path()).unwrap();
        put(&st, "a", b"x");
        let d = st.mark_delete("a", 0).unwrap();
        put(&st, "a", b"y"); // protected again inside the window
        assert!(st.pending_delete("a").is_none());
        assert_eq!(st.sweep(d + 1).unwrap().len(), 0);
        assert_eq!(fs::read(st.current_verified("a").unwrap().0).unwrap(), b"y");
    }

    #[test]
    fn replacing_keeps_one_blob_and_an_interrupted_switch_keeps_the_old_copy() {
        let t = tempfile::tempdir().unwrap();
        let st = LocalStore::open(t.path()).unwrap();
        put(&st, "a", b"one");
        put(&st, "a", b"two");
        let dir = t.path().join(item_key("a"));
        let blobs = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "bb"))
            .count();
        assert_eq!(
            blobs, 2,
            "the old blob is removed once the new one is in place (the other is its older name)"
        );
        // A crash after the new blob is renamed but before the metadata switches: the old
        // metadata still names a complete blob.
        let (old_path, old_meta) = st.current_verified("a").unwrap();
        fs::write(dir.join("current-ffff.bb"), b"three").unwrap();
        assert_eq!(st.current_verified("a").unwrap().1.sha256, old_meta.sha256);
        assert!(old_path.exists());
    }

    #[test]
    fn an_older_bb_still_finds_the_copy_and_it_is_counted_once() {
        let d = tempfile::tempdir().unwrap();
        let st = LocalStore::open(d.path()).unwrap();
        put(&st, "a", b"one");
        put(&st, "a", b"two!");
        st.pin("a").unwrap();
        let dir = st.item_dir("a");
        assert_eq!(fs::read(dir.join("current.bb")).unwrap(), b"two!");
        assert_eq!(fs::read(dir.join("pinned.bb")).unwrap(), b"two!");
        let blobs = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "bb"))
            .count();
        assert_eq!(blobs, 4, "named + legacy for each slot, no leftovers");
        assert_eq!(st.usage(), 8);
        st.unpin("a").unwrap();
        assert!(!dir.join("pinned.bb").exists());
    }

    #[test]
    fn reads_the_older_fixed_name_layout() {
        let t = tempfile::tempdir().unwrap();
        let st = LocalStore::open(t.path()).unwrap();
        put(&st, "a", b"old");
        let dir = t.path().join(item_key("a"));
        let (p, _) = st.current_verified("a").unwrap();
        fs::rename(p, dir.join("current.bb")).unwrap();
        assert_eq!(
            fs::read(st.current_verified("a").unwrap().0).unwrap(),
            b"old"
        );
        put(&st, "a", b"new");
        assert_eq!(fs::read(dir.join("current.bb")).unwrap(), b"new");
    }

    #[test]
    fn corrupt_pin_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let st = LocalStore::open(t.path()).unwrap();
        put(&st, "a", b"hello");
        st.pin("a").unwrap();
        let p = st.pinned_verified("a").unwrap().0;
        fs::write(p, b"hellO").unwrap();
        assert!(st.pinned_verified("a").is_err());
    }
}
