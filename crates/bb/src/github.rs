//! GitHub: keep a mirror of every repository of one account (or organisation) on this
//! machine, then back the mirrors up like any other item.
//!
//! The item's folder holds `account`, an optional `token` (readable only by bb's user), and
//! `mirrors/<owner>/<repo>.git` (bare repositories with every branch and tag, full history).
//! Without a token, the GitHub CLI's login on this machine is used if there is one; otherwise
//! only public repositories are seen. Repositories deleted on GitHub stay in the mirror (and
//! so in the backup) until you remove them by hand: a backup shouldn't lose them for you.
//!
//! The token never appears on a command line: curl reads it from stdin, git from its
//! environment.

use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const PLUGIN: &str = "github";

/// Where an item's account, token and mirrors live.
pub fn dir(home: &crate::home::Home, item: &str) -> PathBuf {
    home.0.join("github").join(item)
}

/// What the page may know about a GitHub item: the account and whether a token is stored.
pub fn info(home: &crate::home::Home, it: &crate::home::ItemCfg) -> Option<serde_json::Value> {
    if it.plugin != PLUGIN {
        return None;
    }
    let d = dir(home, &it.name);
    let account = std::fs::read_to_string(d.join("account")).unwrap_or_default();
    Some(serde_json::json!({ "account": account.trim(), "token": d.join("token").exists() }))
}

/// Check an account name the way GitHub does (letters, digits, single hyphens).
pub fn check_account(a: &str) -> Result<()> {
    ensure!(
        !a.is_empty()
            && a.len() <= 39
            && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !a.starts_with('-'),
        "`{a}` isn't a GitHub account name (letters, digits and hyphens)"
    );
    Ok(())
}

/// Save the account and token for an item (an empty token removes it).
pub fn configure(dir: &Path, account: Option<&str>, token: Option<&str>) -> Result<()> {
    std::fs::create_dir_all(dir.join("mirrors"))?;
    if let Some(a) = account {
        let a = a.trim().trim_start_matches('@');
        check_account(a)?;
        std::fs::write(dir.join("account"), a)?;
    }
    if let Some(t) = token.map(str::trim) {
        let p = dir.join("token");
        if t.is_empty() {
            let _ = std::fs::remove_file(&p);
        } else {
            ensure!(
                t.chars().all(|c| c.is_ascii_graphic()),
                "that doesn't look like a GitHub token"
            );
            crate::home::write_private(&p, t)?;
        }
    }
    Ok(())
}

fn api_base() -> String {
    // Tests point this at a stand-in; release builds always talk to GitHub.
    if cfg!(debug_assertions) {
        if let Ok(u) = std::env::var("BB_GITHUB_API") {
            return u.trim_end_matches('/').to_string();
        }
    }
    "https://api.github.com".into()
}

fn token(dir: &Path) -> Option<String> {
    if let Some(t) = std::fs::read_to_string(dir.join("token"))
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
    {
        return Some(t);
    }
    if std::env::var_os("BB_GITHUB_NO_GH").is_some() {
        return None;
    }
    let out = Command::new("gh")
        .args(["auth", "token"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let t = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !t.is_empty()).then_some(t)
}

/// GET one API page. Returns (status, body).
fn get(url: &str, token: Option<&str>) -> Result<(u16, Vec<u8>)> {
    let mut child = Command::new("curl")
        .args(["-sS", "--max-time", "60", "-K", "-", "-w", "\n%{http_code}"])
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("couldn't run curl (is it installed?)")?;
    {
        use std::io::Write;
        let mut cfg = String::from(
            "header = \"Accept: application/vnd.github+json\"\nheader = \"User-Agent: buddybackup\"\n",
        );
        if let Some(t) = token {
            cfg.push_str(&format!("header = \"Authorization: Bearer {t}\"\n"));
        }
        child.stdin.take().unwrap().write_all(cfg.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        "couldn't reach GitHub: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    // The status code is the last line (curl's -w).
    let body = out.stdout;
    let cut = body.iter().rposition(|&b| b == b'\n').unwrap_or(0);
    let code: u16 = String::from_utf8_lossy(&body[cut..])
        .trim()
        .parse()
        .unwrap_or(0);
    Ok((code, body[..cut].to_vec()))
}

fn get_json<T: serde::de::DeserializeOwned>(url: &str, token: Option<&str>) -> Result<T> {
    let (code, body) = get(url, token)?;
    match code {
        200 => Ok(serde_json::from_slice(&body).context("GitHub sent something unexpected")?),
        401 => bail!("GitHub refused the token: it may have expired or been revoked. Put in a new one in the item's details"),
        403 | 429 => bail!("GitHub is limiting requests right now (too many without a token, or the token lacks access); it will be tried again later"),
        404 => bail!("GitHub doesn't know that account, or the token can't see it"),
        c => bail!("GitHub answered with an error ({c})"),
    }
}

#[derive(Deserialize)]
struct Account {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize, serde::Serialize)]
pub struct Repo {
    pub full_name: String,
    pub clone_url: String,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub default_branch: Option<String>,
}

/// Every repository of the account that the token (if any) can see.
pub fn list(account: &str, token: Option<&str>) -> Result<Vec<Repo>> {
    let api = api_base();
    let who: Account = get_json(&format!("{api}/users/{account}"), token)?;
    let mine = match token {
        Some(t) => get_json::<Account>(&format!("{api}/user"), Some(t))
            .map(|me| me.login.eq_ignore_ascii_case(account))
            .unwrap_or(false),
        None => false,
    };
    let base = if mine {
        // Includes private repositories.
        format!("{api}/user/repos?affiliation=owner")
    } else if who.kind == "Organization" {
        format!("{api}/orgs/{account}/repos?type=all")
    } else {
        format!("{api}/users/{account}/repos?type=owner")
    };
    let mut out = vec![];
    for page in 1..=100 {
        let v: Vec<Repo> = get_json(&format!("{base}&per_page=100&page={page}"), token)?;
        let n = v.len();
        out.extend(v);
        if n < 100 {
            break;
        }
    }
    Ok(out)
}

fn git(dir: &Path, token: Option<&str>, args: &[&str]) -> Result<()> {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir).args(args);
    c.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_HTTP_LOW_SPEED_LIMIT", "1000")
        .env("GIT_HTTP_LOW_SPEED_TIME", "120")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(t) = token {
        use base64::Engine;
        let basic = base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{t}"));
        c.env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "http.https://github.com/.extraheader")
            .env(
                "GIT_CONFIG_VALUE_0",
                format!("AUTHORIZATION: basic {basic}"),
            );
    }
    let out = c.output().context("couldn't run git (is it installed?)")?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

/// Bring every mirror up to date. Fails (so the last good backup is kept) if GitHub can't be
/// listed or any repository can't be fetched.
pub fn sync(dir: &Path) -> Result<String> {
    let account = std::fs::read_to_string(dir.join("account"))
        .context("this GitHub item has no account set")?;
    let account = account.trim();
    check_account(account)?;
    let tok = token(dir);
    let repos = list(account, tok.as_deref())?;
    let mirrors = dir.join("mirrors");
    std::fs::create_dir_all(&mirrors)?;
    let mut failed = vec![];
    for r in &repos {
        ensure!(
            !r.full_name.contains("..")
                && r.full_name.split('/').count() == 2
                && r.full_name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c)),
            "GitHub sent an odd repository name `{}`",
            r.full_name
        );
        let p = mirrors.join(format!("{}.git", r.full_name));
        let fetch = || -> Result<()> {
            if !p.join("HEAD").exists() {
                std::fs::create_dir_all(&p)?;
                git(&p, None, &["init", "--bare", "-q"])?;
            }
            // Branches and tags only: GitHub's pull-request refs would double the size.
            git(
                &p,
                tok.as_deref(),
                &[
                    "fetch",
                    "--prune",
                    "--quiet",
                    &r.clone_url,
                    "+refs/heads/*:refs/heads/*",
                    "+refs/tags/*:refs/tags/*",
                ],
            )?;
            if let Some(b) = &r.default_branch {
                let _ = git(
                    &p,
                    None,
                    &["symbolic-ref", "HEAD", &format!("refs/heads/{b}")],
                );
            }
            let _ = git(&p, None, &["gc", "--auto", "--quiet"]);
            Ok(())
        };
        if let Err(e) = fetch() {
            failed.push(format!("{}: {e:#}", r.full_name));
        }
    }
    ensure!(
        failed.is_empty(),
        "couldn't copy {} of {} repositories from GitHub: {}",
        failed.len(),
        repos.len(),
        failed.join("; ")
    );
    std::fs::write(
        dir.join("repos.json"),
        serde_json::to_string_pretty(&repos)?,
    )?;
    let private = repos.iter().filter(|r| r.private).count();
    Ok(format!(
        "{} repositories from GitHub ({} private){}",
        repos.len(),
        private,
        if tok.is_none() {
            "; without a token only public ones are seen"
        } else {
            ""
        }
    ))
}
