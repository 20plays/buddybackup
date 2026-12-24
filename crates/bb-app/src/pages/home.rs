//! Home answers one question: is everything safe? Then what needs the owner, then each thing
//! and where its copies are.

use super::*;
use crate::op;
use gtk::Widget;
use serde_json::{json, Value};

pub fn draw(app: &Rc<App>, d: &Value) -> Vec<Widget> {
    let mut out: Vec<Widget> = vec![verdict(app, d).upcast()];
    if d["onboarding"]["phrase_pending"] == true {
        let g = group("", "");
        let r = row(
            "Write down your 24 words",
            "They are the only way back in if you lose your computers and your server.",
        );
        r.add_suffix(&app.button("phrase", "Show them", "suggested-action", |a| {
            super::welcome::words(a)
        }));
        g.add(&r);
        out.push(g.upcast());
    }
    // Right after a reset this is what the owner came for.
    if let Some(g) = super::devices::standby(app, d) {
        out.push(g.upcast());
    }
    if let Some(g) = take_over(app, d) {
        out.push(g.upcast());
    }
    if let Some(g) = needs(app, d) {
        out.push(g.upcast());
    }
    out.extend(protected(app, d));
    if let Some(g) = orphans(app, d) {
        out.push(g.upcast());
    }
    out
}

fn verdict(app: &Rc<App>, d: &Value) -> gtk::Box {
    let sf = &d["safety"];
    let (ic, class) = level_icon(s(sf, "level"));
    let b = vbox(12);
    let head = hbox(16);
    let i = icon(ic, class);
    i.set_pixel_size(40);
    i.set_valign(gtk::Align::Start);
    i.set_margin_top(2);
    head.append(&i);
    let words = vbox(4);
    words.set_hexpand(true);
    let t = label(s(sf, "title"), &["verdict-title"]);
    t.set_accessible_role(gtk::AccessibleRole::Heading);
    words.append(&t);
    let empty = list(sf, "items").is_empty();
    let back = empty && !list(&d["fleet"], "replaceable").is_empty();
    words.append(&label(
        &if back {
            "If this computer replaces an earlier one, take its place below and get your files back.".into()
        } else {
            plain(s(sf, "detail"))
        },
        &["dim-label"],
    ));
    head.append(&words);
    b.append(&head);
    let acts = hbox(8);
    acts.set_margin_start(if app.narrow() { 0 } else { 56 });
    // One thing at a time: the words first, then the first backup.
    let first = empty && !back && d["onboarding"]["phrase_pending"] != true;
    if d["safety"]["level"] != "working" || !empty {
        acts.append(&app.button(
            "protect",
            "Protect something",
            if first { "suggested-action" } else { "" },
            |a| super::protect::start(a, None),
        ));
    }
    if !empty && !app.server().is_empty() {
        acts.append(&app.button(
            "check-now",
            if app.narrow() {
                "Check now"
            } else {
                "Check everything now"
            },
            "",
            |a| {
                let srv = a.server();
                a.run(
                    "check-now",
                    op("check-now", json!({"machine": srv})),
                    |a, r| match r {
                        Ok(t) => a.tell("Checked just now", &t),
                        Err(e) => a.tell("Couldn't check everything", &e),
                    },
                );
            },
        ));
    }
    b.append(&acts);
    b
}

/// The button for what a problem needs. `None` when only time or a person can help.
pub fn fix(app: &Rc<App>, action: &str, m: &str, i: &str) -> Option<gtk::Button> {
    let id = format!("{action}:{m}:{i}");
    let (m, i) = (m.to_string(), i.to_string());
    let send = |label: &str, name: &'static str| {
        let (m, i, id2) = (m.clone(), i.clone(), id.clone());
        app.button(&id, label, "", move |a| {
            a.go(&id2, op(name, json!({"machine": m, "item": i})))
        })
    };
    Some(match action {
        "restore" => {
            let (m, i) = (m.clone(), i.clone());
            app.button(&id, "Get the files back", "suggested-action", move |a| {
                super::item::restore(a, &m, &i)
            })
        }
        "confirm-held" => {
            let (m, i, id2) = (m.clone(), i.clone(), id.clone());
            app.button(&id, "Look and decide", "", move |a| {
                let (m, i, id2) = (m.clone(), i.clone(), id2.clone());
                let why = list(&a.data.borrow()["safety"], "items")
                    .iter()
                    .find(|x| s(x, "machine") == m && s(x, "name") == i)
                    .map(|x| plain(s(x, "line")))
                    .unwrap_or_default();
                a.confirm(
                    &format!("Back up {i} as it is now?"),
                    &format!("{why}.\n\nIf you go ahead, the copies on your server and at friends are replaced by what is there now. If you didn't expect this change, cancel and get the files back instead."),
                    "Back it up as it is",
                    true,
                    move |a| a.go(&id2, op("confirm-held", json!({"machine": m, "item": i}))),
                );
            })
        }
        "backup" => send("Back up now", "backup"),
        "verify" => send("Test it again", "verify"),
        "invite" => app.button("invite", "Invite a friend", "", super::friends::invite),
        "retry" => app.button("retry", "Try again", "", |a| {
            a.toast("Asking again…");
            a.refresh()
        }),
        _ => return None,
    })
}

fn needs(app: &Rc<App>, d: &Value) -> Option<adw::PreferencesGroup> {
    let g = group("Needs you", "");
    let mut n = 0;
    let mut add = |title: String, why: String, btn: Option<gtk::Button>| {
        let r = row(&title, &why);
        if let Some(b) = btn {
            r.add_suffix(&b);
        }
        g.add(&r);
        n += 1;
    };
    for p in list(&d["safety"], "problems") {
        let action = s(p, "action");
        let btn = if p["action"] == "retry" && s(p, "why").contains("24 words") {
            Some(app.button(
                "reconnect",
                "Get back in",
                "suggested-action",
                super::welcome::reconnect,
            ))
        } else {
            fix(app, action, s(p, "machine"), s(p, "item"))
        };
        add(s(p, "title").into(), plain(s(p, "why")), btn);
    }
    // Every computer passes on what the server says, so the same warning arrives once from each.
    let mut warned: Vec<(&str, &str, usize)> = vec![];
    for m in list(d, "machines") {
        let name = s(m, "name");
        let st = &m["agent"]["Status"];
        for i in list(st, "items") {
            let item = s(i, "name");
            let left = i["node"]["pending_delete_secs"].as_u64();
            if i["stopped"] == true || left.is_some() {
                let why = match left {
                    Some(l) => format!(
                        "Its copies are deleted in {}. Until then you can keep it.",
                        match l / 60 {
                            0..=1 => "a minute".to_string(),
                            m if m < 90 => format!("{m} minutes"),
                            m => format!("{} hours", (m + 30) / 60),
                        }
                    ),
                    None => "It isn't backed up any more.".into(),
                };
                let id = format!("undelete:{name}:{item}");
                let (m2, i2, srv, id2) =
                    (name.to_string(), item.to_string(), app.server(), id.clone());
                add(
                    format!("{item} is being removed"),
                    why,
                    Some(app.button(&id, "Keep it", "", move |a| {
                        a.go(
                            &id2,
                            op("undelete", json!({"machine": m2, "item": i2, "node": srv})),
                        )
                    })),
                );
            }
        }
        for h in list(st, "health") {
            let item = s(h, "name");
            for t in list(h, "notes").iter().filter_map(|t| t.as_str()) {
                let files = t.starts_with("skipped ")
                    && list(st, "items")
                        .iter()
                        .any(|i| s(i, "name") == item && s(i, "plugin") == "files");
                let (m2, i2) = (name.to_string(), item.to_string());
                add(
                    format!("{item}: a note from its last backup"),
                    plain(t),
                    files.then(|| {
                        app.button(&format!("files:{name}:{item}"), "Decide", "", move |a| {
                            super::item::files(a, &m2, &i2)
                        })
                    }),
                );
            }
        }
        for w in list(st, "warnings").iter().filter_map(|w| w.as_str()) {
            // How many copies there are, and who can't be reached, is already in the verdict and
            // on Friends; saying it again here would only cry wolf.
            let told = [
                "friend copies",
                "friend(s) reachable",
                "is unreachable",
                "copy to ",
            ];
            if !told.iter().any(|t| w.contains(t)) {
                match warned.iter_mut().find(|x| x.0 == w) {
                    Some(x) => x.2 += 1,
                    None => warned.push((w, name, 1)),
                }
            }
        }
    }
    for (w, name, n_machines) in warned {
        let from = if n_machines > 1 { "your server" } else { name };
        add(format!("From {from}"), plain(w), None);
    }
    let behind: Vec<&str> = list(d, "machines")
        .iter()
        .filter(|m| m["relation"] == "behind")
        .map(|m| s(m, "name"))
        .collect();
    if !behind.is_empty() {
        add(
            format!("{} can be updated", n_of(behind.len(), "computer", "computers")),
            format!("{}. They do it by themselves within half a day, one at a time, and go back if something is wrong.", behind.join(", ")),
            Some(app.button("update-all", "Update now", "", |a| a.go("update-all", op("update-all", json!({}))))),
        );
    }
    (n > 0).then_some(g)
}

/// "This computer takes the place of the one you reset."
pub fn take_over(app: &Rc<App>, d: &Value) -> Option<adw::PreferencesGroup> {
    let old = list(&d["fleet"], "replaceable");
    if old.is_empty() || !list(d, "machines").iter().any(|m| m["local"] == true) {
        return None;
    }
    let g = group(
        "Is this computer replacing an earlier one?",
        "After a reset or a new computer: take over what the old one protected, then get the files back.",
    );
    let ids: Vec<&str> = old.iter().map(|r| s(r, "id")).collect();
    let ids = ids.join(",");
    g.set_header_suffix(Some(&app.button(
        "not-replacing",
        "No, it isn't",
        "flat",
        move |a| a.go("not-replacing", op("not-replacing", json!({"arg": ids}))),
    )));
    let now = d["now"].as_u64().unwrap_or(0);
    for r in old {
        let items: Vec<&str> = list(r, "items").iter().filter_map(|i| i.as_str()).collect();
        let seen = r["last_seen"]
            .as_u64()
            .map(|t| format!("Last seen {}. ", ago(now.saturating_sub(t))))
            .unwrap_or_default();
        let w = row(
            s(r, "name"),
            &format!(
                "{seen}{}",
                if items.is_empty() {
                    "It didn't leave a list of what it protected.".into()
                } else {
                    format!("Protected {}.", items.join(", "))
                }
            ),
        );
        let (id, name) = (s(r, "id").to_string(), s(r, "name").to_string());
        let bid = format!("replace:{name}");
        let b2 = bid.clone();
        w.add_suffix(&app.button(&bid, "Take its place", "", move |a| {
            let (id, b2) = (id.clone(), b2.clone());
            a.confirm(
                &format!("Take the place of {name}?"),
                &format!("Do this only if {name} is gone or was reset: it loses its access. This computer carries on with everything {name} protected, and nothing is overwritten until you've got the files back."),
                "Take its place",
                false,
                move |a| {
                    let srv = a.server();
                    a.go(&b2, op("replace", json!({"machine": srv, "arg": id})))
                },
            );
        }));
        g.add(&w);
    }
    Some(g)
}

fn protected(app: &Rc<App>, d: &Value) -> Vec<Widget> {
    let items = list(&d["safety"], "items");
    let mut order: Vec<&str> = app.data.borrow()["machines"]
        .as_array()
        .map_or(vec![], |_| {
            list(d, "machines")
                .iter()
                .filter(|m| m["agent"]["Status"].is_object())
                .map(|m| s(m, "name"))
                .collect()
        });
    order.sort_by_key(|n| app.machine(n)["local"] != true);
    let many = order.len() > 1;
    let mut out = vec![];
    for m in order {
        let mine: Vec<&Value> = items.iter().filter(|i| s(i, "machine") == m).collect();
        if mine.is_empty() {
            continue;
        }
        let g = group(
            &if many {
                format!("Protected on {m}")
            } else {
                "Protected".into()
            },
            "",
        );
        if mine.len() > 1 {
            let (id, m2) = (format!("backup-all:{m}"), m.to_string());
            let names: Vec<String> = mine.iter().map(|i| s(i, "name").to_string()).collect();
            let i2 = id.clone();
            let b = app.button(&id, "Back up all now", "flat", move |a| {
                all_now(a, &i2, &m2, &names)
            });
            g.set_header_suffix(Some(&b));
        }
        for i in mine {
            g.add(&item_row(app, i));
        }
        out.push(g.upcast());
    }
    out
}

fn all_now(app: &Rc<App>, id: &str, m: &str, names: &[String]) {
    if !app.busy.borrow_mut().insert(id.into()) {
        return;
    }
    app.redraw();
    let (a, id, m, names) = (app.clone(), id.to_string(), m.to_string(), names.to_vec());
    gtk::glib::spawn_future_local(async move {
        let mut bad = vec![];
        for n in &names {
            if let Err(e) = a
                .back
                .act(op("backup", json!({"machine": m, "item": n})))
                .await
            {
                bad.push(format!("{n}: {}", plain(&e)));
            }
            a.refresh();
        }
        a.busy.borrow_mut().remove(&id);
        if bad.is_empty() {
            a.toast(&format!(
                "{} backed up",
                n_of(names.len(), "thing", "things")
            ));
        } else {
            a.tell("Some backups didn't work", &bad.join("\n\n"));
        }
        a.redraw();
    });
}

fn item_row(app: &Rc<App>, i: &Value) -> adw::ActionRow {
    let r = row(s(i, "name"), &plain(s(i, "line")));
    r.set_widget_name(&format!("item-{}", s(i, "name")));
    let (ic, class) = level_icon(s(i, "level"));
    let img = icon(ic, class);
    img.set_accessible_role(gtk::AccessibleRole::Presentation);
    r.add_prefix(&img);
    if !app.narrow() {
        r.add_suffix(&chain(i, &app.server()));
    }
    r.add_suffix(&icon("go-next-symbolic", "dim-label"));
    r.set_activatable(true);
    let (a, m, n) = (
        app.clone(),
        s(i, "machine").to_string(),
        s(i, "name").to_string(),
    );
    r.connect_activated(move |_| super::item::open(&a, &m, &n));
    r
}

/// Backups on the server that no computer protects.
fn orphans(app: &Rc<App>, d: &Value) -> Option<adw::PreferencesGroup> {
    // An earlier computer that can be replaced already offers its things.
    let offered: Vec<&str> = list(&d["fleet"], "replaceable")
        .iter()
        .flat_map(|r| list(r, "items"))
        .filter_map(|i| i.as_str())
        .collect();
    let mine: Vec<&str> = list(d, "machines")
        .iter()
        .flat_map(|m| list(&m["agent"]["Status"], "items"))
        .map(|i| s(i, "name"))
        .collect();
    // A computer that can't be asked may well protect them.
    if list(d, "machines").iter().any(|m| {
        m["error"].is_string()
            || m["agent_error"].is_string()
            || (m["checking"] == true && m["info"].is_null())
    }) {
        return None;
    }
    let srv = app.machine(&app.server());
    let lost: Vec<&str> = list(&srv["node"], "items")
        .iter()
        .filter(|i| i["state"]["current"].is_object())
        .map(|i| s(i, "name"))
        .filter(|n| {
            !mine.contains(n)
                && !offered.contains(n)
                && !(n.len() == 32 && n.chars().all(|c| c.is_ascii_hexdigit()))
        })
        .collect();
    if lost.is_empty() {
        return None;
    }
    let g = group(
        "Backups no computer uses",
        "Your server keeps these, but nothing here protects them. To get one back, protect the same app again under exactly the same name; its backup is found and waits for you.",
    );
    for n in lost {
        g.add(&row(n, ""));
    }
    Some(g)
}

/// The All / Friends / Me switch above the activity list.
fn activity_filter(app: &Rc<App>) -> gtk::Box {
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    bar.add_css_class("linked");
    bar.set_halign(gtk::Align::Center);
    let mut first: Option<gtk::ToggleButton> = None;
    for (id, label) in [("all", "All"), ("friends", "Friends"), ("me", "Me")] {
        let b = gtk::ToggleButton::with_label(label);
        b.set_widget_name(&format!("activity-{id}"));
        b.set_group(first.as_ref());
        b.set_active(app.shown_activity.get() == id);
        let a = app.clone();
        b.connect_toggled(move |b| {
            if b.is_active() {
                a.shown_activity.set(id);
                let a = a.clone();
                // Not from inside the button's own signal: redrawing replaces it.
                gtk::glib::idle_add_local_once(move || a.redraw());
            }
        });
        first.get_or_insert_with(|| b.clone());
        bar.append(&b);
    }
    bar
}

/// What is being moved right now, on this side and from the server to friends.
fn under_way(app: &Rc<App>, d: &Value) -> Option<Widget> {
    let g = group("Right now", "");
    let mut any = false;
    let mut add = |title: String, v: &Value, otherwise: &str| {
        let (bar, words) = transfer(v).map_or((None, otherwise.to_string()), |(f, w)| (Some(f), w));
        let r = row(&plain(&title), &words);
        r.add_prefix(&icon("bb-working-symbolic", ""));
        if let Some(f) = bar {
            let b = gtk::ProgressBar::new();
            b.set_fraction(f);
            b.set_valign(gtk::Align::Center);
            b.set_width_request(120);
            r.add_suffix(&b);
        }
        g.add(&r);
        any = true;
    };
    for m in list(d, "machines") {
        let st = &m["agent"]["Status"];
        if let Some(item) = st["running"].as_str() {
            let title = format!("Backing up {item} on {}", s(m, "name"));
            add(title, &st["progress"], "Getting it ready");
        }
    }
    let srv = app.machine(&app.server());
    let v = &srv["node"]["sending"];
    if v.is_object() {
        let title = format!("Sending {} to {}", s(v, "item"), s(v, "friend"));
        add(title, v, "");
    }
    any.then(|| g.upcast())
}

/// What this server holds for each friend, whenever it arrived.
fn kept_for_friends(app: &Rc<App>, d: &Value) -> Option<Widget> {
    let srv = app.machine(&app.server());
    let peers = list(&srv["node"], "peers");
    if peers.is_empty() {
        return None;
    }
    let g = group(
        "Received from friends",
        "What your server keeps for them now",
    );
    for p in peers {
        let text = kept(p, d["now"].as_u64().unwrap_or(0));
        let r = row(&plain(s(p, "name")), &text);
        r.add_prefix(&icon("folder-download-symbolic", ""));
        g.add(&r);
    }
    Some(g.upcast())
}

pub fn draw_activity(app: &Rc<App>, d: &Value) -> Vec<Widget> {
    let ev = list(&d["fleet"], "activity");
    let now_busy = under_way(app, d);
    if ev.is_empty() && now_busy.is_none() && kept_for_friends(app, d).is_none() {
        let p = adw::StatusPage::builder()
            .icon_name("document-open-recent-symbolic")
            .title("Nothing to show yet")
            .description(if d["fleet_error"].is_string() {
                "Your server can't say what it did: it can't be reached, or it needs an update."
            } else {
                "Backups, copies sent to friends, and checks are listed here as they happen."
            })
            .build();
        return vec![p.upcast()];
    }
    let now = gtk::glib::DateTime::now_local().ok();
    let mut out: Vec<Widget> = vec![activity_filter(app).upcast()];
    let shown = app.shown_activity.get();
    out.extend(now_busy);
    if shown != "me" {
        out.extend(kept_for_friends(app, d));
    }
    // What came from friends, against what this side did itself.
    let ev: Vec<_> = ev
        .iter()
        .filter(|e| {
            let theirs = matches!(s(e, "kind"), "received" | "friend");
            shown == "all" || theirs == (shown == "friends")
        })
        .collect();
    if ev.is_empty() && shown != "friends" {
        let none = gtk::Label::new(Some("Nothing of yours yet."));
        none.add_css_class("dim-label");
        out.push(none.upcast());
    }
    let mut day = String::new();
    let mut g: Option<adw::PreferencesGroup> = None;
    for e in ev {
        let Some(t) = e["at"]
            .as_i64()
            .and_then(|t| gtk::glib::DateTime::from_unix_local(t).ok())
        else {
            continue;
        };
        let diff = now.as_ref().map_or(99, |n| day_no(n) - day_no(&t));
        let name = match diff {
            0 => "Today".to_string(),
            1 => "Yesterday".to_string(),
            _ => t
                .format("%A, %-d %B")
                .map(|x| x.to_string())
                .unwrap_or_default(),
        };
        if name != day || g.is_none() {
            let x = group(&name, "");
            out.push(x.clone().upcast());
            g = Some(x);
            day = name;
        }
        let r = row(&plain(s(e, "text")), "");
        let (ic, class) = match s(e, "kind") {
            "backup" => ("bb-backup-symbolic", ""),
            "copy" => ("bb-sent-symbolic", ""),
            "received" => ("folder-download-symbolic", ""),
            "check" => ("bb-safe-symbolic", "success"),
            "friend" => ("system-users-symbolic", ""),
            "device" => ("computer-symbolic", ""),
            _ => ("bb-attention-symbolic", "warning"),
        };
        r.add_prefix(&icon(ic, class));
        let time = gtk::Label::new(t.format("%H:%M").ok().as_deref());
        time.set_css_classes(&["dim-label", "num"]);
        r.add_suffix(&time);
        g.as_ref().unwrap().add(&r);
    }
    out
}

/// A day number that goes up by one at local midnight.
fn day_no(t: &gtk::glib::DateTime) -> i64 {
    (t.to_unix() + t.utc_offset().as_seconds()).div_euclid(86400)
}
