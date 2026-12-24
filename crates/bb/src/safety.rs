//! "Am I safe?", answered in one place for the app and the command line.
//!
//! The rule behind every sentence here: say only what was checked. A backup that exists only on
//! the owner's own server is not "safe", a copy at a friend counts once the friend has proved it,
//! and when something can't be reached the answer is "can't check", never the last good news.

use serde::Serialize;
use serde_json::Value;

const DAY: u64 = 86400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// Backed up, at friends, checked.
    Ok,
    /// On its way; nothing to do.
    Working,
    /// Backed up, but not in enough places yet.
    Partial,
    /// Needs a look.
    Warn,
    /// Not backed up, or a check failed.
    Bad,
}

#[derive(Debug, Clone, Serialize)]
pub struct ItemSafety {
    pub machine: String,
    pub name: String,
    pub plugin: String,
    pub level: Level,
    /// One line: what is so, and since when.
    pub line: String,
    /// What to press, if anything: restore, confirm-held, use-here, backup, verify, invite.
    pub action: Option<&'static str>,
    pub last_backup: Option<u64>,
    pub last_test: Option<u64>,
    pub on_server: bool,
    pub friends: Vec<Holder>,
    pub friends_wanted: u64,
    pub size: Option<u64>,
    /// Only wrong in that the server couldn't be asked.
    #[serde(skip)]
    unchecked: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Holder {
    pub name: String,
    /// Seconds since they last proved the copy is intact (none: they say they have it).
    pub proven_age: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Problem {
    pub level: Level,
    pub title: String,
    pub why: String,
    pub action: Option<&'static str>,
    pub machine: Option<String>,
    pub item: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Safety {
    pub level: Level,
    pub title: String,
    pub detail: String,
    pub items: Vec<ItemSafety>,
    pub problems: Vec<Problem>,
}

pub fn ago(s: u64) -> String {
    match s {
        0..=89 => "just now".into(),
        90..=5399 => format!("{} minutes ago", (s + 30) / 60),
        5400..=129_599 => match (s + 1800) / 3600 {
            1 => "1 hour ago".into(),
            h => format!("{h} hours ago"),
        },
        _ => format!("{} days ago", (s + DAY / 2) / DAY),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn arr<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map_or(&[], |a| a.as_slice())
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// Look at everything the overview gathered. `now` is Unix time.
pub fn judge(machines: &[Value], server: Option<&str>, now: u64) -> Safety {
    let srv = machines
        .iter()
        .find(|m| server.is_some_and(|s| m["name"] == s));
    let node = srv.map(|m| &m["node"]).filter(|n| n.is_object());
    let peers: &[Value] = node.map_or(&[], |n| arr(n, "peers"));
    let mut items = vec![];
    let mut problems: Vec<Problem> = vec![];

    // Not asked yet (the app just started) is neither good nor bad news.
    let unknown = machines
        .iter()
        .any(|m| m["checking"] == true && m["checked_secs"].is_null());
    if let (Some(name), None, false) = (
        server,
        node,
        srv.is_some_and(|m| m["checking"] == true && m["error"].is_null()),
    ) {
        let e = srv
            .and_then(|m| m["error"].as_str().or(m["node_error"].as_str()))
            .unwrap_or("no answer");
        problems.push(Problem {
            level: Level::Warn,
            title: format!("Can't reach your server ({name})"),
            why: if e.contains("doesn't know this machine") || e.contains("not enrolled") {
                "It no longer lets this computer in. Get back in with your 24 words or a code from another of your devices.".into()
            } else {
                "Backups wait until it's back and nothing can be checked meanwhile. Is it on and connected to the internet?".into()
            },
            action: Some("retry"),
            machine: Some(name.into()),
            item: None,
        });
    }

    for m in machines {
        let mname = m["name"].as_str().unwrap_or("").to_string();
        let st = &m["agent"]["Status"];
        if !st.is_object() {
            continue;
        }
        let running = st["running"].as_str();
        let waiting = names(&st["waiting"]);
        let server_error = st["server_error"].as_str();
        for i in arr(st, "items") {
            if i["stopped"] == true {
                continue;
            }
            let name = i["name"].as_str().unwrap_or("").to_string();
            let h = arr(st, "health")
                .iter()
                .find(|h| h["name"] == name.as_str())
                .cloned()
                .unwrap_or(Value::Null);
            let cov =
                node.and_then(|n| arr(n, "items").iter().find(|c| c["name"] == name.as_str()));
            items.push(judge_item(
                &mname,
                &name,
                i,
                &h,
                cov,
                peers.len(),
                running == Some(&name),
                &st["progress"],
                waiting.contains(&name).then_some(running).flatten(),
                node.map_or(&Value::Null, |n| &n["sending"]),
                server_error,
                now,
            ));
        }
    }

    // One cause, one problem: with the server out of reach, every backup "can't be checked".
    let server_down = !problems.is_empty();
    for i in &items {
        if i.level >= Level::Warn && !(server_down && i.unchecked) {
            problems.push(Problem {
                level: i.level,
                title: format!("{} on {}", i.name, i.machine),
                why: i.line.clone(),
                action: i.action,
                machine: Some(i.machine.clone()),
                item: Some(i.name.clone()),
            });
        }
    }
    // A friend being off for a while is normal life; days are not.
    for p in peers {
        let age = p["last_seen"].as_u64().map(|t| now.saturating_sub(t));
        if p["reachable"] == false && p["connecting"] != true && age.is_some_and(|a| a > 3 * DAY) {
            let n = p["name"].as_str().unwrap_or("A friend");
            problems.push(Problem {
                level: Level::Partial,
                title: format!("{n}'s server has been off since {}", ago(age.unwrap())),
                why: format!("The copies {n} keeps aren't being updated. Ask them whether it's still running."),
                action: None,
                machine: None,
                item: None,
            });
        }
    }
    problems.sort_by_key(|p| std::cmp::Reverse(p.level));

    let worst = items
        .iter()
        .map(|i| i.level)
        .chain(problems.iter().map(|p| p.level))
        .max();
    let count = |l: Level| items.iter().filter(|i| i.level == l).count();
    let all = plural(items.len(), "thing", "things");
    let (level, title, detail) = if items.is_empty() {
        match worst {
            Some(l) if l >= Level::Warn => (l, problems[0].title.clone(), problems[0].why.clone()),
            _ if unknown => (
                Level::Working,
                "Checking your backups".to_string(),
                "Asking your computers and your server.".to_string(),
            ),
            _ => (
                Level::Partial,
                "Nothing is protected yet".to_string(),
                "Choose what you'd hate to lose, and it's backed up from then on.".to_string(),
            ),
        }
    } else {
        match worst.unwrap_or(Level::Ok) {
            l if l < Level::Warn && unknown => (
                Level::Working,
                "Checking your backups".to_string(),
                "Not every computer has answered yet.".to_string(),
            ),
            Level::Bad => {
                let n = problems.iter().filter(|p| p.level == Level::Bad).count();
                (
                    Level::Bad,
                    if n == 1 {
                        format!("{} isn't safe", problems[0].title)
                    } else {
                        format!("{n} things aren't safe")
                    },
                    problems[0].why.clone(),
                )
            }
            Level::Warn => {
                let n = problems.iter().filter(|p| p.level == Level::Warn).count();
                (
                    Level::Warn,
                    if n == 1 && problems[0].item.is_none() {
                        problems[0].title.clone()
                    } else if n == 1 {
                        format!("{} needs you", problems[0].title)
                    } else {
                        format!("{n} things need you")
                    },
                    problems[0].why.clone(),
                )
            }
            _ if peers.is_empty() => (
                Level::Partial,
                "Backed up, but only on your own server".to_string(),
                "If that server is lost too, so are the backups. Invite a friend to keep a copy."
                    .to_string(),
            ),
            _ if count(Level::Partial) > 0 => (
                Level::Partial,
                if items
                    .iter()
                    .any(|i| i.level == Level::Partial && i.friends.is_empty())
                {
                    format!(
                        "{} of {} not at a friend yet",
                        count(Level::Partial),
                        items.len()
                    )
                } else {
                    format!(
                        "{} of {} short of copies at friends",
                        count(Level::Partial),
                        items.len()
                    )
                },
                items
                    .iter()
                    .find(|i| i.level == Level::Partial)
                    .map(|i| i.line.clone())
                    .unwrap_or_default(),
            ),
            _ if count(Level::Working) > 0 => (
                Level::Working,
                format!(
                    "Backing up {}",
                    plural(count(Level::Working), "thing", "things")
                ),
                "The first copies are on their way. You don't have to wait here.".to_string(),
            ),
            l => (l, "Everything is safe".to_string(), {
                let newest = items.iter().filter_map(|i| i.last_backup).min();
                let mut who: Vec<&str> = items
                    .iter()
                    .flat_map(|i| i.friends.iter().map(|f| f.name.as_str()))
                    .collect();
                who.sort();
                who.dedup();
                let test = items
                    .iter()
                    .map(|i| i.last_test)
                    .collect::<Option<Vec<_>>>();
                // Safe, but fewer copies than were asked for, because there are too few friends.
                let wanted = items.iter().map(|i| i.friends_wanted).max().unwrap_or(0);
                let more = if (peers.len() as u64) < wanted {
                    format!(
                        " You asked for {wanted} copies at friends; {} would make that possible.",
                        plural(wanted as usize - peers.len(), "more friend", "more friends")
                    )
                } else {
                    String::new()
                };
                format!(
                    "{all} on your server and at {}. Last backup {}.{}{more}",
                    match who.len() {
                        0 => "friends".to_string(),
                        1 => who[0].to_string(),
                        2 => format!("{} and {}", who[0], who[1]),
                        n => format!("{n} friends"),
                    },
                    newest.map_or("not known".into(), ago),
                    match test.and_then(|t| t.into_iter().max()) {
                        Some(t) => format!(
                            " Every backup passed a test restore; the oldest test was {}.",
                            ago(t)
                        ),
                        None => " Test restores run by themselves soon.".into(),
                    }
                )
            }),
        }
    };
    Safety {
        level,
        title,
        detail,
        items,
        problems,
    }
}

/// "12.0 MB of 77.0 MB (15%)", for something with `done` and `total`.
fn moved(v: &Value) -> Option<String> {
    let (done, total) = (v["done"].as_u64()?, v["total"].as_u64().filter(|t| *t > 0)?);
    Some(format!(
        "{} of {} ({}%)",
        crate::ui::human_size(done),
        crate::ui::human_size(total),
        done.min(total) * 100 / total
    ))
}

#[allow(clippy::too_many_arguments)]
fn judge_item(
    machine: &str,
    name: &str,
    i: &Value,
    h: &Value,
    cov: Option<&Value>,
    friends_in_group: usize,
    running: bool,
    progress: &Value,
    behind: Option<&str>,
    sending: &Value,
    server_error: Option<&str>,
    now: u64,
) -> ItemSafety {
    let on_server = i["copy"]["size"].is_u64();
    let last_backup = h["last_ok_age"].as_u64().or(i["copy"]["age_secs"].as_u64());
    let last_test = h["last_verified_age"].as_u64();
    let wanted = i["node"]["wanted"].as_u64().unwrap_or(0);
    let holders = cov.map(|c| &c["holders"]).unwrap_or(&i["node"]["holders"]);
    let friends: Vec<Holder> = names(holders)
        .into_iter()
        .map(|n| Holder {
            proven_age: cov
                .and_then(|c| c["proven"][&n].as_u64())
                .map(|t| now.saturating_sub(t)),
            name: n,
        })
        .collect();
    let err = |k: &str| h[k].as_str().unwrap_or("").to_string();
    let since = last_backup.map_or("never".to_string(), ago);
    let status = h["status"].as_str().unwrap_or("");
    // Which friends' copies still count: proved within two weeks, or (a version that can't
    // prove) seen in their list just now.
    let stale = !friends.is_empty()
        && friends
            .iter()
            .all(|f| f.proven_age.is_some_and(|a| a > 14 * DAY));
    let (level, line, action): (Level, String, Option<&'static str>) = if running {
        let line = match moved(progress) {
            Some(m) => format!("Sending it to your server: {m}"),
            None => "Getting it ready to send".into(),
        };
        (Level::Working, line, None)
    } else if status == "waiting" {
        (
            Level::Warn,
            "Its backup from your earlier computer is safe. Get the files back, then it's protected from here".into(),
            Some("restore"),
        )
    } else if status == "held" {
        (
            Level::Warn,
            format!("Paused until you say it's fine: {}", err("held")),
            Some("confirm-held"),
        )
    } else if !err("verify_err").is_empty() {
        (
            Level::Bad,
            format!("The test restore failed: {}", err("verify_err")),
            Some("verify"),
        )
    } else if status == "failing" {
        let l = if last_backup.is_none_or(|a| a > 3 * DAY) {
            Level::Bad
        } else {
            Level::Warn
        };
        (
            l,
            format!(
                "Backups are failing: {}. Last good one: {since}",
                err("last_err")
            ),
            Some("backup"),
        )
    } else if status == "never" && !on_server {
        (Level::Working, "Waiting for its first backup".into(), None)
    } else if status == "overdue" {
        (
            Level::Warn,
            format!("Overdue; last backup {since}"),
            Some("backup"),
        )
    } else if server_error.is_some() {
        (
            Level::Warn,
            format!("Can't check: this computer can't reach your server. Last backup {since}"),
            None,
        )
    } else if !on_server {
        (
            Level::Bad,
            "The server has no copy of it any more".into(),
            Some("backup"),
        )
    } else if i["node"].is_null() {
        (
            Level::Partial,
            format!("Backed up {since}, into a folder on that computer only"),
            None,
        )
    } else if friends.is_empty() {
        let why = if friends_in_group == 0 {
            "no friend keeps a copy yet"
        } else {
            "no friend has this version yet"
        };
        (
            Level::Partial,
            format!("Backed up {since}, but only on your server: {why}"),
            (friends_in_group == 0).then_some("invite"),
        )
    } else if stale {
        (
            Level::Partial,
            format!("Backed up {since}, but no friend has confirmed their copy in two weeks"),
            None,
        )
    } else {
        let who = friends
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        // Too few friends is the owner's choice to make (the verdict mentions it). Enough
        // friends but fewer copies means something isn't getting through.
        let possible = wanted.min(friends_in_group as u64);
        let line = format!("Backed up {since}, on your server and at {who}");
        if (friends.len() as u64) < possible {
            (
                Level::Partial,
                format!(
                    "{line}, but only {} of {possible} friend copies are there so far",
                    friends.len()
                ),
                None,
            )
        } else {
            (Level::Ok, line, None)
        }
    };
    let line_unchecked = server_error.is_some() && line.starts_with("Can't check");
    let fine = !running && level < Level::Warn;
    let line = match (moved(sending), behind) {
        (Some(m), _) if fine && sending["item"] == name => format!(
            "Backed up {since}; sending it to {}: {m}",
            sending["friend"].as_str().unwrap_or("a friend")
        ),
        (_, Some(other)) if fine && other != name => {
            format!("Waiting its turn: {other} is being backed up first")
        }
        _ => line,
    };
    ItemSafety {
        machine: machine.into(),
        name: name.into(),
        plugin: i["plugin"].as_str().unwrap_or("").into(),
        level,
        line,
        action,
        last_backup,
        last_test,
        on_server,
        friends,
        friends_wanted: wanted,
        size: i["copy"]["size"].as_u64(),
        unchecked: line_unchecked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn world(status: &str, holders: Value, proven: Value, peers: Value) -> Vec<Value> {
        vec![
            json!({"name":"srv","node":{"items":[{"name":"kp","holders":holders,"proven":proven}],"peers":peers}}),
            json!({"name":"pc","agent":{"Status":{
                "items":[{"name":"kp","plugin":"keepassxc","copy":{"size":10,"age_secs":60},"node":{"holders":holders,"wanted":2}}],
                "health":[{"name":"kp","status":status,"last_ok_age":60,"last_verified_age":100}]}}}),
        ]
    }
    fn bob() -> Value {
        json!([{"name":"bob","reachable":true,"last_seen":10_000_000}])
    }
    fn at(w: Vec<Value>) -> Safety {
        judge(&w, Some("srv"), 10_000_000)
    }

    #[test]
    fn safe_only_with_a_friends_proven_copy_and_a_test_restore() {
        let s = at(world(
            "ok",
            json!(["bob"]),
            json!({"bob": 9_999_000}),
            bob(),
        ));
        assert_eq!(s.level, Level::Ok);
        assert!(
            s.detail.contains("bob") && s.detail.contains("test restore"),
            "{}",
            s.detail
        );
    }
    #[test]
    fn a_copy_on_the_own_server_only_is_never_called_safe() {
        let s = at(world("ok", json!([]), json!({}), json!([])));
        assert_eq!(s.level, Level::Partial);
        assert!(s.title.contains("only on your own server"));
        // Same when there are friends but none has it.
        let s = at(world("ok", json!([]), json!({}), bob()));
        assert_eq!(s.level, Level::Partial);
        assert!(!s.title.contains("safe"));
    }
    #[test]
    fn a_copy_that_does_not_get_through_is_not_hidden() {
        let two = json!([{"name":"bob","reachable":true,"last_seen":10_000_000},
                         {"name":"cy","reachable":true,"last_seen":10_000_000}]);
        let s = at(world(
            "ok",
            json!(["bob"]),
            json!({"bob": 9_999_000}),
            two.clone(),
        ));
        assert_eq!(s.level, Level::Partial);
        assert!(s.title.contains("short of copies"), "{}", s.title);
        assert!(s.detail.contains("1 of 2"), "{}", s.detail);
        let both = json!({"bob": 9_999_000, "cy": 9_999_000});
        assert_eq!(
            at(world("ok", json!(["bob", "cy"]), both, two)).level,
            Level::Ok
        );
    }
    #[test]
    fn says_what_is_under_way() {
        let mut w = world("ok", json!([]), json!({}), bob());
        let line = |w: &[Value]| judge(w, Some("srv"), 10_000_000).items[0].line.clone();
        w[1]["agent"]["Status"]["running"] = json!("kp");
        assert_eq!(line(&w), "Getting it ready to send");
        w[1]["agent"]["Status"]["progress"] = json!({"done": 1_000_000, "total": 4_000_000});
        assert!(line(&w).ends_with("1.0 MB of 4.0 MB (25%)"), "{}", line(&w));
        w[1]["agent"]["Status"]["running"] = json!("other");
        w[1]["agent"]["Status"]["waiting"] = json!(["kp"]);
        assert_eq!(line(&w), "Waiting its turn: other is being backed up first");
        w[0]["node"]["sending"] =
            json!({"friend": "bob", "item": "kp", "done": 3_000_000, "total": 4_000_000});
        assert!(
            line(&w).contains("sending it to bob: 3.0 MB"),
            "{}",
            line(&w)
        );
    }
    #[test]
    fn an_old_proof_does_not_count_forever() {
        let s = at(world(
            "ok",
            json!(["bob"]),
            json!({"bob": 10_000_000 - 20 * DAY}),
            bob(),
        ));
        assert_eq!(s.level, Level::Partial);
    }
    #[test]
    fn an_unreachable_server_is_said_plainly_even_with_good_news_in_store() {
        let mut w = world("ok", json!(["bob"]), json!({"bob": 9_999_000}), bob());
        w[0] = json!({"name":"srv","error":"couldn't reach"});
        let s = at(w);
        assert_eq!(s.level, Level::Warn);
        assert!(s.title.contains("Can't reach your server"));
        assert!(!s.title.contains("needs you"), "{}", s.title);
    }
    #[test]
    fn problems_beat_everything_and_name_an_action() {
        for (st, act) in [
            ("failing", "backup"),
            ("held", "confirm-held"),
            ("waiting", "restore"),
            ("overdue", "backup"),
        ] {
            let s = at(world(st, json!(["bob"]), json!({"bob": 9_999_000}), bob()));
            assert!(s.level >= Level::Warn, "{st}");
            assert_eq!(s.problems[0].action, Some(act));
        }
        let mut w = world("ok", json!(["bob"]), json!({"bob": 9_999_000}), bob());
        w[1]["agent"]["Status"]["health"][0]["verify_err"] = json!("damaged");
        assert_eq!(at(w).level, Level::Bad);
    }
    #[test]
    fn nothing_protected_is_not_safe() {
        assert_eq!(judge(&[], None, 5).title, "Nothing is protected yet");
    }
}
