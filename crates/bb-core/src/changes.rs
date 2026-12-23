//! Has anything actually changed since the last upload? An app's dump or a fresh copy of its
//! files differs in bytes every time (timestamps, zip and git packing), so the files can't be
//! compared as they are. Each is reduced to what a restore would bring back:
//!
//! - SQLite databases: the rows, whatever their order on disk (a plugin may name columns that
//!   only record activity, like when a device last connected);
//! - zip dumps: the name, size and checksum of each file inside, not its date, and a database
//!   written out as SQL table by table;
//! - git repositories: which commit each branch and tag points to.
//!
//! A backup is skipped only when this matches what was last sent *and* the server still holds
//! that very copy.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};

/// Part name -> hash.
pub type Parts = BTreeMap<String, String>;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Sent {
    pub parts: Parts,
    /// The encrypted copy that was sent.
    pub sha256: String,
}

fn path(state_dir: &Path, item: &str, ext: &str) -> PathBuf {
    state_dir.join(format!("{item}.{ext}"))
}

pub fn last(state_dir: &Path, item: &str) -> Option<Sent> {
    serde_json::from_slice(&std::fs::read(path(state_dir, item, "sent")).ok()?).ok()
}

/// A copy was packed; it counts once `mark_sent` says it arrived.
pub fn packed(state_dir: &Path, item: &str, sent: &Sent) -> Result<()> {
    std::fs::create_dir_all(state_dir)?;
    std::fs::write(path(state_dir, item, "sending"), serde_json::to_vec(sent)?)?;
    Ok(())
}

pub fn mark_sent(state_dir: &Path, item: &str) -> Result<()> {
    match std::fs::rename(
        path(state_dir, item, "sending"),
        path(state_dir, item, "sent"),
    ) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// The names of parts that are new, gone or different (for the log).
pub fn differences<'a>(old: &'a Parts, new: &'a Parts) -> Vec<&'a str> {
    let mut v: Vec<&str> = new
        .iter()
        .filter(|(k, h)| old.get(*k) != Some(h))
        .map(|(k, _)| k.as_str())
        .chain(
            old.keys()
                .filter(|k| !new.contains_key(*k))
                .map(String::as_str),
        )
        .collect();
    v.sort();
    v
}

fn hex_of(h: Sha256) -> String {
    hex::encode(h.finalize())
}

/// Parts of a database: one per table, plus its layout.
pub fn sqlite(db: &Path, name: &str, ignore: &[String], out: &mut Parts) -> Result<()> {
    use rusqlite::{types::ValueRef, Connection, OpenFlags};
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut layout = Sha256::new();
    let mut tables = vec![];
    let mut q =
        c.prepare("SELECT type, name, coalesce(sql, '') FROM sqlite_master ORDER BY type, name")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (kind, table, sql): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
        layout.update(format!("{kind}\0{table}\0{sql}\0"));
        if kind == "table" {
            tables.push(table);
        }
    }
    out.insert(format!("{name} (layout)"), hex_of(layout));
    for t in tables {
        let quoted = format!("\"{}\"", t.replace('"', "\"\""));
        let mut q = c.prepare(&format!("SELECT * FROM {quoted}"))?;
        let skip: Vec<bool> = q
            .column_names()
            .map(|col| ignore.iter().any(|i| *i == format!("{t}.{col}")))
            .collect();
        let mut hashes: Vec<[u8; 32]> = vec![];
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let mut h = Sha256::new();
            for (i, skip) in skip.iter().enumerate() {
                if *skip {
                    continue;
                }
                let (tag, bytes) = match r.get_ref(i)? {
                    ValueRef::Null => (0u8, vec![]),
                    ValueRef::Integer(v) => (1, v.to_le_bytes().to_vec()),
                    ValueRef::Real(v) => (2, v.to_le_bytes().to_vec()),
                    ValueRef::Text(v) => (3, v.to_vec()),
                    ValueRef::Blob(v) => (4, v.to_vec()),
                };
                h.update([tag]);
                h.update((bytes.len() as u64).to_le_bytes());
                h.update(bytes);
            }
            hashes.push(h.finalize().into());
        }
        hashes.sort();
        let mut h = Sha256::new();
        hashes.iter().for_each(|x| h.update(x));
        out.insert(format!("{name}: {t}"), hex_of(h));
    }
    Ok(())
}

/// Files inside a git repository or a dump that change without anything being different.
fn noise(name: &str) -> bool {
    let in_git = name.split_once(".git/").is_some_and(|(_, inner)| {
        !(inner.starts_with("refs/") || inner == "HEAD" || inner == "packed-refs")
    });
    in_git
        || [
            "data/queues/",
            "data/indexers/",
            "data/sessions/",
            "data/tmp/",
            "log/",
        ]
        .iter()
        .any(|p| name.starts_with(p))
}

/// `refs/...` -> commit, from a repository's `packed-refs` text.
fn packed_refs(text: &str, repo: &str, out: &mut Parts) {
    for l in text.lines() {
        if let Some((oid, name)) = l.split_once(' ') {
            if !l.starts_with(['#', '^']) {
                out.entry(format!("{repo}{name}"))
                    .or_insert_with(|| oid.to_string());
            }
        }
    }
}

/// A file of a bare repository, by its path inside it. A ref is the same whether it is loose
/// or packed, and objects only matter through the refs.
fn git_file(
    repo: &str,
    inner: &str,
    read: impl FnOnce() -> Result<String>,
    out: &mut Parts,
) -> Result<()> {
    if inner == "packed-refs" {
        packed_refs(&read()?, repo, out);
    } else if inner == "HEAD" || inner.starts_with("refs/") {
        // A loose ref is newer than the same one in packed-refs.
        out.insert(format!("{repo}{inner}"), read()?.trim().to_string());
    }
    Ok(())
}

/// A plain file going into a backup: a repository's file, a zip dump, a tarred repository, or
/// anything else (its contents).
pub fn file(name: &str, p: &Path, ignore: &[String], out: &mut Parts) -> Result<()> {
    let text = || std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()));
    if let Some((repo, inner)) = name.split_once(".git/") {
        return git_file(&format!("{repo}: "), inner, text, out);
    }
    if let Some(repo) = name.strip_suffix(".git.tar") {
        return tarred_repo(repo, p, out);
    }
    if name.ends_with(".zip") && zip(name, p, ignore, out).is_ok() {
        return Ok(());
    }
    let (sha, _) = crate::store::sha256_file(p)?;
    out.insert(name.to_string(), sha);
    Ok(())
}

fn tarred_repo(repo: &str, p: &Path, out: &mut Parts) -> Result<()> {
    let mut a = tar::Archive::new(std::fs::File::open(p)?);
    out.insert(format!("{repo}: repository"), String::new());
    for e in a.entries()? {
        let mut e = e?;
        let inner = e
            .path()?
            .to_string_lossy()
            .trim_start_matches("./")
            .to_string();
        if e.header().entry_type().is_file() {
            git_file(
                &format!("{repo}: "),
                &inner,
                || {
                    let mut s = String::new();
                    e.read_to_string(&mut s)?;
                    Ok(s)
                },
                out,
            )?;
        }
    }
    Ok(())
}

/// A zip dump: each file's name, size and checksum, not its date. A database written out as SQL
/// is read table by table.
fn zip(name: &str, p: &Path, ignore: &[String], out: &mut Parts) -> Result<()> {
    let mut a = zip::ZipArchive::new(std::fs::File::open(p)?)?;
    let mut found = Parts::new();
    for i in 0..a.len() {
        let e = a.by_index(i)?;
        let entry = e.name()?.to_string();
        if e.is_dir() || noise(&entry) {
            continue;
        }
        let key = format!("{name}: {entry}");
        if entry.ends_with(".sql") {
            sql(&key, &mut std::io::BufReader::new(e), ignore, &mut found)?;
        } else {
            found.insert(key, format!("{:08x}:{}", e.crc32(), e.size()));
        }
    }
    out.append(&mut found);
    Ok(())
}

/// One part per table. Lines are counted whatever their order (a database server may return
/// rows differently after an update), and the header that says when it was written is skipped.
fn sql(name: &str, r: &mut dyn BufRead, ignore: &[String], out: &mut Parts) -> Result<()> {
    let mut tables: BTreeMap<String, Vec<[u8; 32]>> = BTreeMap::new();
    let mut table = "(layout)".to_string();
    let mut line = vec![];
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end();
        if text.is_empty() || text.starts_with("/*Generated by") || text.starts_with("-- ") {
            continue;
        }
        let mut kept = None;
        if let Some(rest) = text.strip_prefix("INSERT INTO ") {
            let t = rest.split(['(', ' ']).next().unwrap_or("");
            table = t.trim_matches(['"', '`']).to_string();
            kept = without_columns(rest, &table, ignore);
        } else if text.starts_with("CREATE ") || text.starts_with("DROP ") {
            table = "(layout)".to_string();
        }
        let bytes = kept.as_deref().map_or(line.as_slice(), str::as_bytes);
        tables
            .entry(table.clone())
            .or_default()
            .push(Sha256::digest(bytes).into());
    }
    for (t, mut lines) in tables {
        lines.sort();
        let mut h = Sha256::new();
        lines.iter().for_each(|x| h.update(x));
        out.insert(format!("{name}: {t}"), hex_of(h));
    }
    Ok(())
}

/// The values of `t ("a", "b") VALUES (1, 'x');` without the columns to ignore.
fn without_columns(insert: &str, table: &str, ignore: &[String]) -> Option<String> {
    let skip: Vec<&str> = ignore
        .iter()
        .filter_map(|i| i.strip_prefix(table)?.strip_prefix('.'))
        .collect();
    if skip.is_empty() {
        return None;
    }
    let (columns, values) = insert.split_once(" VALUES ")?;
    let columns = columns.split_once('(')?.1.rsplit_once(')')?.0;
    let values = values.trim_end_matches(';').strip_prefix('(')?;
    let values = values.strip_suffix(')')?;
    let mut split = vec![];
    let (mut start, mut quoted, mut depth) = (0, false, 0i32);
    for (i, c) in values.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                split.push(values[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    split.push(values[start..].trim());
    let columns: Vec<&str> = columns
        .split(',')
        .map(|c| c.trim().trim_matches(['"', '`']))
        .collect();
    (columns.len() == split.len()).then(|| {
        columns
            .iter()
            .zip(split)
            .filter(|(c, _)| !skip.contains(c))
            .map(|(c, v)| format!("{c}={v}"))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn a_database_counts_as_changed_only_by_its_rows() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("db");
        let c = rusqlite::Connection::open(&p).unwrap();
        c.execute_batch("CREATE TABLE d(id INTEGER, name TEXT, seen INTEGER); INSERT INTO d VALUES (1,'a',5),(2,'b',6);").unwrap();
        let parts = || {
            let mut m = Parts::new();
            sqlite(&p, "db", &["d.seen".into()], &mut m).unwrap();
            m
        };
        let first = parts();
        c.execute_batch("UPDATE d SET seen = 99; DELETE FROM d WHERE id=1; INSERT INTO d VALUES (1,'a',7); VACUUM;").unwrap();
        assert_eq!(parts(), first, "order and activity stamps don't count");
        c.execute_batch("UPDATE d SET name = 'z' WHERE id = 2;")
            .unwrap();
        assert_eq!(differences(&first, &parts()), ["db: d"]);
    }

    #[test]
    fn a_repository_counts_as_changed_only_by_its_refs() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f");
        let mut m = Parts::new();
        std::fs::write(&p, "# pack-refs\naaaa refs/heads/main\n").unwrap();
        file("mirrors/o/r.git/packed-refs", &p, &[], &mut m).unwrap();
        let packed = m.clone();
        m.clear();
        std::fs::write(&p, "aaaa\n").unwrap();
        file("mirrors/o/r.git/refs/heads/main", &p, &[], &mut m).unwrap();
        file("mirrors/o/r.git/objects/pack/x.pack", &p, &[], &mut m).unwrap();
        file("mirrors/o/r.git/FETCH_HEAD", &p, &[], &mut m).unwrap();
        assert_eq!(m, packed);
    }

    #[test]
    fn a_dump_ignores_when_it_was_made_and_names_the_table_that_changed() {
        let t = tempfile::tempdir().unwrap();
        let dump = |when: &str, login: u32, title: &str, order: bool| {
            let p = t.path().join("forgejo-dump.zip");
            let mut z = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            z.start_file("forgejo-db.sql", o).unwrap();
            let mut rows = [
                "INSERT INTO \"issue\" (\"id\", \"title\") VALUES (1, 'a, (b)');".to_string(),
                format!("INSERT INTO \"issue\" (\"id\", \"title\") VALUES (2, '{title}');"),
            ];
            if order {
                rows.reverse();
            }
            write!(z, "/*Generated by xorm {when}*/\nCREATE TABLE issue (id, title);\n{}\nINSERT INTO `user` (`id`, `last_login_unix`) VALUES (1, {login});\n", rows.join("\n")).unwrap();
            z.start_file("data/sessions/x", o).unwrap();
            write!(z, "{when}").unwrap();
            z.finish().unwrap();
            let mut m = Parts::new();
            file(
                "forgejo-dump.zip",
                &p,
                &["user.last_login_unix".into()],
                &mut m,
            )
            .unwrap();
            m
        };
        let first = dump("monday", 1, "bug", false);
        assert_eq!(dump("tuesday", 2, "bug", true), first);
        assert_eq!(
            differences(&first, &dump("tuesday", 2, "fixed", false)),
            ["forgejo-dump.zip: forgejo-db.sql: issue"]
        );
    }
}
