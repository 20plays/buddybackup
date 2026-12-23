//! Restore from an encrypted snapshot.
//!
//! Safety rules:
//!  * The snapshot is fully decrypted and unpacked into a staging dir and checked
//!    (SQLite integrity, required files) before anything live is touched.
//!  * An in-place restore never deletes: replaced data is moved aside, and the report says where.
//!  * A restore is only reported successful if the plugin's health command passes (when configured).

use crate::exec::{shq, Target};
use crate::manifest::Manifest;
use crate::snapshot::{SnapshotMeta, META_NAME};
use anyhow::{anyhow, bail, Context, Result};
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub enum Mode {
    /// Decrypt, unpack and check in a scratch dir; touch nothing live.
    VerifyOnly,
    /// Unpack into this (new or empty) directory.
    ExtractTo(PathBuf),
    /// Replace the app's data in place (stop hook, move aside, place, start hook, health).
    InPlace,
}

#[derive(Debug, Default)]
pub struct RestoreReport {
    pub files: usize,
    pub sqlite_checked: usize,
    pub aside: Option<PathBuf>,
    pub health_checked: bool,
    /// The plugin's `load` step ran, so nothing is left to do by hand.
    pub loaded: bool,
    pub warnings: Vec<String>,
}

fn load_cmd(load: &str, dir: &Path) -> String {
    format!(
        "BB_DATA_DIR={} sh -c {}",
        shq(&dir.to_string_lossy()),
        shq(load)
    )
}

fn run_shell(what: &str, cmd: &str) -> Result<()> {
    let st = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .status()
        .with_context(|| format!("running {what} command"))?;
    let shown = if cmd.len() > 160 {
        format!(
            "{}…",
            cmd.chars().take(160).collect::<String>().replace('\n', " ")
        )
    } else {
        cmd.to_string()
    };
    anyhow::ensure!(st.success(), "{what} command failed ({st}): {shown}");
    Ok(())
}

/// Where the snapshot comes from: an encrypted blob plus the key, or an already-decrypted
/// stream (the zstd'd tar a node hands to an agent that holds no key).
pub enum Input<'a> {
    Encrypted(&'a Path, &'a age::pq::Identity),
    Plain(&'a Path),
}

pub fn restore(
    manifest: &Manifest,
    data_dir_override: Option<&Path>,
    target: &Target,
    input: Input<'_>,
    mode: Mode,
) -> Result<RestoreReport> {
    anyhow::ensure!(
        !(manifest.restore.extract_only && matches!(mode, Mode::InPlace)),
        "`{}` is only ever restored into a folder you choose, never over the live file. Use --to <folder>",
        manifest.plugin.name
    );
    let data_dir: PathBuf = data_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest.source.data_dir.clone());
    let mut report = RestoreReport::default();

    // Where to stage: same filesystem as the destination so the final move is a rename.
    let stage_parent: PathBuf = match &mode {
        Mode::VerifyOnly => std::env::temp_dir(),
        Mode::ExtractTo(p) => parent_of(p)?,
        Mode::InPlace if target.is_host() => parent_of(&data_dir)?,
        Mode::InPlace => std::env::temp_dir(),
    };
    fs::create_dir_all(&stage_parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".bb-staging-")
        .tempdir_in(&stage_parent)
        .with_context(|| format!("creating staging dir in {}", stage_parent.display()))?;

    // 1. Decrypt + decompress + unpack into staging.
    let meta = unpack(input, staging.path())?;
    anyhow::ensure!(
        meta.format == 1,
        "unsupported snapshot format {}",
        meta.format
    );
    anyhow::ensure!(
        meta.plugin == manifest.plugin.name,
        "snapshot is for plugin `{}`, not `{}`",
        meta.plugin,
        manifest.plugin.name
    );
    if meta.plugin_version > manifest.plugin.version {
        report.warnings.push(format!(
            "snapshot was made by a newer version of the `{}` plugin ({} > {})",
            meta.plugin, meta.plugin_version, manifest.plugin.version
        ));
    }
    report.files = meta.files.len();

    // 1b. A snapshot from a newer app than the one installed may not open there.
    if let Some(snap) = &meta.app_version {
        if let Some(cur) = crate::snapshot::app_version(manifest, target) {
            let (a, b) = (
                crate::snapshot::parse_version(snap),
                crate::snapshot::parse_version(&cur),
            );
            let newer = matches!((&a, &b), (Some(a), Some(b)) if a > b);
            if newer && matches!(mode, Mode::InPlace) {
                bail!("this backup was made by a newer version of the app ({snap}) than the one installed here ({cur}). Upgrade the app first, or restore with --to <folder> to look at it. Nothing was changed");
            }
            if newer {
                report.warnings.push(format!(
                    "backup is from a newer app version ({snap}) than installed ({cur})"
                ));
            } else if snap.trim() != cur.trim() {
                report.warnings.push(format!(
                    "backup was made by app version {snap}; installed is {cur}"
                ));
            }
        }
    }

    // 2. Check what we unpacked.
    for rel in &manifest.verify.required {
        anyhow::ensure!(
            staging.path().join(rel).exists(),
            "snapshot is missing required file `{rel}`"
        );
    }
    for rel in &meta.files {
        anyhow::ensure!(
            staging.path().join(rel).is_file(),
            "snapshot is missing `{rel}` listed in its index"
        );
    }
    for rel in &meta.sqlite {
        let conn = rusqlite::Connection::open_with_flags(
            staging.path().join(rel),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        crate::snapshot::sqlite_integrity(&conn)
            .with_context(|| format!("restored database `{rel}`"))?;
        report.sqlite_checked += 1;
    }

    // 3. Place it.
    match mode {
        Mode::VerifyOnly => {}
        Mode::ExtractTo(dest) => {
            let in_use = dest.exists() && (!dest.is_dir() || fs::read_dir(&dest)?.next().is_some());
            if in_use {
                // A password database is a file or two and belongs back in the folder it came
                // from, whatever else is there. Never over a file that's already there.
                anyhow::ensure!(
                    dest.is_dir() && manifest.restore.extract_only,
                    "{} exists and is not empty; refusing to extract into it",
                    dest.display()
                );
                for ent in fs::read_dir(staging.path())? {
                    let name = ent?.file_name();
                    anyhow::ensure!(
                        dest.join(&name).symlink_metadata().is_err(),
                        "{} already has a {}. Move that one away first, or choose another folder. Nothing was changed",
                        dest.display(),
                        name.to_string_lossy()
                    );
                }
            } else {
                make_private_dir(&dest)?;
            }
            move_children(staging.path(), &dest)?;
            if manifest.plugin.name == "github" {
                check_out(&dest.join("mirrors"), &mut report);
            }
        }
        Mode::InPlace => place_in_place(
            manifest,
            &data_dir,
            target,
            staging.path(),
            &meta,
            &mut report,
        )?,
    }
    if let Some(note) = &manifest.restore.note {
        if !report.loaded {
            report.warnings.push(note.clone());
        }
    }
    Ok(report)
}

/// A restored GitHub backup holds git's own storage (`mirrors/<owner>/<name>.git`). Put an
/// ordinary folder of the files, `mirrors/<owner>/<name>`, next to each.
fn check_out(mirrors: &Path, report: &mut RestoreReport) {
    let repos = fs::read_dir(mirrors)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|owner| fs::read_dir(owner.path()).into_iter().flatten().flatten())
        .map(|e| e.path());
    let mut failed = vec![];
    for repo in repos {
        let (Some(owner), Some(name)) = (
            repo.parent().and_then(Path::file_name),
            repo.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".git")),
        ) else {
            continue;
        };
        let folder = repo.with_file_name(name);
        let url = format!("https://github.com/{}/{name}.git", owner.to_string_lossy());
        let git = |args: &[&std::ffi::OsStr]| {
            Command::new("git")
                .args(args)
                // Large files aren't in the backup: don't try to download them.
                .env("GIT_LFS_SKIP_SMUDGE", "1")
                .env("GIT_TERMINAL_PROMPT", "0")
                .output()
                .is_ok_and(|o| o.status.success())
        };
        let done = git(&[
            "clone".as_ref(),
            "-q".as_ref(),
            // Its own copy of everything, so the two can be moved or deleted separately.
            "--no-hardlinks".as_ref(),
            repo.as_os_str(),
            folder.as_os_str(),
        ]) && git(&[
            "-C".as_ref(),
            folder.as_os_str(),
            "remote".as_ref(),
            "set-url".as_ref(),
            "origin".as_ref(),
            url.as_ref(),
        ]);
        if !done {
            failed.push(name.to_string());
        }
    }
    if !failed.is_empty() {
        report.warnings.push(format!(
            "couldn't make a folder of files for {} (is git installed here?); the .git folders have everything",
            failed.join(", ")
        ));
    }
}

/// Create a folder for restored (decrypted) data that only its owner can open. An existing
/// empty folder is tightened too.
pub fn make_private_dir(p: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(p).with_context(|| format!("creating {}", p.display()))?;
    fs::set_permissions(p, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn parent_of(p: &Path) -> Result<PathBuf> {
    let parent = p
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok(parent)
}

/// Decrypt a blob to the plain zstd'd tar stream, written to `out`. Used by a node that holds
/// the key and serves agents that don't.
pub fn decrypt_to(blob: &Path, identity: &age::pq::Identity, out: &Path) -> Result<()> {
    let f = File::open(blob).with_context(|| format!("opening {}", blob.display()))?;
    let dec = age::Decryptor::new(f).map_err(|e| anyhow!("not a valid backup file: {e}"))?;
    let mut r = dec
        .decrypt(std::iter::once(identity as &dyn age::Identity))
        .map_err(|e| anyhow!("cannot decrypt this backup with the given identity: {e}"))?;
    let mut o = File::create(out)?;
    std::io::copy(&mut r, &mut o)?;
    o.sync_all()?;
    Ok(())
}

pub fn unpack(input: Input<'_>, staging: &Path) -> Result<SnapshotMeta> {
    match input {
        Input::Encrypted(blob, identity) => {
            let f = File::open(blob).with_context(|| format!("opening {}", blob.display()))?;
            let dec =
                age::Decryptor::new(f).map_err(|e| anyhow!("not a valid backup file: {e}"))?;
            let r = dec
                .decrypt(std::iter::once(identity as &dyn age::Identity))
                .map_err(|e| anyhow!("cannot decrypt this backup with the given identity: {e}"))?;
            unpack_stream(r, staging)
        }
        Input::Plain(p) => unpack_stream(
            File::open(p).with_context(|| format!("opening {}", p.display()))?,
            staging,
        ),
    }
}

/// What a backup holds: every file's path and size, read straight from the archive
/// (nothing is written to disk).
pub fn list(input: Input<'_>) -> Result<Vec<(String, u64)>> {
    fn go<R: Read>(r: R) -> Result<Vec<(String, u64)>> {
        let z = zstd::Decoder::new(r)?;
        let mut ar = tar::Archive::new(z);
        let mut out = vec![];
        for ent in ar.entries()? {
            let ent = ent.context("reading snapshot (corrupt or truncated?)")?;
            if !ent.header().entry_type().is_file() {
                continue;
            }
            let path = ent.path()?.to_string_lossy().into_owned();
            if path != META_NAME {
                out.push((path, ent.header().size()?));
            }
        }
        Ok(out)
    }
    match input {
        Input::Encrypted(blob, identity) => {
            let f = File::open(blob).with_context(|| format!("opening {}", blob.display()))?;
            let dec =
                age::Decryptor::new(f).map_err(|e| anyhow!("not a valid backup file: {e}"))?;
            go(dec
                .decrypt(std::iter::once(identity as &dyn age::Identity))
                .map_err(|e| anyhow!("cannot decrypt this backup with the given identity: {e}"))?)
        }
        Input::Plain(p) => go(File::open(p).with_context(|| format!("opening {}", p.display()))?),
    }
}

fn unpack_stream<R: Read>(r: R, staging: &Path) -> Result<SnapshotMeta> {
    let z = zstd::Decoder::new(r)?;
    let mut ar = tar::Archive::new(z);
    ar.set_preserve_permissions(true);
    ar.set_preserve_mtime(true);
    let mut meta: Option<SnapshotMeta> = None;
    let mut repos = vec![];
    for ent in ar.entries()? {
        let mut ent = ent.context("reading snapshot (corrupt or truncated?)")?;
        let path = ent.path()?.to_string_lossy().into_owned();
        if path == META_NAME {
            let mut buf = vec![];
            ent.read_to_end(&mut buf)?;
            meta = Some(serde_json::from_slice(&buf)?);
        } else if !ent.unpack_in(staging)? {
            bail!("snapshot contains an unsafe path `{path}`");
        } else if let Some(repo) = path.strip_suffix(".git/HEAD") {
            repos.push(staging.join(format!("{repo}.git")));
        }
    }
    // Backups hold files, not empty folders, and git won't open a repository without these:
    // once its branch names are packed into one file, `refs` has nothing in it.
    for repo in repos {
        if repo.join("config").is_file() {
            for d in ["refs/heads", "refs/tags", "objects"] {
                fs::create_dir_all(repo.join(d))?;
            }
        }
    }
    meta.ok_or_else(|| anyhow!("snapshot has no {META_NAME}; it is incomplete"))
}

fn move_children(from: &Path, to: &Path) -> Result<()> {
    for ent in fs::read_dir(from)? {
        let ent = ent?;
        fs::rename(ent.path(), to.join(ent.file_name()))
            .with_context(|| format!("moving {} into {}", ent.path().display(), to.display()))?;
    }
    Ok(())
}

fn place_remote(
    manifest: &Manifest,
    data_dir: &Path,
    target: &Target,
    staging: &Path,
    meta: &SnapshotMeta,
    report: &mut RestoreReport,
) -> Result<()> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let d = shq(&data_dir.to_string_lossy());
    target.run("prepare", &format!("mkdir -p {d}"))?;
    if let Some(stop) = &manifest.restore.stop {
        target.run("stop", stop)?;
    } else {
        report
            .warnings
            .push("no stop command configured; make sure the app is stopped".into());
    }
    let mut managed: Vec<String> = vec![];
    for rel in &meta.files {
        if let Some(first) = Path::new(rel).components().next() {
            let f = first.as_os_str().to_string_lossy().to_string();
            if !managed.contains(&f) {
                managed.push(f);
            }
        }
    }
    for rel in &meta.sqlite {
        for suffix in ["-wal", "-shm", "-journal"] {
            managed.push(format!("{rel}{suffix}"));
        }
    }
    let aside = format!("{}.bb-aside-{stamp}", data_dir.display());
    let mut moved = false;
    for m in &managed {
        // Move aside inside the container; never delete. Every path is quoted: names come
        // from the snapshot and must never be read as shell.
        let (from, to) = (
            shq(&format!("{}/{m}", data_dir.display())),
            shq(&format!("{aside}/{m}")),
        );
        let cmd = format!("if [ -e {from} ] || [ -L {from} ]; then mkdir -p \"$(dirname {to})\" && mv {from} {to}; fi");
        target.run("move aside", &cmd)?;
        moved = true;
    }
    if moved {
        report.aside = Some(PathBuf::from(&aside));
    }
    target
        .push_dir(staging, data_dir)
        .with_context(|| format!("placing files; your previous data is intact in {aside}"))?;
    let _ = target.run(
        "ownership",
        &format!("find {d} -mindepth 1 -exec chown --reference={d} {{}} + 2>/dev/null || true"),
    );
    if let Some(load) = &manifest.restore.load {
        target.run("load", &load_cmd(load, data_dir)).context("the files are back, but loading the dump into the app failed (your previous data is intact; see the plugin's note for the manual steps)")?;
        report.loaded = true;
    }
    if let Some(start) = &manifest.restore.start {
        target.run("start", start)?;
    } else {
        report
            .warnings
            .push("no start command configured; start the app yourself".into());
    }
    if let Some(health) = &manifest.restore.health {
        let mut ok = false;
        for _ in 0..30 {
            if target.run("health", health).is_ok() {
                ok = true;
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        anyhow::ensure!(
            ok,
            "app did not become healthy after the restore. Your previous data is intact in {aside}"
        );
        report.health_checked = true;
    }
    Ok(())
}

fn place_in_place(
    manifest: &Manifest,
    data_dir: &Path,
    target: &Target,
    staging: &Path,
    meta: &SnapshotMeta,
    report: &mut RestoreReport,
) -> Result<()> {
    if !target.is_host() {
        return place_remote(manifest, data_dir, target, staging, meta, report);
    }
    fs::create_dir_all(data_dir)?;
    let owner = fs::metadata(data_dir)?;
    let (uid, gid) = (owner.uid(), owner.gid());

    if let Some(stop) = &manifest.restore.stop {
        run_shell("stop", stop)?; // abort before touching anything if the app won't stop
    } else {
        report
            .warnings
            .push("no stop command configured; make sure the app is stopped".into());
    }

    // Everything we are about to replace: top-level entries from the snapshot, and the
    // SQLite sidecar files of each database (a stale -wal would corrupt the restored DB).
    let mut managed: Vec<PathBuf> = vec![];
    for rel in &meta.files {
        if let Some(first) = Path::new(rel).components().next() {
            let p = PathBuf::from(first.as_os_str());
            if !managed.contains(&p) {
                managed.push(p);
            }
        }
    }
    for rel in &meta.sqlite {
        for suffix in ["-wal", "-shm", "-journal"] {
            managed.push(PathBuf::from(format!("{rel}{suffix}")));
        }
    }

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let aside = PathBuf::from(format!("{}.bb-aside-{stamp}", data_dir.display()));
    let mut moved_any = false;
    for rel in &managed {
        let src = data_dir.join(rel);
        if src.symlink_metadata().is_ok() {
            let dst = aside.join(rel);
            fs::create_dir_all(dst.parent().unwrap())?;
            fs::rename(&src, &dst)
                .with_context(|| format!("moving {} aside to {}", src.display(), dst.display()))?;
            moved_any = true;
        }
    }
    if moved_any {
        report.aside = Some(aside.clone());
    }

    let fail = |e: anyhow::Error| -> anyhow::Error {
        match &report_aside(&aside, moved_any) {
            Some(a) => e.context(format!(
                "restore failed part-way. Your previous data is intact in {a}; move it back to roll back"
            )),
            None => e,
        }
    };

    (|| -> Result<()> {
        move_children(staging, data_dir)?;
        // Hand ownership to whoever owns the data dir (matters when bb runs as root).
        for rel in &meta.files {
            let mut p = PathBuf::new();
            for comp in Path::new(rel).components() {
                p.push(comp);
                let _ = std::os::unix::fs::lchown(data_dir.join(&p), Some(uid), Some(gid));
            }
        }
        if let Some(load) = &manifest.restore.load {
            run_shell("load", &load_cmd(load, data_dir)).context("the files are back, but loading the dump into the app failed (see the plugin's note for the manual steps)")?;
            report.loaded = true;
        }
        if let Some(start) = &manifest.restore.start {
            run_shell("start", start)?;
        } else {
            report.warnings.push("no start command configured; start the app yourself".into());
        }
        if let Some(health) = &manifest.restore.health {
            let mut last = None;
            for _ in 0..30 {
                match run_shell("health", health) {
                    Ok(()) => {
                        last = None;
                        break;
                    }
                    Err(e) => {
                        last = Some(e);
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            }
            if let Some(e) = last {
                return Err(e.context("app did not become healthy after the restore"));
            }
            report.health_checked = true;
        }
        Ok(())
    })()
    .map_err(fail)
}

fn report_aside(aside: &Path, moved: bool) -> Option<String> {
    moved.then(|| aside.display().to_string())
}
