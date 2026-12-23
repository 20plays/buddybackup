//! Scheduling and health. Backups run on an interval *with catch-up*: what matters is how
//! long since the last success, not a clock time, so a laptop that was asleep or off simply
//! runs as soon as it is back. Watched items back up shortly after their files stop changing.
//! Everything an owner should look at is collected as "needs attention".

use crate::home::{self, Home, ItemCfg};
use bb_core::ops::BackupSummary;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Run {
    pub last_ok: Option<u64>,
    pub last_try: Option<u64>,
    pub last_err: Option<String>,
    pub fails: u32,
    pub outcome: Option<String>,
    pub last_verified: Option<u64>,
    /// Things to tell the owner once (skipped files ...), until they decide.
    pub notes: Vec<String>,
    pub held: Option<String>,
    /// Watch bookkeeping: the last fingerprint seen, when it changed, and the one backed up.
    pub watch_fp: Option<String>,
    pub watch_changed_at: u64,
    pub backed_fp: Option<String>,
    /// An alert went out that this item is failing (so the next one says it's fixed, once).
    #[serde(default)]
    pub alerted: bool,
    /// The first good backup (the first automatic test restore comes shortly after it).
    #[serde(default)]
    pub first_ok: Option<u64>,
    /// The last automatic test restore that was tried, and what was wrong with the backup if
    /// it failed (not: the server being out of reach).
    #[serde(default)]
    pub verify_try: Option<u64>,
    #[serde(default)]
    pub verify_err: Option<String>,
}

/// What, if anything, to tell the owner after a backup: (title, message, urgent).
pub fn alert_for(
    item: &str,
    machine: &str,
    before: &Run,
    after: &Run,
) -> Option<(String, String, bool)> {
    if after.fails >= 2 && !after.alerted {
        return Some((
            format!("Backup of {item} is failing"),
            format!(
                "{item} on {machine} has failed {} times in a row: {}",
                after.fails,
                after.last_err.clone().unwrap_or_default()
            ),
            true,
        ));
    }
    if after.fails == 0 && before.alerted {
        return Some((
            format!("{item} is backing up again"),
            format!("{item} on {machine} backed up fine again."),
            false,
        ));
    }
    if after.held.is_some() && before.held.is_none() {
        return Some((
            format!("{item} is paused"),
            format!(
                "{item} on {machine} is waiting for you: {}. Open Buddybackup to let it go ahead.",
                after.held.clone().unwrap_or_default()
            ),
            true,
        ));
    }
    None
}

fn path(home: &Home) -> std::path::PathBuf {
    home.0.join("sched.json")
}

pub fn load(home: &Home) -> HashMap<String, Run> {
    std::fs::read(path(home))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Change one item's record under the install lock (the scheduler and requests from the
/// controller both write here).
pub fn update(home: &Home, item: &str, f: impl FnOnce(&mut Run)) {
    let r = home.locked(|| {
        let mut m = load(home);
        f(m.entry(item.to_string()).or_default());
        home::write_private(&path(home), &serde_json::to_string_pretty(&m)?)
    });
    if let Err(e) = r {
        eprintln!("couldn't save the backup schedule state: {e:#}");
    }
}

/// How often an item that asked to be watched is backed up when watching can't see its
/// changes (an app in another container, a database dump): hourly instead.
pub const UNWATCHABLE_EVERY: u64 = 3600;

pub fn record_backup(home: &Home, item: &str, r: &anyhow::Result<BackupSummary>) {
    let now = home::now();
    let mut alert = None;
    update(home, item, |run| {
        let before = run.clone();
        run.last_try = Some(now);
        match r {
            Ok(s) => {
                run.last_ok = Some(now);
                run.first_ok.get_or_insert(now);
                run.last_err = None;
                run.fails = 0;
                run.outcome = Some(s.outcome.as_str().to_string());
                run.held = s.held.clone();
                for n in &s.notes {
                    if !run.notes.contains(n) {
                        run.notes.push(n.clone());
                    }
                }
            }
            Err(e) => {
                run.fails += 1;
                run.last_err = Some(format!("{e:#}"));
            }
        }
        alert = alert_for(item, &crate::alerts::machine(), &before, run);
        if run.fails >= 2 {
            run.alerted = true;
        } else if run.fails == 0 {
            run.alerted = false;
        }
    });
    if let Some((title, body, urgent)) = alert {
        crate::alerts::notify(home, &title, &body, urgent);
    }
}

pub fn record_verify(home: &Home, item: &str) {
    let now = home::now();
    update(home, item, |r| {
        r.last_verified = Some(now);
        r.verify_try = Some(now);
        r.verify_err = None;
    });
}

fn env_secs(k: &str, default: u64) -> u64 {
    std::env::var(k)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

/// Whether to try a test restore by itself now: soon after the first backup, then weekly
/// (monthly for very big ones). A backup nobody ever restored is only a hope.
pub fn verify_due(it: &ItemCfg, r: &Run, size: Option<u64>, now: u64) -> bool {
    if it.await_restore || it.is_stopped() || r.held.is_some() || r.fails > 0 {
        return false;
    }
    let Some(first) = r.first_ok.or(r.last_ok) else {
        return false;
    };
    let week = env_secs("BB_VERIFY_SECS", 7 * 86400);
    let every = if size.is_some_and(|s| s > 10_000_000_000) {
        week * 4
    } else {
        week
    };
    let wait = env_secs("BB_VERIFY_FIRST", 300);
    match (r.last_verified, r.verify_try) {
        // It didn't work out last time: again in an hour (at most the usual interval).
        (v, Some(t)) if v != Some(t) => now.saturating_sub(t) >= every.min(3600),
        (Some(v), _) => now.saturating_sub(v) >= every,
        (None, _) => now.saturating_sub(first) >= wait,
    }
}

/// An automatic test restore didn't work. Out of reach is not a verdict on the backup.
pub fn record_verify_failed(home: &Home, item: &str, err: &str) {
    let now = home::now();
    let unreachable = [
        "reach",
        "answer",
        "unreachable",
        "timed out",
        "stalled",
        "connection",
    ]
    .iter()
    .any(|w| err.contains(w));
    let mut news = false;
    update(home, item, |r| {
        r.verify_try = Some(now);
        if !unreachable {
            news = r.verify_err.is_none();
            r.verify_err = Some(err.to_string());
        }
    });
    if news {
        crate::alerts::notify(
            home,
            &format!("The backup of {item} failed its test"),
            &format!(
                "A test restore of {item} on {} didn't work: {err}. Open Buddybackup and back it up again.",
                crate::alerts::machine()
            ),
            true,
        );
    }
}

pub fn clear_notes(home: &Home, item: &str) {
    update(home, item, |r| r.notes.clear());
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemHealth {
    pub name: String,
    /// "ok", "never", "failing", "overdue", "held" or "waiting" (for its files to be restored).
    pub status: String,
    pub every_secs: Option<u64>,
    pub last_ok_age: Option<u64>,
    pub last_verified_age: Option<u64>,
    pub last_err: Option<String>,
    pub held: Option<String>,
    pub notes: Vec<String>,
    /// The last test restore failed, and why.
    #[serde(default)]
    pub verify_err: Option<String>,
}

pub fn health(home: &Home, items: &[ItemCfg]) -> Vec<ItemHealth> {
    let runs = load(home);
    let now = home::now();
    items
        .iter()
        .map(|it| {
            let r = runs.get(&it.name).cloned().unwrap_or_default();
            let age = r.last_ok.map(|t| now.saturating_sub(t));
            let status = if it.await_restore {
                "waiting"
            } else if r.held.is_some() {
                "held"
            } else if r.fails > 0 {
                "failing"
            } else if r.last_ok.is_none() {
                "never"
            } else if it.every_secs.is_some_and(|e| age.unwrap_or(0) > e * 2 + 60) {
                "overdue"
            } else {
                "ok"
            };
            ItemHealth {
                name: it.name.clone(),
                status: status.into(),
                every_secs: it.every_secs,
                last_ok_age: age,
                last_verified_age: r.last_verified.map(|t| now.saturating_sub(t)),
                last_err: r.last_err,
                held: r.held,
                notes: r.notes,
                verify_err: r.verify_err,
            }
        })
        .collect()
}

/// The "needs attention" list: everything that wants a human decision.
pub fn attention(h: &[ItemHealth]) -> Vec<String> {
    let mut out = vec![];
    for i in h {
        match i.status.as_str() {
            "held" => out.push(format!("`{}` is paused: {}. If that's expected, let it go ahead (`bb ctl files <agent> {} confirm`)", i.name, i.held.clone().unwrap_or_default(), i.name)),
            "waiting" => out.push(format!("`{}` has a backup from an earlier computer. Get your files back, then it's protected again (until then the old backup is kept as it is)", i.name)),
            "failing" => out.push(format!("`{}` backup is failing: {}", i.name, i.last_err.clone().unwrap_or_default())),
            "overdue" => out.push(format!("`{}` is overdue: last good backup {}", i.name, crate::ago(i.last_ok_age.unwrap_or(0)))),
            _ => {}
        }
        if let Some(e) = &i.verify_err {
            out.push(format!("`{}`: the test restore failed: {e}", i.name));
        }
        for n in &i.notes {
            out.push(format!("`{}`: {n}", i.name));
        }
    }
    out
}

/// The interval an item actually runs on: its own, or hourly when it wants change-watching
/// that can't work for it.
pub fn effective_every(it: &ItemCfg, watchable: bool) -> Option<u64> {
    if it.watch && !watchable {
        return Some(
            it.every_secs
                .map_or(UNWATCHABLE_EVERY, |e| e.min(UNWATCHABLE_EVERY)),
        );
    }
    it.every_secs
}

/// Whether an item is due for a scheduled run now.
pub fn due(it: &ItemCfg, r: &Run, now: u64, watchable: bool) -> bool {
    let Some(every) = effective_every(it, watchable) else {
        return false;
    };
    if r.held.is_some() || it.await_restore {
        return false; // waiting for the owner; don't pile up runs
    }
    // After a failure wait a while (at most the interval, at most 5 minutes) before retrying.
    if r.fails > 0 {
        let wait = (60u64 << r.fails.min(4)).min(300).min(every.max(60));
        return now.saturating_sub(r.last_try.unwrap_or(0)) >= wait;
    }
    r.last_ok.is_none_or(|t| now.saturating_sub(t) >= every)
}

/// Debounced watch: true once the files have changed and then stayed quiet for `quiet` seconds.
pub fn watch_ready(r: &mut Run, fp: &str, now: u64, quiet: u64) -> bool {
    if r.watch_fp.as_deref() != Some(fp) {
        r.watch_fp = Some(fp.to_string());
        r.watch_changed_at = now;
        return false;
    }
    r.backed_fp.as_deref() != Some(fp) && now.saturating_sub(r.watch_changed_at) >= quiet
}

#[cfg(test)]
mod tests {
    use super::*;
    fn it(every: Option<u64>) -> ItemCfg {
        let mut i = ItemCfg::new("a", "p");
        i.every_secs = every;
        i
    }
    fn due_(it: &ItemCfg, r: &Run, now: u64) -> bool {
        due(it, r, now, true)
    }
    #[test]
    fn unwatchable_items_fall_back_to_hourly() {
        let mut i = it(Some(86400));
        i.watch = true;
        let r = Run {
            last_ok: Some(0),
            ..Default::default()
        };
        assert!(!due(&i, &r, 3599, false));
        assert!(due(&i, &r, 3600, false));
        assert!(!due(&i, &r, 3600, true)); // watchable: the daily safety net only
    }
    #[test]
    fn catches_up_after_being_off() {
        let r = Run {
            last_ok: Some(1000),
            ..Default::default()
        };
        assert!(!due_(&it(Some(3600)), &r, 1000 + 3599));
        assert!(due_(&it(Some(3600)), &r, 1000 + 3600));
        assert!(due_(&it(Some(3600)), &r, 1000 + 86400 * 3)); // woke up days later: runs at once
        assert!(!due_(&it(None), &r, u64::MAX / 2));
        assert!(due_(&it(Some(3600)), &Run::default(), 5)); // never ran
    }
    #[test]
    fn failures_back_off_and_holds_wait() {
        let r = Run {
            last_ok: Some(0),
            last_try: Some(100),
            fails: 1,
            ..Default::default()
        };
        assert!(!due_(&it(Some(3600)), &r, 150));
        assert!(due_(&it(Some(3600)), &r, 100 + 300));
        let h = Run {
            held: Some("x".into()),
            ..Default::default()
        };
        assert!(!due_(&it(Some(60)), &h, 99999));
    }
    #[test]
    fn alerts_once_when_it_starts_failing_and_once_when_fixed() {
        let ok = Run::default();
        let f1 = Run {
            fails: 1,
            ..Default::default()
        };
        let f2 = Run {
            fails: 2,
            last_err: Some("disk full".into()),
            ..Default::default()
        };
        assert!(
            alert_for("vw", "srv", &ok, &f1).is_none(),
            "one failure can be a blip"
        );
        let (t, b, urgent) = alert_for("vw", "srv", &f1, &f2).unwrap();
        assert!(t.contains("failing") && b.contains("disk full") && urgent);
        let f3 = Run {
            fails: 3,
            alerted: true,
            ..Default::default()
        };
        assert!(
            alert_for(
                "vw",
                "srv",
                &f3,
                &Run {
                    fails: 4,
                    alerted: true,
                    ..Default::default()
                }
            )
            .is_none(),
            "not on every retry"
        );
        assert!(alert_for("vw", "srv", &f3, &ok)
            .unwrap()
            .0
            .contains("again"));
        let held = Run {
            held: Some("grew 20x".into()),
            ..Default::default()
        };
        assert!(alert_for("set", "pc", &ok, &held)
            .unwrap()
            .1
            .contains("grew 20x"));
        assert!(alert_for("set", "pc", &held, &held).is_none());
    }
    #[test]
    fn watch_waits_for_quiet() {
        let mut r = Run::default();
        assert!(!watch_ready(&mut r, "a", 100, 20)); // first sight
        assert!(!watch_ready(&mut r, "a", 110, 20));
        assert!(!watch_ready(&mut r, "b", 115, 20)); // changed again: restart the clock
        assert!(!watch_ready(&mut r, "b", 130, 20));
        assert!(watch_ready(&mut r, "b", 136, 20));
        r.backed_fp = Some("b".into());
        assert!(!watch_ready(&mut r, "b", 999, 20));
    }
}
