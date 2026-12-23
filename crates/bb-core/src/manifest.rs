use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A declarative description of how to back up and restore one app.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub plugin: PluginInfo,
    pub source: Source,
    #[serde(default)]
    pub verify: Verify,
    #[serde(default)]
    pub restore: RestoreHooks,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginInfo {
    pub name: String,
    #[serde(default = "one")]
    pub version: u32,
    #[serde(default)]
    pub description: String,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Source {
    pub data_dir: PathBuf,
    /// SQLite databases (relative to data_dir), backed up with the online backup API.
    #[serde(default)]
    pub sqlite: Vec<String>,
    /// `table.column` of those databases that only record activity: a change there alone is not
    /// worth an upload.
    #[serde(default)]
    pub ignore_changes: Vec<String>,
    /// Globs (relative to data_dir) of other files to include.
    #[serde(default)]
    pub include: Vec<String>,
    /// Globs (relative to data_dir) to leave out.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Command (run where the app lives, via `sh -c`) that writes a dump into `$BB_STAGE`.
    /// Everything it leaves there is packed. For apps that bring their own dump command.
    #[serde(default)]
    pub dump: Option<String>,
    /// The same dump without the git repositories (database, settings, LFS). Used with
    /// `repos_dir` so the repositories can be handled separately (see `repos_mode`).
    #[serde(default, alias = "dump_slim")]
    pub dump_no_repos: Option<String>,
    /// How git repositories are backed up: `tips` (default: the latest commit of every branch
    /// and tag, no history) or `full` (the whole repositories, history included).
    #[serde(default)]
    pub repos_mode: Option<String>,
    #[serde(default)]
    pub repos_dir: Option<PathBuf>,
    /// Command (run where the app lives) that prints the repositories folder, e.g. read from
    /// the app's own settings. Wins over `repos_dir`, which it gets as `$BB_REPOS_DIR`.
    #[serde(default)]
    pub repos_dir_cmd: Option<String>,
    #[serde(default)]
    pub repos_cap_mb: Option<u64>,
    /// Command that prints the app's version (run where the app lives). Recorded in each
    /// snapshot; a restore warns, or refuses in place, if the snapshot is from a newer app.
    #[serde(default)]
    pub version_cmd: Option<String>,
    /// Only files directly in `data_dir`, not in folders inside it.
    #[serde(default)]
    pub shallow: bool,
}

impl Source {
    /// How deep to look for files under `data_dir`.
    pub fn depth(&self) -> usize {
        if self.shallow {
            1
        } else {
            usize::MAX
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Verify {
    /// Files (relative to data_dir) that must exist, or the snapshot is rejected.
    #[serde(default)]
    pub required: Vec<String>,
    /// Packed files matching `glob` must start with these bytes (hex), e.g. a KeePass header.
    #[serde(default)]
    pub magic: Vec<Magic>,
    /// A matching file modified less than this many seconds ago is treated as still being
    /// written: wait for it to go quiet (up to 15 s) or fail so the next run retries.
    #[serde(default)]
    pub settle_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Magic {
    pub glob: String,
    pub hex: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RestoreHooks {
    /// Shell command to stop the app before an in-place restore.
    pub stop: Option<String>,
    /// Shell command to start the app afterwards.
    pub start: Option<String>,
    /// Runs after the files are back and before the app starts (where the app lives), with
    /// `$BB_DATA_DIR` set to the restored folder: loads a database dump, unpacks a server dump.
    /// When it succeeds the manual `note` is not shown.
    #[serde(default)]
    pub load: Option<String>,
    /// Shell command that must exit 0 once the app is healthy again.
    pub health: Option<String>,
    /// Shown after a restore, for steps bb can't do for you.
    #[serde(default)]
    pub note: Option<String>,
    /// Never restore over live files: only into a folder you choose (`--to`). For apps where
    /// the live file is open in a desktop program (KeePassXC) or restored by hand (1Password).
    #[serde(default)]
    pub extract_only: bool,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self> {
        let m: Manifest = toml::from_str(text).context("parsing plugin manifest")?;
        m.validate()?;
        Ok(m)
    }

    /// Load a built-in plugin by name, or a manifest from a file path.
    pub fn load(name_or_path: &str) -> Result<Self> {
        if let Some(text) = crate::builtin_plugin(name_or_path) {
            return Self::parse(text);
        }
        let p = Path::new(name_or_path);
        let text = std::fs::read_to_string(p).with_context(|| {
            format!("`{name_or_path}` is not a built-in plugin and could not be read as a file")
        })?;
        Self::parse(&text)
    }

    fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            !self.plugin.name.is_empty()
                && self
                    .plugin
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "plugin name must be non-empty and contain only letters, digits, '-' or '_'"
        );
        for rel in self.source.sqlite.iter().chain(self.verify.required.iter()) {
            check_relative(rel)?;
        }
        for m in &self.verify.magic {
            Glob::new(&m.glob).with_context(|| format!("bad magic glob `{}`", m.glob))?;
            hex::decode(&m.hex).with_context(|| format!("magic `{}` is not hex", m.hex))?;
        }
        // Compile globs now so a bad pattern fails early.
        self.include_set()?;
        self.exclude_set()?;
        Ok(())
    }

    pub fn include_set(&self) -> Result<GlobSet> {
        build_set(&self.source.include)
    }

    pub fn exclude_set(&self) -> Result<GlobSet> {
        build_set(&self.source.exclude)
    }
}

fn build_set(patterns: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        b.add(Glob::new(p).with_context(|| format!("bad glob `{p}`"))?);
    }
    Ok(b.build()?)
}

/// Reject absolute paths and `..` so manifests can't reach outside data_dir.
pub fn check_relative(rel: &str) -> Result<()> {
    let p = Path::new(rel);
    anyhow::ensure!(
        p.is_relative()
            && !p
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
        "path `{rel}` must be relative and must not contain `..`"
    );
    Ok(())
}
