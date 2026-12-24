//! One protected thing: where its copies are, whether they'd work, and everything to do with it.

use super::*;
use crate::op;
use gtk::Widget;
use serde_json::{json, Value};

fn status(d: &Value, m: &str, name: &str) -> Value {
    list(d, "machines")
        .iter()
        .find(|x| s(x, "name") == m)
        .and_then(|x| {
            list(&x["agent"]["Status"], "items")
                .iter()
                .find(|i| s(i, "name") == name)
        })
        .cloned()
        .unwrap_or(Value::Null)
}

pub fn open(app: &Rc<App>, m: &str, name: &str) {
    let (m2, n2) = (m.to_string(), name.to_string());
    let p = app.live_page(name, "item", move |a, d| draw(a, d, &m2, &n2));
    app.nav.push(&p);
}

fn draw(app: &Rc<App>, d: &Value, m: &str, name: &str) -> Vec<Widget> {
    let st = status(d, m, name);
    let Some(i) = list(&d["safety"], "items")
        .iter()
        .find(|i| s(i, "machine") == m && s(i, "name") == name)
        .cloned()
    else {
        let p = adw::StatusPage::builder()
            .title(if st.is_null() {
                "Not available right now"
            } else {
                "Not protected any more"
            })
            .description(gtk::glib::markup_escape_text(&if st.is_null() {
                format!("{m} can't be asked about it at the moment.")
            } else {
                "Go back to Home to undo this while its copies still exist.".into()
            }))
            .build();
        return vec![p.upcast()];
    };
    let server = app.server();
    let act = |n: &'static str, extra: Value| {
        let mut v = op(n, json!({"machine": m, "item": name}));
        if let (Some(a), Value::Object(b)) = (v.as_object_mut(), extra) {
            a.extend(b);
        }
        v
    };
    let mut out: Vec<Widget> = vec![];

    // What is so, and the two things people come here for.
    let top = vbox(14);
    let head = hbox(12);
    let (ic, class) = level_icon(s(&i, "level"));
    let img = icon(ic, class);
    img.set_pixel_size(24);
    img.set_valign(gtk::Align::Start);
    head.append(&img);
    let l = label(&plain(s(&i, "line")), &["title-4"]);
    l.set_hexpand(true);
    head.append(&l);
    top.append(&head);
    // A bar for whichever transfer of this one is under way.
    let srv = app.machine(&server);
    let sending = &srv["node"]["sending"];
    let agent = list(d, "machines").iter().find(|x| s(x, "name") == m);
    let agent = agent.map_or(&Value::Null, |x| &x["agent"]["Status"]);
    let moving = if s(agent, "running") == name {
        transfer(&agent["progress"])
    } else if s(sending, "item") == name {
        transfer(sending)
    } else {
        None
    };
    if let Some((f, _)) = moving {
        let b = gtk::ProgressBar::new();
        b.set_fraction(f);
        top.append(&b);
    }
    let btns = hbox(8);
    if matches!(s(&i, "action"), "confirm-held") {
        btns.append(&super::home::fix(app, "confirm-held", m, name).unwrap());
    }
    if s(&i, "action") != "restore" {
        let v = act("backup", json!({}));
        let id = format!("backup:{m}:{name}");
        let id2 = id.clone();
        btns.append(
            &app.button(&id, "Back up now", "suggested-action", move |a| {
                a.go(&id2, v.clone())
            }),
        );
    }
    let (m2, n2) = (m.to_string(), name.to_string());
    btns.append(&app.button(
        "restore",
        "Get files back",
        if s(&i, "action") == "restore" {
            "suggested-action"
        } else {
            ""
        },
        move |a| restore(a, &m2, &n2),
    ));
    top.append(&btns);
    if s(&i, "action") == "restore" {
        let v = act("use-here", json!({}));
        let x = app.button("use-here", "I don't need the old files: start from what's on this computer", "flat", move |a| {
            let v = v.clone();
            a.confirm(
                "Start over from this computer's files?",
                "The backup from your earlier computer is replaced by what is here now. If you want anything from it, get the files back first.",
                "Start over",
                true,
                move |a| a.go("use-here", v),
            )
        });
        x.set_halign(gtk::Align::Start);
        top.append(&x);
    }
    out.push(top.upcast());

    // Where it is.
    let g = group("Copies", "");
    let r = row(
        m,
        if s(&i, "action") == "restore" {
            "The files aren't back on it yet"
        } else {
            "The original"
        },
    );
    r.add_prefix(&icon("computer-symbolic", ""));
    g.add(&r);
    // When the copy was made, and (nothing new since then) when it was last looked at.
    let made = st["copy"]["age_secs"]
        .as_u64()
        .or(i["last_backup"].as_u64());
    let mut sub = match made {
        Some(a) if i["on_server"] == true => format!("Encrypted copy from {}", ago(a)),
        _ => "No copy yet".into(),
    };
    if let (Some(b), true) = (i["size"].as_u64(), i["on_server"] == true) {
        sub += &format!(", {}", size(b));
    }
    if let (Some(made), Some(seen), true) =
        (made, i["last_backup"].as_u64(), i["on_server"] == true)
    {
        if made > seen + 300 {
            sub += &format!(". Checked {}: nothing had changed", ago(seen));
        }
    }
    let r = row(
        &format!(
            "{} (your server)",
            if server.is_empty() {
                "backup folder"
            } else {
                &server
            }
        ),
        &sub,
    );
    r.add_prefix(&icon("network-server-symbolic", ""));
    g.add(&r);
    for f in list(&i, "friends") {
        let r = row(
            s(f, "name"),
            &match f["proven_age"].as_u64() {
                Some(a) => format!("Proved their copy is complete and undamaged {}", ago(a)),
                None => "Has a copy; hasn't proved it yet".into(),
            },
        );
        r.add_prefix(&icon("system-users-symbolic", ""));
        g.add(&r);
    }
    if s(sending, "item") == name {
        let words = transfer(sending).map_or(String::new(), |(_, w)| w);
        let r = row(s(sending, "friend"), &format!("Being sent now: {words}"));
        r.add_prefix(&icon("bb-working-symbolic", ""));
        g.add(&r);
    }
    let (have, want) = (
        list(&i, "friends").len() as u64,
        i["friends_wanted"].as_u64().unwrap_or(0),
    );
    if have < want {
        let peers = list(&app.machine(&server)["node"], "peers").len() as u64;
        let r = row(
            &format!("{} more wanted at friends", want - have),
            if peers == 0 {
                "Nobody keeps a copy for you yet."
            } else if peers < want {
                "You have fewer friends in your group than copies you asked for."
            } else {
                "Sent as soon as a friend is reachable and has space."
            },
        );
        r.add_prefix(&icon("list-add-symbolic", "dim-label"));
        if peers < want {
            if let Some(b) = super::home::fix(app, "invite", "", "") {
                r.add_suffix(&b);
            }
        }
        g.add(&r);
    }
    out.push(g.upcast());

    let g = group("Would it work?", "");
    let r = row(
        "Test restore",
        &match i["last_test"].as_u64() {
            Some(a) => format!("Opened and checked {}. Done by itself every week.", ago(a)),
            None => "Not done yet. It runs by itself soon after the first backup.".into(),
        },
    );
    let (v, id) = (act("verify", json!({})), format!("verify:{m}:{name}"));
    let id2 = id.clone();
    r.add_suffix(&app.button(&id, "Test now", "", move |a| a.go(&id2, v.clone())));
    g.add(&r);
    let (m2, n2) = (m.to_string(), name.to_string());
    g.add(&go_row(
        app,
        "contents",
        "What's in it",
        "Every file in the latest backup",
        move |a| contents(a, &m2, &n2),
    ));
    out.push(g.upcast());

    let g = group("Setup", "");
    let (m2, n2) = (m.to_string(), name.to_string());
    g.add(&go_row(
        app,
        "schedule",
        "When it backs up",
        &(when(&st) + &next(agent, &st, name)),
        move |a| schedule(a, &m2, &n2),
    ));
    if st["cfg"].is_object() {
        let (m2, n2) = (m.to_string(), name.to_string());
        let c = &st["cfg"];
        let what = match s(&st, "plugin") {
            "files" => list(&c["files"], "paths")
                .iter()
                .filter_map(|p| p.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            "github" => s(&st["github"], "account").to_string(),
            _ => [s(c, "data_dir"), s(c, "target")]
                .iter()
                .filter(|x| !x.is_empty())
                .copied()
                .collect::<Vec<_>>()
                .join(", "),
        };
        g.add(&go_row(
            app,
            "setup",
            "What it covers",
            if what.is_empty() {
                "The usual place"
            } else {
                &what
            },
            move |a| setup(a, &m2, &n2),
        ));
    }
    if s(&st, "plugin") == "files" {
        let (m2, n2) = (m.to_string(), name.to_string());
        g.add(&go_row(
            app,
            "files",
            "Big files that were left out",
            "See them and decide",
            move |a| files(a, &m2, &n2),
        ));
    }
    out.push(g.upcast());

    if st["node"].is_object() {
        let pinned = st["node"]["pinned"] == true;
        let g = group("Safety copy", "Backups keep only the latest version. Before an upgrade or a risky change, freeze it: that copy stays until you remove it.");
        let r = row(
            if pinned {
                "One is frozen"
            } else {
                "None frozen"
            },
            "",
        );
        let srv = server.clone();
        if pinned {
            let v = act("pin-replace", json!({"node": srv}));
            r.add_suffix(
                &app.button("pin-replace", "Replace with the latest", "", move |a| {
                    let v = v.clone();
                    a.confirm(
                        "Replace the safety copy?",
                        "The one frozen earlier is lost.",
                        "Replace it",
                        true,
                        move |a| a.go("pin-replace", v),
                    )
                }),
            );
            let v = act("unpin", json!({"node": srv}));
            r.add_suffix(&app.button("unpin", "Remove", "", move |a| {
                let v = v.clone();
                a.confirm(
                    "Remove the safety copy?",
                    "The frozen copy is deleted. The normal backup stays.",
                    "Remove it",
                    true,
                    move |a| a.go("unpin", v),
                )
            }));
        } else {
            let v = act("pin", json!({"node": srv}));
            r.add_suffix(&app.button("pin", "Freeze the latest", "", move |a| {
                a.go("pin", v.clone())
            }));
        }
        g.add(&r);
        out.push(g.upcast());
    }

    let g = group("", "");
    let on_node = st["node"].is_object();
    let r = row(
        "Stop protecting",
        if on_node {
            "Backups stop, and all copies are deleted after 6 hours. You can undo it until then."
        } else {
            "Backups stop. The last one stays where it is."
        },
    );
    let v = if on_node {
        act("delete", json!({"node": server}))
    } else {
        act("remove", json!({}))
    };
    let n2 = name.to_string();
    r.add_suffix(&app.button("stop", "Stop", "destructive-action", move |a| {
        let v = v.clone();
        a.confirm(&format!("Stop protecting {n2}?"), if on_node { "Its copies on your server and at friends are deleted after 6 hours. Your own files aren't touched." } else { "Your own files aren't touched." }, "Stop protecting", true, move |a| {
            a.run("stop", v, |a, r| match r {
                Ok(t) => {
                    a.open("home");
                    a.toast(&plain(&t));
                }
                Err(e) => a.tell("That didn't work", &e),
            })
        })
    }));
    g.add(&r);
    out.push(g.upcast());
    out
}

/// How long until the timer backs it up again (nothing for those that follow changes).
fn next(agent: &Value, st: &Value, name: &str) -> String {
    let last = list(agent, "health")
        .iter()
        .find(|h| s(h, "name") == name && h["status"] == "ok")
        .and_then(|h| h["last_ok_age"].as_u64());
    match (st["every_secs"].as_u64(), last) {
        (Some(every), Some(last)) if st["watch"] != true && s(agent, "running") != name => {
            match every.saturating_sub(last) / 60 {
                0 => ". Due now".into(),
                m @ 1..=119 => format!(". Next in {m} minutes"),
                m => format!(". Next in {} hours", (m + 30) / 60),
            }
        }
        _ => String::new(),
    }
}

fn when(st: &Value) -> String {
    let every = st["every_secs"].as_u64().map(|e| match e {
        3600 => "every hour".to_string(),
        21600 => "every 6 hours".into(),
        86400 => "once a day".into(),
        e => format!("every {} minutes", e / 60),
    });
    match (st["watch"] == true && st["watchable"] == true, every) {
        (true, Some(e)) => format!("Shortly after it changes, and {e}"),
        (true, None) => "Shortly after it changes, and at least once a day".into(),
        (false, Some(e)) => {
            let mut c = e.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        }
        (false, None) => "Only when you press Back up now".into(),
    }
}

/// Save from a dialog: closes on success, says what's wrong in place otherwise.
fn save(app: &Rc<App>, d: &adw::Dialog, b: &gtk::Button, err: &gtk::Label, v: Value) {
    b.set_sensitive(false);
    err.set_visible(false);
    let (d, b, err) = (d.clone(), b.clone(), err.clone());
    app.run("save", v, move |a, r| match r {
        Ok(t) => {
            d.close();
            a.toast(if t.is_empty() || t.contains('\n') {
                "Saved"
            } else {
                &t
            });
        }
        Err(e) => {
            b.set_sensitive(true);
            show_error(&err, &e);
        }
    });
}

fn schedule(app: &Rc<App>, m: &str, name: &str) {
    let st = status(&app.data.borrow(), m, name);
    let body = vbox(18);
    let g = group(
        "",
        "Backups that were missed while the computer was off are made when it's back on.",
    );
    let watch = adw::SwitchRow::builder()
        .title("Shortly after it changes")
        .active(st["watch"] == true)
        .build();
    if st["watchable"] == true {
        g.add(&watch);
    }
    let cur = st["every_secs"].as_u64();
    let mut opts = vec![
        ("Every hour".to_string(), "1h"),
        ("Every 6 hours".into(), "6h"),
        ("Once a day".into(), "1d"),
        ("No timer".into(), ""),
    ];
    let at = match cur {
        Some(3600) => 0,
        Some(21600) => 1,
        Some(86400) => 2,
        None => 3,
        Some(e) => {
            opts.push((format!("Every {} minutes", e / 60), "keep"));
            4
        }
    };
    let c = combo(
        "On a timer",
        &opts.iter().map(|o| o.0.as_str()).collect::<Vec<_>>(),
        at,
    );
    c.set_subtitle(if st["watchable"] == true {
        "With no timer it is still checked once a day"
    } else {
        "With no timer it only backs up when you say so"
    });
    g.add(&c);
    body.append(&g);
    let (err, b) = (error_line(), main_button("save", "Save"));
    body.append(&err);
    body.append(&b);
    let d = app.dialog("When it backs up", &body, 480);
    let (a, m, name) = (app.clone(), m.to_string(), name.to_string());
    b.connect_clicked(move |b| {
        let mut v = op(
            "edit",
            json!({"machine": m, "item": name, "watch_set": watch.is_active()}),
        );
        let e = opts[c.selected() as usize].1;
        if e != "keep" {
            v["every"] = json!(e);
        }
        save(&a, &d, b, &err, v);
    });
}

fn setup(app: &Rc<App>, m: &str, name: &str) {
    let st = status(&app.data.borrow(), m, name);
    let (cfg, plugin) = (st["cfg"].clone(), s(&st, "plugin").to_string());
    let body = vbox(18);
    let (err, b) = (error_line(), main_button("save", "Save"));
    let base = op("edit-item", json!({"machine": m, "item": name}));
    let with = move |x: Value| {
        let mut v = base.clone();
        v.as_object_mut()
            .unwrap()
            .extend(x.as_object().unwrap().clone());
        v
    };
    let build: Box<dyn Fn() -> Value> = match plugin.as_str() {
        "files" => {
            let f = &cfg["files"];
            let join = |k: &str| {
                list(f, k)
                    .iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let (w1, p) = lines_field("Files and folders, one per line", "paths", &join("paths"));
            let (w2, x) = lines_field(
                "Leave out (one pattern per line, like **/cache/**)",
                "exclude",
                &join("exclude"),
            );
            body.append(&w1);
            body.append(&w2);
            let g = group("", "");
            let mb = entry(
                "Leave out single files bigger than (MB)",
                &f["max_file_mb"]
                    .as_u64()
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "100".into()),
            );
            let pr = adw::SwitchRow::builder()
                .title("Goes first when space is short")
                .subtitle("Sent to friends before other files if they're running out of space")
                .active(f["priority"].as_u64().unwrap_or(0) > 0)
                .build();
            g.add(&mb);
            g.add(&pr);
            body.append(&g);
            Box::new(move || {
                with(
                    json!({"paths": lines_of(&p), "exclude": lines_of(&x), "max_mb": mb.text().trim(), "priority": if pr.is_active() { 5 } else { 0 }}),
                )
            })
        }
        "github" => {
            let g = group(
                "",
                "The token stays on that computer. It is never in the backup.",
            );
            let acc = entry("Account or organisation", s(&st["github"], "account"));
            let tok = adw::PasswordEntryRow::builder()
                .title(if st["github"]["token"] == true {
                    "New token (leave empty to keep the saved one)"
                } else {
                    "Token (none saved)"
                })
                .build();
            let forget = adw::SwitchRow::builder()
                .title("Forget the saved token")
                .build();
            g.add(&acc);
            g.add(&tok);
            if st["github"]["token"] == true {
                g.add(&forget);
            }
            body.append(&g);
            let chosen = st["github"]["repos"].as_array().map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            });
            let (m2, n2) = (m.to_string(), name.to_string());
            let repos = RepoPicker::new(
                app,
                &acc,
                &tok,
                move || op("github-repos", json!({"machine": m2, "item": n2})),
                chosen,
            );
            body.append(&repos.group);
            let left_out: Vec<_> = list(&st["github"], "blocked")
                .iter()
                .filter_map(|x| x.as_str())
                .collect();
            if !left_out.is_empty() {
                body.append(&group(
                    "Left out",
                    &format!(
                        "GitHub has blocked or removed these, so they aren't copied: {}",
                        left_out.join(", ")
                    ),
                ));
            }
            let err2 = err.clone();
            Box::new(move || {
                let mut v = json!({"github_account": acc.text().trim().trim_start_matches('@')});
                match repos.value() {
                    Ok(Some(r)) => v["github_repos"] = json!(r),
                    Ok(None) => {}
                    Err(e) => {
                        show_error(&err2, e);
                        return Value::Null;
                    }
                }
                if !tok.text().trim().is_empty() {
                    v["github_token"] = json!(tok.text().trim());
                } else if forget.is_active() {
                    v["github_token"] = json!("");
                }
                with(v)
            })
        }
        p => {
            let g = group("", "");
            let dir = entry("Folder (empty: the usual place)", s(&cfg, "data_dir"));
            if app.machine(m)["local"] == true {
                let e = dir.clone();
                dir.add_suffix(&folder_button(app, "Choose a folder", move |p| {
                    e.set_text(&p)
                }));
            }
            let t = entry(
                "Container, if it runs in one (docker:name or lxc:name)",
                s(&cfg, "target"),
            );
            g.add(&dir);
            g.add(&t);
            let git = matches!(p, "forgejo" | "gitea").then(|| {
                combo(
                    "How much of the git server",
                    &[
                        "The latest version of every branch",
                        "Everything, with all history",
                    ],
                    (s(&cfg, "repos_mode") == "full") as usize,
                )
            });
            if let Some(c) = &git {
                g.add(c);
            }
            body.append(&g);
            Box::new(move || {
                let mut v = json!({"path": dir.text().trim(), "target": t.text().trim()});
                if let Some(c) = &git {
                    v["repos"] = json!(if c.selected() == 1 { "full" } else { "tips" });
                }
                with(v)
            })
        }
    };
    body.append(&err);
    body.append(&b);
    let d = app.dialog("What it covers", &body, 540);
    let a = app.clone();
    b.connect_clicked(move |b| {
        let v = build();
        if !v.is_null() {
            save(&a, &d, b, &err, v)
        }
    });
}

pub fn files(app: &Rc<App>, m: &str, name: &str) {
    let body = vbox(18);
    body.append(&waiting("Looking through the folders…"));
    let d = app.dialog("Big files that were left out", &body, 560);
    let (a, m, name) = (app.clone(), m.to_string(), name.to_string());
    gtk::glib::spawn_future_local(async move {
        let r = a
            .back
            .act(op(
                "files",
                json!({"machine": m, "item": name, "which": "preview"}),
            ))
            .await;
        while let Some(c) = body.first_child() {
            body.remove(&c);
        }
        let t = match r {
            Ok(t) => t,
            Err(e) => {
                body.append(&label(&plain(&e), &["error"]));
                return;
            }
        };
        if let Some(l) = t.lines().next() {
            body.append(&label(l.trim(), &["dim-label"]));
        }
        let g = group("", "");
        let mut n = 0;
        for l in t
            .lines()
            .filter_map(|l| l.trim().strip_prefix("SKIPPED (over the limit): "))
        {
            let Some((path, sz)) = l.rsplit_once(" (") else {
                continue;
            };
            let r = row(path, sz.trim_end_matches(')'));
            for (which, text) in [("allow", "Back it up"), ("never", "Never")] {
                let b = gtk::Button::builder()
                    .label(text)
                    .valign(gtk::Align::Center)
                    .build();
                let v = op(
                    "files",
                    json!({"machine": m, "item": name, "which": which, "arg": path}),
                );
                let (a, d, r2) = (a.clone(), d.clone(), r.clone());
                b.connect_clicked(move |_| {
                    r2.set_sensitive(false);
                    let (d, r2) = (d.clone(), r2.clone());
                    a.run("files-do", v.clone(), move |a, r| match r {
                        Ok(_) => r2.set_subtitle("Decided; the next backup follows it"),
                        Err(e) => {
                            d.close();
                            a.tell("That didn't work", &e)
                        }
                    });
                });
                r.add_suffix(&b);
            }
            g.add(&r);
            n += 1;
        }
        if n == 0 {
            body.append(&label("Nothing was left out for being too big.", &[]));
        } else {
            body.append(&g);
        }
    });
}

fn contents(app: &Rc<App>, m: &str, name: &str) {
    let body = vbox(12);
    body.append(&waiting(
        "Opening the latest backup to read its list of files…",
    ));
    let c = adw::Clamp::builder()
        .maximum_size(760)
        .child(&body)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&c)
        .build();
    let title = format!("What's in {name}");
    app.nav.push(&adw::NavigationPage::new(
        &crate::framed(&title, &sc),
        &title,
    ));
    let (a, v) = (
        app.clone(),
        op("contents", json!({"machine": m, "item": name})),
    );
    gtk::glib::spawn_future_local(async move {
        let r = a.back.act(v).await;
        while let Some(c) = body.first_child() {
            body.remove(&c);
        }
        let t = match r {
            Ok(t) => t,
            Err(e) => {
                body.append(&label(&plain(&e), &["error"]));
                return;
            }
        };
        let mut all: Vec<(u64, String)> = t
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(n, p)| {
                (
                    n.trim().parse().unwrap_or(0),
                    p.trim_start_matches('/').to_string(),
                )
            })
            .collect();
        all.sort_by(|a, b| a.1.cmp(&b.1));
        let total: u64 = all.iter().map(|f| f.0).sum();
        body.append(&label(
            &format!(
                "{}, {} before compression",
                n_of(all.len(), "file", "files"),
                size(total)
            ),
            &["dim-label"],
        ));
        let find = gtk::SearchEntry::builder()
            .placeholder_text("Find a file")
            .build();
        body.append(&find);
        // Every file, also when there are very many: rows are only made for what is on screen.
        let model = gtk::StringList::new(
            &all.iter()
                .map(|(n, p)| format!("{}\t{p}", size(*n)))
                .collect::<Vec<_>>()
                .iter()
                .map(|x| x.as_str())
                .collect::<Vec<_>>(),
        );
        let f = gtk::StringFilter::builder()
            .ignore_case(true)
            .match_mode(gtk::StringFilterMatchMode::Substring)
            .expression(gtk::PropertyExpression::new(
                gtk::StringObject::static_type(),
                gtk::Expression::NONE,
                "string",
            ))
            .build();
        let fm = gtk::FilterListModel::new(Some(model), Some(f.clone()));
        find.connect_search_changed(move |e| f.set_search(Some(&e.text())));
        let fac = gtk::SignalListItemFactory::new();
        fac.connect_setup(|_, i| {
            let b = hbox(12);
            b.set_margin_top(6);
            b.set_margin_bottom(6);
            b.set_margin_start(12);
            b.set_margin_end(12);
            let p = gtk::Label::builder()
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::Middle)
                .build();
            let n = gtk::Label::builder()
                .css_classes(["dim-label", "num"])
                .build();
            b.append(&p);
            b.append(&n);
            i.downcast_ref::<gtk::ListItem>()
                .unwrap()
                .set_child(Some(&b));
        });
        fac.connect_bind(|_, i| {
            let i = i.downcast_ref::<gtk::ListItem>().unwrap();
            let t = i
                .item()
                .and_downcast::<gtk::StringObject>()
                .unwrap()
                .string();
            let (n, p) = t.split_once('\t').unwrap_or(("", &t));
            let b = i.child().unwrap();
            let l = b.first_child().and_downcast::<gtk::Label>().unwrap();
            l.set_label(p);
            l.set_tooltip_text(Some(p));
            b.last_child()
                .and_downcast::<gtk::Label>()
                .unwrap()
                .set_label(n);
        });
        let v = gtk::ListView::new(Some(gtk::NoSelection::new(Some(fm))), Some(fac));
        let inner = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&v)
            .min_content_height(420)
            .css_classes(["card"])
            .build();
        body.append(&inner);
    });
}

/// Get files back: into a folder to look at, or straight into place.
pub fn restore(app: &Rc<App>, m: &str, name: &str) {
    let d = app.data.borrow().clone();
    let st = status(&d, m, name);
    let local = app.machine(m)["local"] == true;
    let only_copy = list(&d, "extract_only")
        .iter()
        .any(|p| p == s(&st, "plugin"));
    let first = st["cfg"]["await_restore"] == true;
    let body = vbox(18);
    body.append(&label(
        if only_copy && first {
            "The files go back where they were, next to anything else in that folder. If a file with the same name is already there, nothing is changed."
        } else if only_copy {
            "Your own file is never overwritten, because the app may have it open. The copy goes into a folder; open it, and if it looks right, put it where you want it."
        } else {
            "Nothing is lost either way: files that would be replaced are moved aside, not deleted."
        },
        &[],
    ));
    let g = group("", "");
    let mut which = vec![("The latest backup", "current")];
    if st["node"]["pinned"] == true {
        which.push(("The safety copy you froze", "pinned"));
    }
    if st["node"]["pending_delete_secs"].is_u64() {
        which.push(("The copy that is being removed", "deleted"));
    }
    let w = combo(
        "Which copy",
        &which.iter().map(|x| x.0).collect::<Vec<_>>(),
        0,
    );
    if which.len() > 1 {
        g.add(&w);
    }
    let home = if local { s(&d, "home_dir") } else { "~" };
    // After a reset, KeePass databases belong back in their own folder.
    let own = s(&st["cfg"], "data_dir");
    let to = if only_copy && first && !own.is_empty() {
        own.to_string()
    } else {
        format!("{home}/bb-restored/{name}")
    };
    let e = entry(
        &if local {
            "Folder".to_string()
        } else {
            format!("Folder on {m}")
        },
        &to,
    );
    e.set_widget_name("to");
    if local {
        let e2 = e.clone();
        e.add_suffix(&folder_button(app, "Choose a folder", move |p| {
            e2.set_text(&p)
        }));
    }
    g.add(&e);
    body.append(&g);
    let err = error_line();
    let show = main_button(
        "restore-folder",
        if only_copy {
            "Get my copy"
        } else {
            "Put a copy in this folder"
        },
    );
    body.append(&show);
    let place = gtk::Button::builder()
        .name("restore-place")
        .label("Put it back where it was")
        .halign(gtk::Align::Center)
        .css_classes(["pill"])
        .build();
    if !only_copy {
        body.append(&label(
            "Or replace what is there now. Use this after a reset, or to repair a broken app.",
            &["dim-label"],
        ));
        body.append(&place);
    }
    if first && !only_copy {
        show.remove_css_class("suggested-action");
        place.add_css_class("suggested-action");
    }
    let wait = waiting("Fetching and unpacking the backup. Large ones take a few minutes…");
    wait.set_visible(false);
    body.append(&wait);
    body.append(&err);
    let dlg = app.dialog(&format!("Get {name} back"), &body, 540);
    let base = op("restore", json!({"machine": m, "item": name}));
    let start: Rc<dyn Fn(String)> = {
        let (a, show, place) = (app.clone(), show.clone(), place.clone());
        Rc::new(move |to: String| {
            let mut v = base.clone();
            v["to"] = json!(to);
            v["which"] = json!(which[w.selected() as usize].1);
            show.set_sensitive(false);
            place.set_sensitive(false);
            wait.set_visible(true);
            err.set_visible(false);
            let (show, place, wait, err, dlg) = (
                show.clone(),
                place.clone(),
                wait.clone(),
                err.clone(),
                dlg.clone(),
            );
            a.run("restoring", v, move |a, r| {
                show.set_sensitive(true);
                place.set_sensitive(true);
                wait.set_visible(false);
                match r {
                    Ok(t) => {
                        dlg.close();
                        a.tell("Your files are back", &t);
                    }
                    Err(e) => show_error(&err, &e),
                }
            });
        })
    };
    let (st1, e1) = (start.clone(), e.clone());
    show.connect_clicked(move |_| {
        let t = e1.text().trim().to_string();
        if !t.is_empty() {
            st1(t);
        }
    });
    let (a, n2) = (app.clone(), name.to_string());
    place.connect_clicked(move |_| {
        let st = start.clone();
        a.confirm(&format!("Replace {n2} with the backup?"), "What is there now is moved aside, and an app that uses it is stopped meanwhile if possible.", "Replace it", true, move |_| st(String::new()));
    });
}
