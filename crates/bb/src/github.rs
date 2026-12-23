//! GitHub: keep a mirror of every repository of one account (or organisation) on this
//! machine, then back the mirrors up like any other item.
//!
//! The item's folder holds `account`, an optional `token` (readable only by bb's user), an
//! optional `pick` (the repositories the owner chose; without it, all of them), and
//! `mirrors/<owner>/<repo>.git` (bare repositories with every branch and tag, full history).
//! The mirror of a repository the owner un-picks is deleted, unless GitHub won't hand it over
//! again: that one moves to `unpicked/`, which isn't backed up.
//! A repository GitHub has blocked (a DMCA takedown, say) or removed is left out of that run;
//! the rest are backed up, and an earlier mirror of it stays.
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
    Some(serde_json::json!({
        "account": account.trim(),
        "token": d.join("token").exists(),
        "repos": picked(&d).ok().flatten(),
        "blocked": blocked(&d),
    }))
}

/// The repositories the owner chose (`None`: every one, new ones included).
pub fn picked(dir: &Path) -> Result<Option<Vec<String>>> {
    match std::fs::read(dir.join("pick")) {
        Ok(b) => Ok(Some(serde_json::from_slice(&b).context(
            "the list of chosen repositories is damaged; choose them again in the item's details",
        )?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("reading the list of chosen repositories"),
    }
}

/// Repositories left out of the last run because GitHub wouldn't hand them over.
fn blocked(dir: &Path) -> Vec<String> {
    std::fs::read(dir.join("blocked.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn check_repo_name(n: &str) -> Result<()> {
    ensure!(
        !n.contains("..")
            && n.split('/').count() == 2
            && n.split('/').all(|p| !p.is_empty() && p != ".")
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c)),
        "`{n}` isn't a repository name (owner/name)"
    );
    Ok(())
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

/// Save the account, token and chosen repositories for an item. An empty token removes it;
/// an empty list of repositories means all of them.
pub fn configure(
    dir: &Path,
    account: Option<&str>,
    token: Option<&str>,
    repos: Option<&[String]>,
) -> Result<()> {
    std::fs::create_dir_all(dir.join("mirrors"))?;
    for r in repos.unwrap_or_default() {
        check_repo_name(r)?;
    }
    if let Some(a) = account {
        let a = a.trim().trim_start_matches('@');
        check_account(a)?;
        let old = std::fs::read_to_string(dir.join("account")).unwrap_or_default();
        if !old.is_empty() && !old.trim().eq_ignore_ascii_case(a) {
            // The choice was made among another account's repositories.
            let _ = std::fs::remove_file(dir.join("pick"));
        }
        std::fs::write(dir.join("account"), a)?;
    }
    if let Some(r) = repos {
        if r.is_empty() {
            let _ = std::fs::remove_file(dir.join("pick"));
        } else {
            std::fs::write(dir.join("pick"), serde_json::to_vec_pretty(r)?)?;
        }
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

/// What the picker shows: every repository of the account, as `(name, private)`. Uses the
/// typed token, else the one saved for the item, else the GitHub CLI's login.
pub fn choices(
    dir: Option<&Path>,
    account: Option<&str>,
    typed: Option<&str>,
) -> Result<Vec<(String, bool)>> {
    let account = match account.map(|a| a.trim().trim_start_matches('@')) {
        Some(a) if !a.is_empty() => a.to_string(),
        _ => dir
            .and_then(|d| std::fs::read_to_string(d.join("account")).ok())
            .map(|a| a.trim().to_string())
            .context("which GitHub account?")?,
    };
    check_account(&account)?;
    let tok = match typed.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => {
            ensure!(
                t.chars().all(|c| c.is_ascii_graphic()),
                "that doesn't look like a GitHub token"
            );
            Some(t.to_string())
        }
        None => token(dir.unwrap_or(Path::new("/nonexistent"))),
    };
    let mut out: Vec<_> = list(&account, tok.as_deref())?
        .into_iter()
        .map(|r| (r.full_name, r.private))
        .collect();
    out.sort_by_key(|r| r.0.to_lowercase());
    Ok(out)
}

/// Whether a failed fetch is GitHub refusing this one repository for good (blocked or gone),
/// as opposed to a problem that should fail the run: network, token, rate limit.
fn unavailable(full_name: &str, token: Option<&str>, git_said: &str) -> bool {
    let said = git_said.to_lowercase();
    if [
        "dmca takedown",
        "returned error: 451",
        "access to this repository has been disabled",
        "repository unavailable due to",
    ]
    .iter()
    .any(|m| said.contains(m))
    {
        return true;
    }
    match get(&format!("{}/repos/{full_name}", api_base()), token) {
        Ok((451 | 404, _)) => true,
        Ok((403, body)) => String::from_utf8_lossy(&body)
            .to_lowercase()
            .contains("repository access blocked"),
        _ => false,
    }
}

/// Bring every chosen mirror up to date. Repositories GitHub has blocked or removed are left
/// out. Any other failure fails the run, so the last good backup is kept. Returns what the owner
/// should hear once.
pub fn sync(dir: &Path) -> Result<Vec<String>> {
    let account = std::fs::read_to_string(dir.join("account"))
        .context("this GitHub item has no account set")?;
    let account = account.trim();
    check_account(account)?;
    let tok = token(dir);
    let mut repos = list(account, tok.as_deref())?;
    for r in &repos {
        check_repo_name(&r.full_name)
            .with_context(|| format!("GitHub sent an odd repository name `{}`", r.full_name))?;
    }
    let pick = picked(dir)?;
    let chosen = |name: &str| {
        pick.as_ref()
            .is_none_or(|p| p.iter().any(|n| n.eq_ignore_ascii_case(name)))
    };
    let mirrors = dir.join("mirrors");
    std::fs::create_dir_all(&mirrors)?;
    // Un-picked mirrors go: they can be copied again. One GitHub refused last time can't be, so
    // it is set aside instead, and comes back if picked again.
    let refused = blocked(dir);
    for r in &repos {
        let name = format!("{}.git", r.full_name);
        let (here, aside) = (mirrors.join(&name), dir.join("unpicked").join(&name));
        let (from, to) = if chosen(&r.full_name) {
            (aside, here)
        } else if refused.contains(&r.full_name) {
            (here, aside)
        } else {
            if here.exists() {
                std::fs::remove_dir_all(here)?;
            }
            continue;
        };
        if from.exists() && !to.exists() {
            std::fs::create_dir_all(to.parent().unwrap())?;
            std::fs::rename(from, to)?;
        }
    }
    repos.retain(|r| chosen(&r.full_name));

    let (mut failed, mut left_out, mut copied) = (vec![], vec![], vec![]);
    for r in repos {
        let p = mirrors.join(format!("{}.git", r.full_name));
        let new = !p.join("HEAD").exists();
        let fetch = || -> Result<()> {
            if new {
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
        match fetch() {
            Ok(()) => copied.push(r),
            Err(e) => {
                let said = format!("{e:#}");
                if new {
                    let _ = std::fs::remove_dir_all(&p); // nothing in it worth keeping
                }
                if unavailable(&r.full_name, tok.as_deref(), &said) {
                    left_out.push(r.full_name);
                } else {
                    failed.push(format!("{}: {said}", r.full_name));
                }
            }
        }
    }
    ensure!(
        failed.is_empty(),
        "couldn't copy {} of {} repositories from GitHub: {}",
        failed.len(),
        failed.len() + copied.len() + left_out.len(),
        failed.join("; ")
    );
    let have_mirror = std::fs::read_dir(&mirrors)?
        .flatten()
        .any(|owner| std::fs::read_dir(owner.path()).is_ok_and(|mut d| d.next().is_some()));
    ensure!(
        have_mirror || (left_out.is_empty() && pick.is_none()),
        "there is nothing to back up: {}",
        if left_out.is_empty() {
            "none of the chosen repositories are on this account any more".to_string()
        } else {
            format!("GitHub won't hand over {}", left_out.join(", "))
        }
    );
    std::fs::write(
        dir.join("repos.json"),
        serde_json::to_string_pretty(&copied)?,
    )?;
    let known = blocked(dir);
    let news: Vec<&str> = left_out
        .iter()
        .filter(|n| !known.contains(n))
        .map(String::as_str)
        .collect();
    let notes = if news.is_empty() {
        vec![]
    } else {
        vec![format!(
            "left out {}, which GitHub has blocked or removed; the other repositories are backed up",
            news.join(", ")
        )]
    };
    std::fs::write(dir.join("blocked.json"), serde_json::to_vec(&left_out)?)?;
    Ok(notes)
}
