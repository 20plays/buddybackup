//! Finding where an app keeps its data, so nobody has to type a folder they're unsure about.
//! Runs on the computer that runs the app (the agent), and only looks; it changes nothing.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Found {
    /// The data folder to protect (none for apps that are dumped through their own tools).
    pub dir: Option<String>,
    /// A short human description of what was found.
    pub what: String,
}

fn mb(bytes: u64) -> String {
    if bytes < 1_000_000 {
        format!("{} KB", (bytes / 1000).max(1))
    } else {
        format!("{} MB", bytes / 1_000_000)
    }
}

fn cmd_out(prog: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(prog).args(args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).to_string())
}

/// Host folders that Docker containers running one of `images` mount at `dest`.
fn docker_mounts(images: &[&str], dest: &str) -> Vec<PathBuf> {
    let Some(ps) = cmd_out("docker", &["ps", "--format", "{{.ID}} {{.Image}}"]) else { return vec![] };
    let mut out = vec![];
    for l in ps.lines() {
        let Some((id, image)) = l.split_once(' ') else { continue };
        if !images.iter().any(|i| image.to_lowercase().contains(i)) {
            continue;
        }
        if let Some(m) = cmd_out("docker", &["inspect", "-f", "{{range .Mounts}}{{.Source}}|{{.Destination}}\n{{end}}", id]) {
            for line in m.lines() {
                if let Some((src, d)) = line.split_once('|') {
                    if d.trim() == dest {
                        out.push(PathBuf::from(src.trim()));
                    }
                }
            }
        }
    }
    out
}

fn env_value(file: &str, key: &str) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file).ok()?;
    text.lines().filter_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=')).map(|v| PathBuf::from(v.trim().trim_matches('"').trim_matches('\''))).next()
}

fn vaultwarden() -> Vec<Found> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut cands: Vec<PathBuf> = ["/var/lib/vaultwarden", "/var/lib/bitwarden_rs", "/opt/vaultwarden/data", "/opt/vaultwarden/vw-data", "/srv/vaultwarden/data", "/srv/vaultwarden", "/vw-data", "/data"]
        .iter()
        .map(PathBuf::from)
        .collect();
    for f in ["/etc/vaultwarden.env", "/etc/default/vaultwarden", "/etc/vaultwarden/vaultwarden.env", "/opt/vaultwarden/.env"] {
        cands.extend(env_value(f, "DATA_FOLDER"));
    }
    if let Some(h) = home {
        cands.push(h.join("vaultwarden/data"));
        cands.push(h.join("vw-data"));
    }
    cands.extend(docker_mounts(&["vaultwarden", "bitwarden_rs"], "/data"));
    // Extra places to look (non-standard installs, and the tests).
    if let Some(extra) = std::env::var_os("BB_DETECT_DIRS") {
        cands.extend(std::env::split_paths(&extra));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = vec![];
    for d in cands {
        let db = d.join("db.sqlite3");
        let Ok(md) = std::fs::metadata(&db) else { continue };
        let canon = std::fs::canonicalize(&d).unwrap_or(d.clone());
        if seen.insert(canon) {
            out.push(Found { dir: Some(d.to_string_lossy().into()), what: format!("a Vaultwarden database ({})", mb(md.len())) });
        }
    }
    out
}

fn in_path(prog: &str) -> bool {
    let paths = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&paths).chain(["/usr/local/bin", "/usr/bin", "/opt/forgejo", "/opt/gitea"].iter().map(PathBuf::from)).any(|p| p.join(prog).is_file())
}

fn git_server(name: &str) -> Vec<Found> {
    let dirs = [format!("/var/lib/{name}"), format!("/opt/{name}"), format!("/home/git/{name}")];
    let has_dir = dirs.iter().find(|d| Path::new(d).is_dir());
    let docker = !docker_mounts(&[name], "/data").is_empty();
    if in_path(name) || has_dir.is_some() || docker {
        let how = if docker { " (in Docker)" } else { "" };
        vec![Found { dir: None, what: format!("{}{how}", name_title(name)) }]
    } else {
        vec![]
    }
}

fn name_title(n: &str) -> String {
    let mut c = n.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Folders under the user's home (a few levels deep) that contain a KeePass database.
pub fn find_kdbx_folders() -> Vec<(PathBuf, usize)> {
    let Some(root) = std::env::var_os("HOME").map(PathBuf::from) else { return vec![] };
    let start = std::time::Instant::now();
    let mut found: std::collections::BTreeMap<PathBuf, usize> = Default::default();
    let skip = ["node_modules", "target", ".cache", ".cargo", ".rustup", ".local", ".npm", ".git", "snap", ".var", ".mozilla", ".config"];
    let walker = walkdir::WalkDir::new(&root).max_depth(5).into_iter().filter_entry(|e| !(e.depth() > 0 && e.file_type().is_dir() && e.file_name().to_str().map_or(false, |n| skip.contains(&n))));
    for e in walker.flatten() {
        if start.elapsed() > Duration::from_secs(4) || found.len() >= 12 {
            break;
        }
        if e.file_type().is_file() && e.file_name().to_str().map_or(false, |n| n.ends_with(".kdbx") && !n.ends_with(".old.kdbx")) {
            if let Some(p) = e.path().parent() {
                *found.entry(p.to_path_buf()).or_default() += 1;
            }
        }
    }
    found.into_iter().collect()
}

/// What this computer has for `plugin`. Empty means "not here".
pub fn detect(plugin: &str) -> Vec<Found> {
    match plugin {
        "vaultwarden" | "vaultwarden-postgres" | "vaultwarden-mysql" => vaultwarden(),
        "forgejo" | "gitea" => git_server(plugin),
        "keepassxc" => find_kdbx_folders()
            .into_iter()
            .map(|(p, n)| Found { dir: Some(p.to_string_lossy().into()), what: format!("{n} KeePass database{}", if n == 1 { "" } else { "s" }) })
            .collect(),
        _ => vec![],
    }
}
