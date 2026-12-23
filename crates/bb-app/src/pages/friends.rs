//! Friends: who keeps copies, whether they answer, and joining with nothing left to wonder about.

use super::*;
use crate::op;
use gtk::Widget;
use serde_json::{json, Value};
use std::time::Duration;

pub fn draw(app: &Rc<App>, d: &Value) -> Vec<Widget> {
    let srv = app.machine(&app.server());
    let node = &srv["node"];
    if !node.is_object() {
        let p = adw::StatusPage::builder()
            .icon_name("network-offline-symbolic")
            .title("Your server can't be reached")
            .description(
                "It knows your friends, so this page needs it. Their copies are still there.",
            )
            .build();
        return vec![p.upcast()];
    }
    let (peers, g0) = (list(node, "peers"), &node["group"]);
    let may = g0.is_null() || g0["can_invite"] == true;
    if peers.is_empty() {
        let p = adw::StatusPage::builder()
            .icon_name("system-users-symbolic")
            .title("No friends yet")
            .description("A friend's server keeps an encrypted copy of your backups, and yours keeps theirs. Neither can read the other's.")
            .build();
        let b = hbox(8);
        b.set_halign(gtk::Align::Center);
        let i = app.button("invite", "Invite a friend", "suggested-action", invite);
        i.add_css_class("pill");
        let j = app.button("join", "I got an invite", "", join);
        j.add_css_class("pill");
        b.append(&i);
        b.append(&j);
        p.set_child(Some(&b));
        return vec![p.upcast()];
    }
    let now = d["now"].as_u64().unwrap_or(0);
    let creator = s(g0, "creator");
    let g = group(
        "Your group",
        &if may {
            "Friends keep encrypted copies of your backups. They can't read them.".to_string()
        } else {
            format!("Friends keep encrypted copies of your backups. They can't read them. To bring someone in, ask {creator}.")
        },
    );
    if may {
        g.set_header_suffix(Some(&app.button(
            "invite",
            "Invite a friend",
            "suggested-action",
            invite,
        )));
    }
    for p in peers {
        let name = s(p, "name");
        let mut lines = vec![];
        let (ic, class) = if p["reachable"] == true {
            let v = p["version"]
                .as_str()
                .map(|v| format!(", version {v}"))
                .unwrap_or_default();
            lines.push(format!("Connected{v}"));
            ("bb-safe-symbolic", "success")
        } else if p["connecting"] == true {
            lines.push("Just joined; connecting to their server…".into());
            ("bb-working-symbolic", "accent")
        } else {
            lines.push(match p["last_seen"].as_u64() {
                Some(t) => format!(
                    "Not reachable; last answered {}",
                    ago(now.saturating_sub(t))
                ),
                None => "Not reachable. Is their server on?".into(),
            });
            ("network-offline-symbolic", "warning")
        };
        let used = p["used"].as_u64().unwrap_or(0);
        lines.push(format!(
            "Keeps {} for you{}, you keep {} for them",
            n_of(
                p["holding"].as_u64().unwrap_or(0) as usize,
                "backup",
                "backups"
            ),
            match p["quota"].as_u64() {
                Some(q) if q > 0 => format!(" ({} of {})", size(used), size(q)),
                _ => String::new(),
            },
            p["keeping"].as_u64().unwrap_or(0)
        ));
        if name == creator {
            lines.push("Started the group".into());
        } else if list(g0, "admins").iter().any(|a| a == name) {
            lines.push("May invite and remove people".into());
        }
        let r = row(name, &lines.join("\n"));
        r.add_prefix(&icon(ic, class));
        if g0.is_null() || list(g0, "can_remove").iter().any(|n| n == name) {
            let (n, sv, id) = (name.to_string(), app.server(), format!("remove:{name}"));
            let id2 = id.clone();
            r.add_suffix(&app.button(&id, "Remove", "flat", move |a| {
                let v = op("remove-friend", json!({"machine": sv, "name": n}));
                let id = id2.clone();
                a.confirm(
                    &format!("Remove {n} from the group?"),
                    &format!("{n} stops keeping your copies, and your group stops keeping theirs."),
                    "Remove",
                    true,
                    move |a| a.go(&id, v),
                )
            }));
        }
        g.add(&r);
    }
    let mut out: Vec<Widget> = vec![g.upcast()];
    // Why a copy isn't getting through, for whoever goes looking.
    let failed: Vec<&str> = list(node, "warnings")
        .iter()
        .filter_map(|w| w.as_str())
        .filter(|w| w.contains("copy to "))
        .collect();
    if !failed.is_empty() {
        let g = group("Copies that didn't get through", "Tried again by itself.");
        for w in failed {
            g.add(&row(&plain(w), ""));
        }
        out.push(g.upcast());
    }

    let g = group("", "");
    if g0.is_object() {
        let policy = s(g0, "policy");
        let text = match policy {
            "everyone" => "Everyone in the group".to_string(),
            "appointed" => {
                let mut v = vec![if s(g0, "role") == "creator" {
                    "You"
                } else {
                    creator
                }];
                v.extend(list(g0, "admins").iter().filter_map(|a| a.as_str()));
                v.join(", ")
            }
            _ if s(g0, "role") == "creator" => "Only you".into(),
            _ => format!("Only {creator}"),
        };
        if s(g0, "role") == "creator" {
            g.add(&go_row(
                app,
                "who-invites",
                "Who may invite",
                &text,
                who_invites,
            ));
        } else {
            g.add(&row(
                "Who may invite",
                &format!("{text}. {creator} decides this."),
            ));
        }
    }
    let sv = app.server();
    g.add(&go_row(app, "ticket", "Make a recovery ticket", "Give one to a friend who lost their server. It holds no secrets.", move |a| {
        a.run("ticket", op("recovery-ticket", json!({"machine": sv})), |a, r| match r {
            Ok(t) => {
                let b = vbox(12);
                b.append(&label("Send this to your friend. Together with their 24 words it brings their server back.", &[]));
                b.append(&code_box(&t));
                a.dialog("Recovery ticket", &b, 520);
            }
            Err(e) => a.tell("That didn't work", &e),
        })
    }));
    if s(g0, "role") == "creator" {
        g.add(&row(
            "Leaving",
            "You started this group, so you can't leave it while others are in it.",
        ));
    } else {
        let r = row("Leave the group", "Friends delete your copies after 6 hours, and you delete theirs. Your own server keeps your backups.");
        let sv = app.server();
        r.add_suffix(
            &app.button("leave", "Leave", "destructive-action", move |a| {
                let v = op("leave-group", json!({"machine": sv}));
                a.confirm(
                    "Leave the group?",
                    "Your backups will then only be on your own server.",
                    "Leave",
                    true,
                    move |a| a.go("leave", v),
                )
            }),
        );
        g.add(&r);
    }
    out.push(g.upcast());
    out
}

fn who_invites(app: &Rc<App>) {
    let srv = app.server();
    let node = app.machine(&srv)["node"].clone();
    let g0 = &node["group"];
    let ids = ["owner", "appointed", "everyone"];
    let body = vbox(18);
    let g = group("", "People you choose can also remove members, but not you or each other. They keep the group going when you're away.");
    let c = combo(
        "Who may invite",
        &["Only me", "Me and people I choose", "Everyone in the group"],
        ids.iter().position(|i| *i == s(g0, "policy")).unwrap_or(0),
    );
    g.add(&c);
    body.append(&g);
    let g = group("People you choose", "");
    let mut sw = vec![];
    for p in list(&node, "peers") {
        let r = adw::SwitchRow::builder()
            .use_markup(false)
            .title(s(p, "name"))
            .active(list(g0, "admins").iter().any(|a| a == s(p, "name")))
            .build();
        g.add(&r);
        sw.push((s(p, "name").to_string(), r));
    }
    body.append(&g);
    let (err, b) = (error_line(), main_button("save", "Save"));
    body.append(&err);
    body.append(&b);
    let d = app.dialog("Who may invite", &body, 480);
    let a = app.clone();
    b.connect_clicked(move |_| {
        let admins: Vec<&str> = sw
            .iter()
            .filter(|x| x.1.is_active())
            .map(|x| x.0.as_str())
            .collect();
        let v = op(
            "group-settings",
            json!({"machine": srv, "arg": ids[c.selected() as usize], "admins": admins}),
        );
        let (d, err) = (d.clone(), err.clone());
        a.run("save", v, move |a, r| match r {
            Ok(t) => {
                d.close();
                a.toast(&plain(&t));
            }
            Err(e) => show_error(&err, &e),
        });
    });
}

/// One step of getting connected: what it is, and whether it has happened.
struct Step {
    row: adw::ActionRow,
    icon: gtk::Image,
    spin: gtk::Spinner,
}

impl Step {
    fn new(g: &adw::PreferencesGroup, title: &str) -> Step {
        let r = row(title, "");
        let (i, sp) = (icon("bb-todo-symbolic", "dim-label"), gtk::Spinner::new());
        sp.set_visible(false);
        r.add_prefix(&i);
        r.add_prefix(&sp);
        g.add(&r);
        Step {
            row: r,
            icon: i,
            spin: sp,
        }
    }
    fn now(&self, sub: &str) {
        self.icon.set_visible(false);
        self.spin.set_visible(true);
        self.spin.set_spinning(true);
        self.row.set_subtitle(sub);
    }
    fn done(&self, title: &str, sub: &str) {
        self.spin.set_visible(false);
        self.icon.set_visible(true);
        self.icon.set_icon_name(Some("bb-done-symbolic"));
        self.icon.set_css_classes(&["success"]);
        self.row.set_title(title);
        self.row.set_subtitle(sub);
    }
}

async fn node_status(a: &Rc<App>, srv: &str) -> Option<Value> {
    let t = a
        .back
        .act(op("node-status", json!({"machine": srv})))
        .await
        .ok()?;
    serde_json::from_str(&t).ok()
}

/// Follow a new friend until copies have gone both ways (or nothing is left to wait for).
async fn follow(a: Rc<App>, f: Flow, srv: String, who: Option<String>, link: Step, copies: Step) {
    link.now("Usually takes a few seconds");
    let begun = std::time::Instant::now();
    let mut linked = false;
    while f.open() {
        if let Some(st) = node_status(&a, &srv).await {
            let peers = list(&st, "peers");
            let p = match &who {
                Some(n) => peers.iter().find(|p| s(p, "name") == n),
                None => peers
                    .iter()
                    .find(|p| p["reachable"] == true)
                    .or(peers.first()),
            };
            if let Some(p) = p {
                let name = s(p, "name");
                if p["reachable"] == true {
                    let total = list(&st, "items")
                        .iter()
                        .filter(|i| i["state"]["current"].is_object())
                        .count();
                    let there = list(&st, "items")
                        .iter()
                        .filter(|i| list(i, "holders").iter().any(|h| h == name))
                        .count();
                    let keeping = p["keeping"].as_u64().unwrap_or(0) as usize;
                    if !linked {
                        linked = true;
                        link.done(&format!("Connected to {name}'s server"), "");
                        a.refresh();
                    }
                    let both = format!(
                        "{there} of {total} of yours at {name}; {}",
                        if keeping == 0 {
                            "nothing of theirs here yet".into()
                        } else {
                            format!("{keeping} of theirs here")
                        }
                    );
                    // Friends only hold as many copies as were asked for, so "all" may never come.
                    let wanted = st["wanted_copies"].as_u64().unwrap_or(2) as usize;
                    if total == 0 {
                        copies.done(
                            "Nothing of yours to send yet",
                            "It goes to them as soon as you protect something.",
                        );
                        break;
                    }
                    if there == total || (peers.len() > wanted && there > 0) {
                        copies.done("Copies are in place", &both);
                        a.refresh();
                        break;
                    }
                    copies.now(&both);
                } else if begun.elapsed() > Duration::from_secs(45) {
                    link.now(&format!("{name}'s server isn't answering yet. It keeps trying by itself, so you can close this. If it stays like this, check that both servers are on and online."));
                }
            }
        }
        gtk::glib::timeout_future(Duration::from_millis(1500)).await;
    }
}

pub fn invite(app: &Rc<App>) {
    let srv = app.server();
    let f = Flow::new(app, "Invite a friend");
    let body = vbox(18);
    body.append(&waiting("Making an invite…"));
    f.swap("Invite a friend", &body);
    let a = app.clone();
    gtk::glib::spawn_future_local(async move {
        let r = a.back.act(op("invite", json!({"machine": srv}))).await;
        while let Some(c) = body.first_child() {
            body.remove(&c);
        }
        let inv = match r {
            Ok(t) => t.trim().to_string(),
            Err(e) => return body.append(&label(&plain(&e), &["error"])),
        };
        body.append(&label("Send this to your friend. In Buddybackup they open Friends, press “I got an invite” and paste it. It works once.", &[]));
        body.append(&code_box(&inv));
        let g = group(
            "What happens next",
            "You can leave this open to watch, or close it: it carries on either way.",
        );
        let used = Step::new(&g, "Your friend uses the invite");
        let link = Step::new(&g, "Your servers connect");
        let copies = Step::new(&g, "Copies go both ways");
        body.append(&g);
        used.now("Waiting for them");
        while f.open() {
            match a
                .back
                .act(op("invite-state", json!({"machine": srv, "arg": inv})))
                .await
            {
                Ok(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap_or_default();
                    match s(&v, "state") {
                        "joined" => {
                            let n = s(&v, "name").to_string();
                            used.done(&format!("{n} joined"), "");
                            a.refresh();
                            return follow(a, f, srv, Some(n), link, copies).await;
                        }
                        "expired" => {
                            used.now("This invite has expired. Close this and make a new one.");
                            return;
                        }
                        _ => used.now("Waiting for them"),
                    }
                }
                Err(e) => used.now(&plain(&e)),
            }
            gtk::glib::timeout_future(Duration::from_millis(1500)).await;
        }
    });
}

pub fn join(app: &Rc<App>) {
    let srv = app.server();
    let f = Flow::new(app, "Join a friend's group");
    let body = vbox(18);
    let g = group(
        "",
        "Your servers then keep encrypted copies for each other. Neither can read the other's.",
    );
    let inv = entry("Invite (starts with bbinv1-)", "");
    inv.set_widget_name("invite-code");
    let name = entry("What they'll call you", "");
    name.set_widget_name("my-name");
    g.add(&inv);
    g.add(&name);
    body.append(&g);
    let (err, b) = (error_line(), main_button("join-go", "Join"));
    let wait = waiting("Asking your friend's server to let you in…");
    wait.set_visible(false);
    body.append(&err);
    body.append(&wait);
    body.append(&b);
    f.swap("Join a friend's group", &body);
    let a = app.clone();
    b.connect_clicked(move |b| {
        let (i, n) = (
            inv.text().trim().to_string(),
            name.text().trim().to_string(),
        );
        if !i.starts_with("bbinv1-") {
            return show_error(&err, "Paste the whole invite. It starts with bbinv1-.");
        }
        if n.is_empty() {
            return show_error(&err, "Type a name your friends will recognise.");
        }
        b.set_sensitive(false);
        err.set_visible(false);
        wait.set_visible(true);
        let mut v = op("join", json!({"machine": srv, "ticket": i, "name": n}));
        if let (true, Ok(x)) = (cfg!(debug_assertions), std::env::var("BB_APP_JOIN_ADDR")) {
            v["addr"] = json!(x); // tests on one computer, where nothing can look addresses up
        }
        let (a, f, srv, b, err, wait) = (
            a.clone(),
            f.clone(),
            srv.clone(),
            b.clone(),
            err.clone(),
            wait.clone(),
        );
        gtk::glib::spawn_future_local(async move {
            let r = a.back.act(v).await;
            wait.set_visible(false);
            match r {
                Ok(_) => {
                    let body = vbox(18);
                    let g = group(
                        "You're in",
                        "You can leave this open to watch, or close it: it carries on either way.",
                    );
                    let first = Step::new(&g, "");
                    let link = Step::new(&g, "Your servers connect");
                    let copies = Step::new(&g, "Copies go both ways");
                    first.done("Their server let you in", "");
                    body.append(&g);
                    f.swap("Join a friend's group", &body);
                    a.refresh();
                    follow(a, f, srv, None, link, copies).await;
                }
                Err(e) => {
                    b.set_sensitive(true);
                    show_error(&err, &e);
                }
            }
        });
    });
}
