//! Where an app lives: on this machine, or in another container we reach with `lxc` / `docker`.
//! The plugin manifest is identical for all of them; only commands and file copies change.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Host,
    Lxc(String),
    Docker(String),
}

impl Target {
    /// `host`, `lxc:<name>` or `docker:<name>`. Empty means host.
    pub fn parse(s: &str) -> Result<Target> {
        let s = s.trim();
        if s.is_empty() || s == "host" {
            return Ok(Target::Host);
        }
        let (kind, name) = s
            .split_once(':')
            .with_context(|| format!("target `{s}` should be host, lxc:<name> or docker:<name>"))?;
        anyhow::ensure!(
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
            "bad container name `{name}`"
        );
        match kind {
            "lxc" => Ok(Target::Lxc(name.into())),
            "docker" => Ok(Target::Docker(name.into())),
            _ => bail!("unknown target kind `{kind}` (use host, lxc or docker)"),
        }
    }

    pub fn from_opt(s: Option<&str>) -> Result<Target> {
        Self::parse(s.unwrap_or(""))
    }

    pub fn is_host(&self) -> bool {
        *self == Target::Host
    }

    /// A command that runs `sh -c <cmd>` where the app lives.
    pub fn shell(&self, cmd: &str) -> Command {
        match self {
            Target::Host => {
                let mut c = Command::new("sh");
                c.arg("-c").arg(cmd);
                c
            }
            Target::Lxc(n) => {
                let mut c = Command::new("lxc");
                c.args(["exec", n, "--", "sh", "-c", cmd]);
                c
            }
            Target::Docker(n) => {
                let mut c = Command::new("docker");
                c.args(["exec", n, "sh", "-c", cmd]);
                c
            }
        }
    }

    pub fn run(&self, what: &str, cmd: &str) -> Result<()> {
        let out = self
            .shell(cmd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .with_context(|| format!("running {what} command"))?;
        // The program's own complaint is what the person needs; the long command is not.
        anyhow::ensure!(
            out.status.success(),
            "{what} command failed ({}){}",
            out.status,
            tail_of(&out.stderr)
        );
        Ok(())
    }

    /// Copy a directory's contents from the target into the (existing, empty) `local` dir.
    pub fn pull_dir(&self, remote: &Path, local: &Path) -> Result<()> {
        let r = remote.to_string_lossy();
        match self {
            Target::Host => bail!("pull_dir is only for containers"),
            Target::Docker(n) => {
                let st = Command::new("docker")
                    .arg("cp")
                    .arg(format!("{n}:{r}/."))
                    .arg(local)
                    .status()
                    .context("running docker cp")?;
                anyhow::ensure!(
                    st.success(),
                    "docker cp from `{n}` failed: is the container running and the path right?"
                );
            }
            Target::Lxc(n) => {
                // lxc creates <local>/<basename>; pull into a holder and move the contents up.
                let holder = tempfile::tempdir_in(local)?;
                let st = Command::new("lxc")
                    .args(["file", "pull", "-r"])
                    .arg(format!("{n}{r}"))
                    .arg(holder.path())
                    .status()
                    .context("running lxc file pull")?;
                anyhow::ensure!(
                    st.success(),
                    "lxc file pull from `{n}` failed: is the container running and the path right?"
                );
                let base = remote.file_name().context("remote path has no name")?;
                let inner = holder.path().join(base);
                for e in std::fs::read_dir(&inner)? {
                    let e = e?;
                    std::fs::rename(e.path(), local.join(e.file_name()))?;
                }
            }
        }
        Ok(())
    }

    /// Copy the contents of `local` into `remote` (which must exist) inside the target.
    pub fn push_dir(&self, local: &Path, remote: &Path) -> Result<()> {
        let r = remote.to_string_lossy();
        match self {
            Target::Host => bail!("push_dir is only for containers"),
            Target::Docker(n) => {
                let st = Command::new("docker")
                    .arg("cp")
                    .arg(local.join("."))
                    .arg(format!("{n}:{r}"))
                    .status()
                    .context("running docker cp")?;
                anyhow::ensure!(st.success(), "docker cp into `{n}` failed");
            }
            Target::Lxc(n) => {
                for e in std::fs::read_dir(local)? {
                    let e = e?;
                    let st = Command::new("lxc")
                        .args(["file", "push", "-r", "-p"])
                        .arg(e.path())
                        .arg(format!("{n}{r}/"))
                        .status()
                        .context("running lxc file push")?;
                    anyhow::ensure!(st.success(), "lxc file push into `{n}` failed");
                }
            }
        }
        Ok(())
    }

    /// A fresh scratch directory name inside the target, for dumps (unique per call, so two
    /// backups at once never share one).
    pub fn scratch_name() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        PathBuf::from(format!(
            "/tmp/bb-stage-{}-{nanos}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }
}

/// Quote a string for `sh`.
pub fn shq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_targets() {
        assert_eq!(Target::parse("").unwrap(), Target::Host);
        assert_eq!(Target::parse("lxc:vw").unwrap(), Target::Lxc("vw".into()));
        assert_eq!(
            Target::parse("docker:forgejo-1").unwrap(),
            Target::Docker("forgejo-1".into())
        );
        assert!(Target::parse("lxc:bad name").is_err());
        assert!(Target::parse("ssh:box").is_err());
    }
}

/// The last few lines a failed command wrote to stderr, as ": <text>" (or nothing).
pub fn tail_of(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = &lines[lines.len().saturating_sub(8)..];
    if tail.is_empty() {
        String::new()
    } else {
        format!(": {}", tail.join(" / "))
    }
}
