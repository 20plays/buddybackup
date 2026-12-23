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
    /// The app runs in this Docker container (its data folder is a mount on this machine).
    #[serde(default)]
    pub docker: Option<String>,
    /// There was more to look through than time allowed, so there may be others.
    #[serde(default)]
    pub partial: bool,
}

fn mb(bytes: u64) -> String {
    if bytes < 1_000_000 {
        format!("{} KB", (bytes / 1000).max(1))
    } else {
        format!("{} MB", bytes / 1_000_000)
    }
}

fn cmd_out(prog: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).to_string())
}

/// Host folders that Docker containers running one of `images` mount at `dest`, with the
/// container's name.
fn docker_mounts(images: &[&str], dest: &str) -> Vec<(PathBuf, String)> {
    let Some(ps) = cmd_out("docker", &["ps", "--format", "{{.Names}} {{.Image}}"]) else {
        return vec![];
    };
    let mut out = vec![];
    for l in ps.lines() {
        let Some((id, image)) = l.split_once(' ') else {
            continue;
        };
        if !images.iter().any(|i| image.to_lowercase().contains(i)) {
            continue;
        }
        if let Some(m) = cmd_out(
            "docker",
            &[
                "inspect",
                "-f",
                "{{range .Mounts}}{{.Source}}|{{.Destination}}\n{{end}}",
                id,
            ],
        ) {
            for line in m.lines() {
                if let Some((src, d)) = line.split_once('|') {
                    if d.trim() == dest {
                        out.push((PathBuf::from(src.trim()), id.to_string()));
                    }
                }
            }
        }
    }
    out
}

fn env_value(file: &str, key: &str) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file).ok()?;
    text.lines()
        .filter_map(|l| l.trim().strip_prefix(key)?.strip_prefix('='))
        .map(|v| PathBuf::from(v.trim().trim_matches('"').trim_matches('\'')))
        .next()
}

fn vaultwarden() -> Vec<Found> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut cands: Vec<(PathBuf, Option<String>)> = [
        "/var/lib/vaultwarden",
        "/var/lib/bitwarden_rs",
        "/opt/vaultwarden/data",
        "/opt/vaultwarden/vw-data",
        "/srv/vaultwarden/data",
        "/srv/vaultwarden",
        "/vw-data",
        "/data",
    ]
    .iter()
    .map(|p| (PathBuf::from(p), None))
    .collect();
    // Docker first: the same folder found both ways is a Docker install.
    let mut docker: Vec<(PathBuf, Option<String>)> =
        docker_mounts(&["vaultwarden", "bitwarden_rs"], "/data")
            .into_iter()
            .map(|(p, n)| (p, Some(n)))
            .collect();
    docker.append(&mut cands);
    let mut cands = docker;
    for f in [
        "/etc/vaultwarden.env",
        "/etc/default/vaultwarden",
        "/etc/vaultwarden/vaultwarden.env",
        "/opt/vaultwarden/.env",
    ] {
        cands.extend(env_value(f, "DATA_FOLDER").map(|p| (p, None)));
    }
    if let Some(h) = home {
        cands.push((h.join("vaultwarden/data"), None));
        cands.push((h.join("vw-data"), None));
    }
    // Extra places to look (non-standard installs, and the tests).
    if let Some(extra) = std::env::var_os("BB_DETECT_DIRS") {
        cands.extend(std::env::split_paths(&extra).map(|p| (p, None)));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = vec![];
    for (d, container) in cands {
        let db = d.join("db.sqlite3");
        let Ok(md) = std::fs::metadata(&db) else {
            continue;
        };
        let canon = std::fs::canonicalize(&d).unwrap_or(d.clone());
        if seen.insert(canon) {
            let how = container
                .as_ref()
                .map(|c| format!(", in the Docker container {c}"))
                .unwrap_or_default();
            out.push(Found {
                dir: Some(d.to_string_lossy().into()),
                what: format!("a Vaultwarden database ({}){how}", mb(md.len())),
                docker: container,
                partial: false,
            });
        }
    }
    out
}

fn in_path(prog: &str) -> bool {
    let paths = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&paths)
        .chain(
            ["/usr/local/bin", "/usr/bin", "/opt/forgejo", "/opt/gitea"]
                .iter()
                .map(PathBuf::from),
        )
        .any(|p| p.join(prog).is_file())
}

fn git_server(name: &str) -> Vec<Found> {
    let dirs = [
        format!("/var/lib/{name}"),
        format!("/opt/{name}"),
        format!("/home/git/{name}"),
    ];
    let has_dir = dirs.iter().find(|d| Path::new(d).is_dir());
    let docker = docker_mounts(&[name], "/data")
        .into_iter()
        .next()
        .map(|(_, n)| n);
    if in_path(name) || has_dir.is_some() || docker.is_some() {
        let how = docker
            .as_ref()
            .map(|c| format!(" (in the Docker container {c})"))
            .unwrap_or_default();
        vec![Found {
            dir: None,
            what: format!("{}{how}", name_title(name)),
            docker,
            partial: false,
        }]
    } else {
        vec![]
    }
}

fn name_title(n: &str) -> String {
    let mut c = n.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

/// Folders under the user's home (a few levels deep) that contain a KeePass database.
/// The second value: whether the search had to stop early.
pub fn find_kdbx_folders() -> (Vec<(PathBuf, usize)>, bool) {
    let mut partial = false;
    let Some(root) = std::env::var_os("HOME").map(PathBuf::from) else {
        return (vec![], partial);
    };
    let start = std::time::Instant::now();
    let mut found: std::collections::BTreeMap<PathBuf, usize> = Default::default();
    let skip = [
        "node_modules",
        "target",
        ".cache",
        ".cargo",
        ".rustup",
        ".local",
        ".npm",
        ".git",
        "snap",
        ".var",
        ".mozilla",
        ".config",
        // Old versions kept by Syncthing, and trash: not databases in use.
        ".stversions",
        ".Trash-1000",
        "Trash",
    ];
    let walker = walkdir::WalkDir::new(&root)
        .max_depth(8)
        .into_iter()
        .filter_entry(|e| {
            !(e.depth() > 0
                && e.file_type().is_dir()
                && e.file_name().to_str().is_some_and(|n| skip.contains(&n)))
        });
    for e in walker.flatten() {
        if start.elapsed() > Duration::from_secs(12) || found.len() >= 200 {
            partial = true;
            break;
        }
        if e.file_type().is_file()
            && e.file_name()
                .to_str()
                .is_some_and(|n| n.ends_with(".kdbx") && !n.ends_with(".old.kdbx"))
        {
            if let Some(p) = e.path().parent() {
                *found.entry(p.to_path_buf()).or_default() += 1;
            }
        }
    }
    (found.into_iter().collect(), partial)
}

/// What this computer has for `plugin`. Empty means "not here".
pub fn detect(plugin: &str) -> Vec<Found> {
    match plugin {
        "vaultwarden" | "vaultwarden-postgres" | "vaultwarden-mysql" => vaultwarden(),
        "forgejo" | "gitea" => git_server(plugin),
        "keepassxc" => {
            let (v, partial) = find_kdbx_folders();
            v.into_iter()
                .map(|(p, n)| Found {
                    dir: Some(p.to_string_lossy().into()),
                    what: format!("{n} KeePass database{}", if n == 1 { "" } else { "s" }),
                    docker: None,
                    partial,
                })
                .collect()
        }
        _ => vec![],
    }
}
