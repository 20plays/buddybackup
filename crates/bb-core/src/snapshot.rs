//! Create an encrypted snapshot of an app, as a stream:
//!   files -> tar -> zstd -> age (public key only) -> file
//!
//! SQLite databases are copied with the online backup API into a staging dir and integrity
//! checked *before* they are packed, so a corrupt database is rejected instead of replacing
//! the last good backup.

use crate::exec::{shq, Target};
use crate::manifest::Manifest;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const META_NAME: &str = "bb-meta.json";

/// Stored inside every snapshot (encrypted along with the data).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub format: u32,
    pub plugin: String,
    pub plugin_version: u32,
    pub bb_version: String,
    pub created_unix: u64,
    pub sqlite: Vec<String>,
    pub files: Vec<String>,
    /// What the app's own version command printed when this was made, if the plugin has one.
    #[serde(default)]
    pub app_version: Option<String>,
}

#[derive(Debug)]
pub struct SnapshotInfo {
    pub sha256: String,
    pub size: u64,
    pub files: usize,
    pub sqlite: usize,
    pub warnings: Vec<String>,
    /// What is in it, for telling whether the next one is any different (see `changes`).
    pub parts: crate::changes::Parts,
    /// Nothing differed from `same_as`, so nothing was written.
    pub unchanged: bool,
}

pub(crate) struct HashWriter<W: Write> {
    pub(crate) inner: W,
    pub(crate) hasher: Sha256,
    pub(crate) n: u64,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.n += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn is_sqlite_sidecar(rel: &str, dbs: &[String]) -> bool {
    dbs.iter().any(|d| {
        rel == format!("{d}-wal") || rel == format!("{d}-shm") || rel == format!("{d}-journal")
    })
}

/// Copy `src` to `dst` with SQLite's online backup, then check the copy.
pub fn sqlite_backup_checked(src: &Path, dst: &Path) -> Result<()> {
    use rusqlite::{backup::Backup, Connection, OpenFlags};
    let from = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening {}", src.display()))?;
    let mut to = Connection::open(dst)?;
    {
        let b = Backup::new(&from, &mut to)?;
        b.run_to_completion(256, std::time::Duration::from_millis(20), None)
            .with_context(|| format!("backing up {}", src.display()))?;
    }
    sqlite_integrity(&to)
        .with_context(|| format!("integrity check of backup of {}", src.display()))?;
    Ok(())
}

pub fn sqlite_integrity(conn: &rusqlite::Connection) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA integrity_check")?;
    let rows: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<_, _>>()?;
    if rows.len() == 1 && rows[0] == "ok" {
        Ok(())
    } else {
        bail!("SQLite integrity_check failed: {}", rows.join("; "));
    }
}

/// Write an encrypted snapshot of the app to `out_path`.
/// `data_dir` overrides the manifest's data_dir when given.
pub fn create(
    manifest: &Manifest,
    data_dir_override: Option<&Path>,
    target: &Target,
    recipient: &age::pq::Recipient,
    out_path: &Path,
    same_as: Option<&crate::changes::Parts>,
) -> Result<SnapshotInfo> {
    let remote_dir: PathBuf = data_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest.source.data_dir.clone());
    let mut warnings: Vec<String> = vec![];
    let scratch = tempfile::tempdir().context("creating scratch dir")?;

    // An app in another container: copy its data out first and work on the copy. Its
    // databases are copied with sqlite3's own backup inside the container first, because
    // copying a live database file (and its -wal) at different moments isn't consistent.
    let wants_files = !manifest.source.sqlite.is_empty() || !manifest.source.include.is_empty();
    let consistent = if target.is_host() || manifest.source.sqlite.is_empty() {
        None
    } else {
        container_sqlite_backup(manifest, &remote_dir, target, scratch.path(), &mut warnings)?
    };
    let data_dir: PathBuf = if target.is_host() {
        remote_dir.clone()
    } else if wants_files {
        let local = scratch.path().join("pulled");
        std::fs::create_dir_all(&local)?;
        target.pull_dir(&remote_dir, &local)?;
        local
    } else {
        scratch.path().join("nothing")
    };
    if wants_files || (target.is_host() && manifest.source.dump.is_none()) {
        anyhow::ensure!(
            data_dir.is_dir(),
            "data dir {} does not exist",
            remote_dir.display()
        );
    }

    // The app's own dump, if the plugin has one.
    let mut dumped: Vec<(String, PathBuf)> = vec![];
    if let Some(cmd) = pick_dump(manifest, target, &mut warnings)? {
        let stage = scratch.path().join("dump");
        std::fs::create_dir_all(&stage)?;
        if target.is_host() {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(&cmd)
                .env("BB_STAGE", &stage)
                .env("BB_DATA_DIR", &remote_dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .output()
                .context("running the dump command")?;
            anyhow::ensure!(
                out.status.success(),
                "the dump command failed ({}){}; refusing to replace the last good backup",
                out.status,
                crate::exec::tail_of(&out.stderr)
            );
        } else {
            let rs = Target::scratch_name();
            let rq = shq(&rs.to_string_lossy());
            let full = format!("rm -rf {rq} && mkdir -p {rq} && chmod 700 {rq} && BB_STAGE={rq} BB_DATA_DIR={} sh -c {}", shq(&remote_dir.to_string_lossy()), shq(&cmd));
            let r = target
                .run("dump", &full)
                .and_then(|_| target.pull_dir(&rs, &stage));
            let _ = target.run("cleanup", &format!("rm -rf {rq}"));
            r?;
        }
        for ent in WalkDir::new(&stage).sort_by_file_name() {
            let ent = ent?;
            if ent.file_type().is_file() {
                anyhow::ensure!(
                    ent.metadata()?.len() > 0,
                    "the dump produced an empty file `{}`",
                    ent.path().display()
                );
                dumped.push((
                    ent.path()
                        .strip_prefix(&stage)?
                        .to_string_lossy()
                        .replace('\\', "/"),
                    ent.path().to_path_buf(),
                ));
            }
        }
        anyhow::ensure!(!dumped.is_empty(), "the dump command produced nothing");
    }

    for rel in &manifest.verify.required {
        anyhow::ensure!(
            data_dir.join(rel).exists() || dumped.iter().any(|(r, _)| r == rel),
            "required file `{rel}` is missing from {}; refusing to back up",
            data_dir.display()
        );
    }

    let include = manifest.include_set()?;
    let exclude = manifest.exclude_set()?;
    let dbs = &manifest.source.sqlite;

    // 1. Stage consistent, checked copies of the databases.
    let staging = tempfile::tempdir().context("creating staging dir")?;
    let mut staged_dbs: Vec<(String, PathBuf)> = vec![];
    for (i, rel) in dbs.iter().enumerate() {
        let src = consistent
            .as_ref()
            .map(|d| d.join(format!("db{i}.sqlite")))
            .unwrap_or_else(|| data_dir.join(rel));
        anyhow::ensure!(
            src.is_file(),
            "database `{rel}` not found in {}",
            data_dir.display()
        );
        let dst = staging.path().join(format!("db{i}.sqlite"));
        sqlite_backup_checked(&src, &dst)?;
        staged_dbs.push((rel.clone(), dst));
    }

    // 2. Collect the other files.
    let mut files: Vec<(String, PathBuf)> = vec![];
    // A dump-only plugin may have no data folder at all; then there is nothing to walk.
    let walk = data_dir.is_dir().then(|| {
        WalkDir::new(&data_dir)
            .max_depth(manifest.source.depth())
            .follow_links(false)
            .sort_by_file_name()
    });
    for ent in walk.into_iter().flatten() {
        let ent = ent?;
        if !ent.file_type().is_file() {
            continue; // directories are implied; symlinks and specials are not backed up
        }
        let rel = ent
            .path()
            .strip_prefix(&data_dir)?
            .to_string_lossy()
            .replace('\\', "/");
        if dbs.contains(&rel) || is_sqlite_sidecar(&rel, dbs) {
            continue;
        }
        if exclude.is_match(&rel) || !include.is_match(&rel) {
            continue;
        }
        files.push((rel, ent.path().to_path_buf()));
    }

    anyhow::ensure!(
        !(files.is_empty() && dumped.is_empty() && staged_dbs.is_empty()),
        "nothing in {} matched this plugin's include list; refusing to replace the last good backup with an empty one",
        remote_dir.display()
    );
    for (rel, p) in files.iter().chain(dumped.iter()) {
        check_magic(manifest, rel, p)?;
    }

    // 3. Stream: tar -> zstd -> age -> hashing file writer.
    let mut entries: Vec<(String, PathBuf)> = dumped.clone();
    entries.extend(staged_dbs.iter().cloned());
    entries.extend(files.iter().cloned());
    let version = app_version(manifest, target);
    let mut parts = crate::changes::Parts::new();
    parts.insert(
        "version".into(),
        format!(
            "{}/{}",
            manifest.plugin.version,
            version.as_deref().unwrap_or("")
        ),
    );
    for (name, db) in &staged_dbs {
        crate::changes::sqlite(db, name, &manifest.source.ignore_changes, &mut parts)?;
    }
    for (name, path) in dumped.iter().chain(files.iter()) {
        crate::changes::file(name, path, &manifest.source.ignore_changes, &mut parts)?;
    }
    let unchanged = same_as == Some(&parts);
    let (sha256, size) = if unchanged {
        (String::new(), 0)
    } else {
        write_archive(
            out_path,
            recipient,
            &manifest.plugin.name,
            manifest.plugin.version,
            dbs.clone(),
            &entries,
            version,
        )?
    };
    Ok(SnapshotInfo {
        parts,
        unchanged,
        sha256,
        size,
        files: files.len() + dumped.len(),
        sqlite: staged_dbs.len(),
        warnings,
    })
}

/// Write the standard snapshot (tar -> zstd -> age, with `bb-meta.json` last) to `out_path`.
/// Returns the sha256 and size of the encrypted file.
fn write_archive(
    out_path: &Path,
    recipient: &age::pq::Recipient,
    plugin: &str,
    plugin_version: u32,
    sqlite: Vec<String>,
    entries: &[(String, PathBuf)],
    app_version: Option<String>,
) -> Result<(String, u64)> {
    let file =
        File::create(out_path).with_context(|| format!("creating {}", out_path.display()))?;
    let hw = HashWriter {
        inner: file,
        hasher: Sha256::new(),
        n: 0,
    };
    let enc = age::Encryptor::with_recipients(std::iter::once(recipient as &dyn age::Recipient))
        .map_err(|e| anyhow::anyhow!("age: {e}"))?;
    let zstd_w = zstd::Encoder::new(enc.wrap_output(hw)?, 3)?;
    let mut tar = tar::Builder::new(zstd_w);
    tar.mode(tar::HeaderMode::Complete);
    let mut packed = vec![];
    for (name, path) in entries {
        tar.append_path_with_name(path, name)
            .with_context(|| format!("adding {}", path.display()))?;
        packed.push(name.clone());
    }
    let meta = SnapshotMeta {
        format: 1,
        plugin: plugin.to_string(),
        plugin_version,
        bb_version: env!("CARGO_PKG_VERSION").to_string(),
        created_unix: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs(),
        sqlite,
        files: packed,
        app_version,
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta)?;
    let mut hdr = tar::Header::new_gnu();
    hdr.set_size(meta_bytes.len() as u64);
    hdr.set_mode(0o600);
    hdr.set_mtime(meta.created_unix);
    hdr.set_cksum();
    tar.append_data(&mut hdr, META_NAME, meta_bytes.as_slice())?;
    let hw = tar.into_inner()?.finish()?.finish()?;
    hw.inner.sync_all()?;
    Ok((hex::encode(hw.hasher.finalize()), hw.n))
}

/// Copy an app's SQLite databases with `sqlite3 .backup` inside its container, into
/// `<scratch>/consistent/db<i>.sqlite`. If the container has no `sqlite3`, fall back to copying
/// the files, with a warning.
fn container_sqlite_backup(
    m: &Manifest,
    remote_dir: &Path,
    target: &Target,
    scratch: &Path,
    warnings: &mut Vec<String>,
) -> Result<Option<PathBuf>> {
    let rs = Target::scratch_name();
    let rq = shq(&rs.to_string_lossy());
    let mut cmd = format!("command -v sqlite3 >/dev/null 2>&1 || exit 3; rm -rf {rq} && mkdir -p {rq} && chmod 700 {rq}");
    for (i, rel) in m.source.sqlite.iter().enumerate() {
        let src = remote_dir.join(rel);
        let dst = rs.join(format!("db{i}.sqlite"));
        cmd.push_str(&format!(
            " && sqlite3 {} {}",
            shq(&src.to_string_lossy()),
            shq(&format!(".backup {}", shq(&dst.to_string_lossy())))
        ));
    }
    let st = target
        .shell(&cmd)
        .status()
        .context("running sqlite3 in the container")?;
    if st.code() == Some(3) {
        warnings.push("the container has no sqlite3, so its database was copied while live; install sqlite3 there for a fully consistent backup".into());
        return Ok(None);
    }
    let local = scratch.join("consistent");
    std::fs::create_dir_all(&local)?;
    let r = (|| -> Result<()> {
        anyhow::ensure!(st.success(), "sqlite3 couldn't back up the database in the container ({st}); refusing to replace the last good backup");
        target.pull_dir(&rs, &local)
    })();
    let _ = target.run("cleanup", &format!("rm -rf {rq}"));
    r?;
    Ok(Some(local))
}

/// Ask the app (where it lives) for its version. Absent or failing is fine: no check then.
pub fn app_version(m: &Manifest, target: &Target) -> Option<String> {
    let cmd = m.source.version_cmd.as_ref()?;
    let out = target.shell(cmd).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    (!text.is_empty()).then_some(text)
}

/// The first dotted number in a version string, e.g. "Vaultwarden 1.30.1" -> [1,30,1].
pub fn parse_version(s: &str) -> Option<Vec<u64>> {
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let tok: String = s[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v: Vec<u64> = tok
        .trim_end_matches('.')
        .split('.')
        .filter_map(|x| x.parse().ok())
        .collect();
    (!v.is_empty()).then_some(v)
}

/// Shell that makes a one-commit-deep copy of every branch and tag of every bare repository
/// under `$BB_REPOS` into `$BB_STAGE/repos-tips/<path>.git.tar`. Needs `git` where the app lives.
/// The repositories belong to the app's user and the copy usually runs as root, which git refuses
/// ("dubious ownership"). `-c safe.directory` does not reach the `upload-pack` that a `file://` clone
/// starts on older git (Debian 12's 2.39, for one), so the exception goes in a throwaway global
/// config, which every git reads; the person's own ~/.gitconfig is not touched.
const TIPS_SH: &str = r#"command -v git >/dev/null || { echo "git is needed to back up branch tips" >&2; exit 1; }
G=$(mktemp -d) || exit 1; trap 'rm -rf "$G"' EXIT
printf '[safe]\n\tdirectory = *\n' > "$G/.gitconfig"; export HOME="$G" GIT_CONFIG_GLOBAL="$G/.gitconfig"
cd "$BB_REPOS" || { echo "bb: cannot open the repositories folder $BB_REPOS as $(id -un)" >&2; exit 1; }
find . -type d -name '*.git' -prune | while read -r r; do
  d="$BB_STAGE/repos-tips/$r"; mkdir -p "$(dirname "$d")"
  src="file://$(pwd)/${r#./}"
  git -c safe.directory='*' clone -q --bare --no-local --depth 1 --no-single-branch "$src" "$d" || { echo "bb: could not copy the repository ${r#./}" >&2; exit 1; }
  git -C "$d" -c safe.directory='*' fetch -q --depth 1 "$src" 'refs/tags/*:refs/tags/*' 2>/dev/null || true
  git -C "$d" remote remove origin 2>/dev/null || true
  # One tar per repository keeps its (empty) folders and file modes; snapshots hold only files.
  tar -C "$d" -cf "$d.tar" . && rm -rf "$d"
done"#;

/// Choose the dump command. Git-server plugins have a full dump and a no-repositories dump:
/// `tips` (the default) runs the second plus a branch-tips copy; `full` runs the first, unless the
/// repositories are over their size cap, in which case it falls back to `tips` (never to nothing).
fn pick_dump(m: &Manifest, target: &Target, warnings: &mut Vec<String>) -> Result<Option<String>> {
    let Some(full) = &m.source.dump else {
        return Ok(None);
    };
    let Some(base) = &m.source.dump_no_repos else {
        return Ok(Some(full.clone()));
    };
    if m.source.repos_dir.is_none() && m.source.repos_dir_cmd.is_none() {
        return Ok(Some(full.clone()));
    }
    let mut tips = match m.source.repos_mode.as_deref().unwrap_or("tips") {
        "tips" => true,
        "full" => false,
        other => bail!("repos_mode must be `tips` or `full`, not `{other}`"),
    };
    // Where the repositories really are (the app's settings say; the plugin's default is a guess).
    // A full dump carries the repositories itself, so there the folder is only for the size cap.
    let dir = match find_repos_dir(m, target) {
        Ok(d) => d,
        Err(e) if !tips => {
            warnings.push(format!("couldn't find the repositories to check their size, so they were backed up in full without the size cap ({e:#})"));
            return Ok(Some(full.clone()));
        }
        Err(e) => return Err(e),
    };
    if !tips {
        if let Some(cap) = m.source.repos_cap_mb {
            let mb = repos_size_mb(target, &dir)?;
            if mb > cap {
                warnings.push(format!("repositories are {mb} MB, over the {cap} MB limit for full backups; backed up the latest commit of every branch instead (set a higher repos_cap_mb to keep full history)"));
                tips = true;
            }
        }
    }
    if !tips {
        return Ok(Some(full.clone()));
    }
    Ok(Some(format!(
        "({base}) && BB_REPOS={} sh -c {}",
        shq(&dir.to_string_lossy()),
        shq(TIPS_SH)
    )))
}

/// The repositories folder: what `repos_dir_cmd` prints where the app lives, else `repos_dir`.
fn find_repos_dir(m: &Manifest, target: &Target) -> Result<PathBuf> {
    let Some(cmd) = &m.source.repos_dir_cmd else {
        return m
            .source
            .repos_dir
            .clone()
            .context("the plugin names no repositories folder");
    };
    let fallback = m
        .source
        .repos_dir
        .as_ref()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    let full = format!("BB_REPOS_DIR={} sh -c {}", shq(&fallback), shq(cmd));
    let out = target
        .shell(&full)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
        .context("looking for the git repositories")?;
    anyhow::ensure!(
        out.status.success(),
        "couldn't find the git repositories ({}){}; refusing to replace the last good backup",
        out.status,
        crate::exec::tail_of(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let dir = text
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("");
    anyhow::ensure!(
        dir.starts_with('/'),
        "looking for the git repositories gave `{dir}`, not a folder; refusing to replace the last good backup"
    );
    Ok(PathBuf::from(dir))
}

fn repos_size_mb(target: &Target, dir: &Path) -> Result<u64> {
    let out = target
        .shell(&format!(
            "du -sk {} 2>/dev/null | cut -f1",
            shq(&dir.to_string_lossy())
        ))
        .output()
        .context("measuring the repositories")?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0)
        / 1024)
}

fn check_magic(m: &Manifest, rel: &str, path: &Path) -> Result<()> {
    use std::io::Read;
    for rule in &m.verify.magic {
        if !globset::Glob::new(&rule.glob)?
            .compile_matcher()
            .is_match(rel)
        {
            continue;
        }
        if m.verify.settle_secs > 0 {
            let age = |p: &Path| {
                std::fs::metadata(p)
                    .and_then(|x| x.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
            };
            let start = std::time::Instant::now();
            while age(path).is_some_and(|a| a.as_secs() < m.verify.settle_secs) {
                if start.elapsed() > std::time::Duration::from_secs(15) {
                    bail!("`{rel}` is still being written; the last good backup is kept and the next run will retry");
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
        let want = hex::decode(&rule.hex)?;
        let mut head = vec![0u8; want.len()];
        let n = File::open(path)?.read(&mut head)?;
        anyhow::ensure!(n == want.len() && head == want, "`{rel}` doesn't look like a valid file of its kind (bad header); refusing to replace the last good backup with it");
    }
    Ok(())
}

/// Pack named files into the standard snapshot (tar -> zstd -> age) at `out_path`.
/// Used by plugins whose files don't live under one data dir (loose-file sets).
pub fn pack(
    plugin: &str,
    plugin_version: u32,
    entries: &[(String, PathBuf)],
    recipient: &age::pq::Recipient,
    out_path: &Path,
) -> Result<SnapshotInfo> {
    let (sha256, size) = write_archive(
        out_path,
        recipient,
        plugin,
        plugin_version,
        vec![],
        entries,
        None,
    )?;
    Ok(SnapshotInfo {
        sha256,
        size,
        files: entries.len(),
        sqlite: 0,
        warnings: vec![],
        parts: Default::default(),
        unchanged: false,
    })
}
