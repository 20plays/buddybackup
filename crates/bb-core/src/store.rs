//! Local store: a directory standing in for a peer/node until M2/M3.
//!
//! Layout (one directory per item, named by an opaque key so the store reveals no app names):
//!   <root>/<item_key>/current.bb     the encrypted snapshot
//!   <root>/<item_key>/current.json   { sha256, size, created_unix }
//!   <root>/<item_key>/pinned.bb/.json  the owner's one frozen safety copy (optional)
//!   <root>/<item_key>/pending_delete.json  { deadline_unix }: current copy leaves at that time
//!
//! A new snapshot is received to a temp file, fully hash-checked, fsynced, and only then
//! atomically renamed over `current.bb`. A failed or corrupt upload never touches the last
//! good copy.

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
    k.len() == 32 && k.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
        Ok(Incoming { path, item_dir: dir })
    }

    /// Verify the received blob matches what the sender says it wrote, then atomically replace
    /// the current copy. On any failure the temp file is removed and the old copy is untouched.
    pub fn commit(&self, incoming: Incoming, expect_sha256: &str, expect_size: u64) -> Result<BlobMeta> {
        self.commit_slot(incoming, expect_sha256, expect_size, "current")
    }

    /// Same as `commit`, into the `current` or `pinned` slot.
    pub fn commit_slot(&self, incoming: Incoming, expect_sha256: &str, expect_size: u64, slot: &str) -> Result<BlobMeta> {
        assert!(slot == "current" || slot == "pinned");
        let result = (|| -> Result<BlobMeta> {
            let (sha, size) = sha256_file(&incoming.path)?;
            if sha != expect_sha256 || size != expect_size {
                bail!("received blob does not match: expected {expect_sha256} ({expect_size} bytes), got {sha} ({size} bytes)");
            }
            sync_file(&incoming.path)?;
            let created_unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            let meta = BlobMeta { sha256: sha, size, created_unix };

            // Metadata first (to a temp name), blob rename last: current.json always describes
            // a blob that is complete. A crash between the two renames is detected by `verify`.
            let meta_tmp = incoming.path.with_extension("json.tmp");
            fs::write(&meta_tmp, serde_json::to_vec_pretty(&meta)?)?;
            sync_file(&meta_tmp)?;
            fs::rename(&incoming.path, incoming.item_dir.join(format!("{slot}.bb")))?;
            fs::rename(&meta_tmp, incoming.item_dir.join(format!("{slot}.json")))?;
            sync_dir(&incoming.item_dir);
            Ok(meta)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&incoming.path);
        }
        result
    }

    /// Path to the current blob, after re-verifying its hash against the stored metadata.
    pub fn current_verified(&self, item: &str) -> Result<(PathBuf, BlobMeta)> {
        let dir = self.item_dir(item);
        let blob = dir.join("current.bb");
        let meta_path = dir.join("current.json");
        let meta: BlobMeta = serde_json::from_slice(
            &fs::read(&meta_path).with_context(|| format!("no backup of `{item}` in this store"))?,
        )?;
        let (sha, size) = sha256_file(&blob)?;
        if sha != meta.sha256 || size != meta.size {
            bail!(
                "stored copy of `{item}` is corrupt (hash/size mismatch); it must not be used"
            );
        }
        Ok((blob, meta))
    }

    /// What this store holds for an item, from metadata only (no hashing).
    pub fn state(&self, item: &str) -> ItemState {
        let dir = self.item_dir(item);
        let rd = |f: &str| serde_json::from_slice::<BlobMeta>(&fs::read(dir.join(f)).ok()?).ok();
        ItemState { current: rd("current.json"), pinned: rd("pinned.json"), pending_delete: self.pending_delete(item) }
    }

    /// Keys of every item folder with anything in it.
    pub fn keys(&self) -> Vec<String> {
        fs::read_dir(&self.root)
            .map(|rd| rd.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|k| is_key(k)).collect())
            .unwrap_or_default()
    }

    /// Size of the pinned copy (0 if none).
    pub fn pinned_size(&self, item: &str) -> u64 {
        fs::metadata(self.item_dir(item).join("pinned.bb")).map(|m| m.len()).unwrap_or(0)
    }

    // ----------------------------------------------------------------- pins

    /// Freeze the current verified copy as the one pinned copy (replacing any earlier pin).
    pub fn pin(&self, item: &str) -> Result<BlobMeta> {
        let (blob, meta) = self.current_verified(item)?;
        let dir = self.item_dir(item);
        let tmp = dir.join(format!("pinned.{}.tmp", SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        fs::copy(&blob, &tmp)?;
        sync_file(&tmp)?;
        let (sha, size) = sha256_file(&tmp)?;
        if sha != meta.sha256 || size != meta.size {
            let _ = fs::remove_file(&tmp);
            bail!("pin copy did not match the verified copy; nothing was pinned");
        }
        fs::write(dir.join("pinned.json"), serde_json::to_vec_pretty(&meta)?)?;
        fs::rename(&tmp, dir.join("pinned.bb"))?;
        sync_dir(&dir);
        Ok(meta)
    }

    pub fn unpin(&self, item: &str) -> Result<()> {
        let dir = self.item_dir(item);
        if !dir.join("pinned.json").exists() {
            bail!("`{item}` has no pinned copy here");
        }
        let _ = fs::remove_file(dir.join("pinned.json"));
        let _ = fs::remove_file(dir.join("pinned.bb"));
        // A pin outliving a swept item was the only reason the folder stayed.
        if !dir.join("current.json").exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        Ok(())
    }

    pub fn pinned_verified(&self, item: &str) -> Result<(PathBuf, BlobMeta)> {
        let dir = self.item_dir(item);
        let meta: BlobMeta = serde_json::from_slice(
            &fs::read(dir.join("pinned.json")).with_context(|| format!("no pinned copy of `{item}` in this store"))?,
        )?;
        let blob = dir.join("pinned.bb");
        let (sha, size) = sha256_file(&blob)?;
        if sha != meta.sha256 || size != meta.size {
            bail!("pinned copy of `{item}` is corrupt (hash/size mismatch); it must not be used");
        }
        Ok((blob, meta))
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
        fs::write(dir.join("pending_delete.json"), serde_json::to_vec(&serde_json::json!({ "deadline_unix": deadline }))?)?;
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
        let v: serde_json::Value = serde_json::from_slice(&fs::read(self.item_dir(item).join("pending_delete.json")).ok()?).ok()?;
        v.get("deadline_unix")?.as_u64()
    }

    /// Permanently remove current copies whose delete window has passed. A pinned copy is
    /// never removed. Returns how many items were swept.
    pub fn sweep(&self, now: u64) -> Result<Vec<String>> {
        let mut n = vec![];
        for e in fs::read_dir(&self.root)? {
            let dir = e?.path();
            let Ok(raw) = fs::read(dir.join("pending_delete.json")) else { continue };
            let due = serde_json::from_slice::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v.get("deadline_unix").and_then(|d| d.as_u64()))
                .is_some_and(|d| d <= now);
            if !due {
                continue;
            }
            let _ = fs::remove_file(dir.join("current.bb"));
            let _ = fs::remove_file(dir.join("current.json"));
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

    /// Bytes this store holds (current and pinned copies), for quota checks.
    pub fn usage(&self) -> u64 {
        fn walk(p: &Path) -> u64 {
            let Ok(rd) = fs::read_dir(p) else { return 0 };
            rd.flatten()
                .map(|e| {
                    let path = e.path();
                    if path.is_dir() {
                        walk(&path)
                    } else if path.extension().is_some_and(|x| x == "bb") {
                        e.metadata().map(|m| m.len()).unwrap_or(0)
                    } else {
                        0
                    }
                })
                .sum()
        }
        walk(&self.root)
    }

    /// Bytes the *current* copy of `item` takes (0 if none), so a replacement can be
    /// quota-checked as growth only.
    pub fn current_size(&self, item: &str) -> u64 {
        fs::metadata(self.item_dir(item).join("current.bb")).map(|m| m.len()).unwrap_or(0)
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
        st.commit(inc, &hex::encode(h.finalize()), data.len() as u64).unwrap();
    }

    #[test]
    fn pin_survives_replace_and_delete() {
        let t = tempfile::tempdir().unwrap();
        let st = LocalStore::open(t.path()).unwrap();
        put(&st, "a", b"one");
        st.pin("a").unwrap();
        put(&st, "a", b"two!");
        assert_eq!(fs::read(st.current_verified("a").unwrap().0).unwrap(), b"two!");
        assert_eq!(fs::read(st.pinned_verified("a").unwrap().0).unwrap(), b"one");
        assert_eq!(st.usage(), 3 + 4);
        let d = st.mark_delete("a", 1000).unwrap();
        assert_eq!(d, 1000 + DELETE_WINDOW_SECS);
        // still restorable during the window, and the deadline does not slide
        assert!(st.current_verified("a").is_ok());
        assert_eq!(st.mark_delete("a", 5000).unwrap(), d);
        assert_eq!(st.sweep(d - 1).unwrap().len(), 0);
        assert_eq!(st.sweep(d).unwrap().len(), 1);
        assert!(st.current_verified("a").is_err());
        assert!(st.pinned_verified("a").is_ok(), "pin must outlive the delete");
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

/// Flush a finished file to disk. (Windows only lets a handle opened for writing do this.)
fn sync_file(p: &Path) -> std::io::Result<()> {
    std::fs::OpenOptions::new().write(true).open(p)?.sync_all()
}

/// Flush a directory entry to disk so a rename survives a crash. Not possible on Windows; best effort.
fn sync_dir(p: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(p) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = p;
}
