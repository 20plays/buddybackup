//! Protecting something: say what it is, it's looked for on every computer, one press.

use super::*;
use crate::op;
use serde_json::{json, Value};

struct Kind {
    id: &'static str,
    title: &'static str,
    sub: &'static str,
    /// Can be found by itself.
    find: bool,
    /// Backed up through a dump, so changes can't be watched.
    timer: bool,
}

const KINDS: &[Kind] = &[
    Kind {
        id: "files",
        title: "Files and folders",
        sub: "Game saves, notes, documents, anything else",
        find: false,
        timer: false,
    },
    Kind {
        id: "vaultwarden",
        title: "Vaultwarden",
        sub: "Your password server",
        find: true,
        timer: false,
    },
    Kind {
        id: "forgejo",
        title: "Forgejo",
        sub: "Your git server",
        find: true,
        timer: true,
    },
    Kind {
        id: "gitea",
        title: "Gitea",
        sub: "Your git server",
        find: true,
        timer: true,
    },
    Kind {
        id: "github",
        title: "GitHub",
        sub: "Your repositories, all or the ones you pick",
        find: false,
        timer: true,
    },
    Kind {
        id: "onepassword",
        title: "1Password",
        sub: "Exports you save into a folder",
        find: false,
        timer: false,
    },
];

pub fn start(app: &Rc<App>, machine: Option<String>) {
    let f = Flow::new(app, "Protect something");
    let body = vbox(24);
    let g = group("", "");
    let (f2, m2) = (f.clone(), machine.clone());
    g.add(&go_row(
        app,
        "kind-keepass",
        "KeePass",
        "Every password database on your computers, at once",
        move |a| keepass(a, &f2, m2.clone()),
    ));
    for k in KINDS {
        let (f2, m2) = (f.clone(), machine.clone());
        g.add(&go_row(
            app,
            &format!("kind-{}", k.id),
            k.title,
            k.sub,
            move |a| {
                if k.find {
                    look(a, &f2, k, m2.clone())
                } else {
                    form(a, &f2, k, m2.clone(), None)
                }
            },
        ));
    }
    body.append(&g);
    let title = match &machine {
        Some(m) if app.computers().len() > 1 => format!("Protect something on {m}"),
        _ => "Protect something".into(),
    };
    f.swap(&title, &body);
}

fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

async fn detect(a: &Rc<App>, plugin: &str, m: &Option<String>) -> Result<Vec<Value>, String> {
    let mut v = op("detect", json!({"plugin": plugin}));
    if let Some(m) = m {
        v["machine"] = json!(m);
    }
    let t = a.back.act(v).await?;
    serde_json::from_str(&t).map_err(|e| e.to_string())
}

/// All KeePass databases: show what was found, everything ticked, protect in one go.
fn keepass(app: &Rc<App>, f: &Flow, machine: Option<String>) {
    let body = vbox(18);
    body.append(&waiting(
        "Looking for KeePass databases (.kdbx files) on your computers…",
    ));
    f.push("KeePass databases", &body);
    let (a, f) = (app.clone(), f.clone());
    gtk::glib::spawn_future_local(async move {
        let res = detect(&a, "keepassxc", &machine).await;
        clear(&body);
        let res = match res {
            Ok(r) => r,
            Err(e) => return body.append(&label(&plain(&e), &["error"])),
        };
        let g = group(
            "Found",
            "Key files kept in the same folder are included. Untick what you don't want.",
        );
        let mut picks: Vec<(String, String, gtk::CheckButton)> = vec![];
        let mut partial = false;
        let mut done = 0;
        for m in &res {
            for x in list(m, "found") {
                partial |= x["partial"] == true;
                let Some(dir) = x["dir"].as_str() else {
                    continue;
                };
                let mname = s(m, "machine");
                let already = list(&a.machine(mname)["agent"]["Status"], "items")
                    .iter()
                    .any(|i| {
                        i["plugin"] == "keepassxc" && i["stopped"] != true && {
                            let d = s(&i["cfg"], "data_dir");
                            d == dir
                                || (i["cfg"]["shallow"] != true
                                    && !d.is_empty()
                                    && std::path::Path::new(dir).starts_with(d))
                        }
                    });
                let r = row(
                    dir,
                    &format!(
                        "{} on {mname}{}",
                        s(x, "what"),
                        if already { "; protected already" } else { "" }
                    ),
                );
                let c = gtk::CheckButton::builder()
                    .active(true)
                    .sensitive(!already)
                    .valign(gtk::Align::Center)
                    .build();
                r.add_prefix(&c);
                if already {
                    done += 1;
                } else {
                    r.set_activatable_widget(Some(&c));
                    picks.push((mname.into(), dir.into(), c));
                }
                g.add(&r);
            }
        }
        if picks.is_empty() && done == 0 {
            body.append(&label("No KeePass databases found. Folders many levels deep, and drives that aren't connected, aren't searched.", &[]));
        } else {
            body.append(&g);
        }
        for m in res.iter().filter(|m| m["error"].is_string()) {
            body.append(&label(
                &format!(
                    "{} couldn't be searched: {}",
                    s(m, "machine"),
                    plain(s(m, "error"))
                ),
                &["warning"],
            ));
        }
        if partial {
            body.append(&label(
                "There was more to look through than time allowed, so there may be others.",
                &["warning"],
            ));
        }
        let err = error_line();
        if picks.is_empty() {
            if done > 0 {
                body.append(&label("All of them are protected already.", &["heading"]));
            }
        } else {
            let b = main_button(
                "keepass-go",
                &if picks.len() == 1 {
                    "Protect it".to_string()
                } else {
                    format!("Protect all {}", picks.len())
                },
            );
            body.append(&err);
            body.append(&b);
            let picks = Rc::new(picks);
            for (_, _, c) in picks.iter() {
                let (p, b) = (Rc::downgrade(&picks), b.clone());
                c.connect_toggled(move |_| {
                    let Some(p) = p.upgrade() else { return };
                    let n = p.iter().filter(|x| x.2.is_active()).count();
                    b.set_sensitive(n > 0);
                    b.set_label(&if n == p.len() && n > 1 {
                        format!("Protect all {n}")
                    } else if n == 1 {
                        "Protect it".into()
                    } else {
                        format!("Protect {n}")
                    });
                });
            }
            let (a, f, err) = (a.clone(), f.clone(), err.clone());
            b.connect_clicked(move |b| {
                b.set_sensitive(false);
                b.set_label("Protecting…");
                let mut by: std::collections::BTreeMap<String, Vec<String>> = Default::default();
                for (m, d, c) in picks.iter().filter(|x| x.2.is_active()) {
                    let _ = c;
                    by.entry(m.clone()).or_default().push(d.clone());
                }
                let (a, f, err, b) = (a.clone(), f.clone(), err.clone(), b.clone());
                gtk::glib::spawn_future_local(async move {
                    let (mut added, mut bad) = (0, vec![]);
                    for (m, dirs) in by {
                        match a
                            .back
                            .act(op("protect-keepass", json!({"machine": m, "paths": dirs})))
                            .await
                        {
                            Ok(t) => {
                                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                                added += list(&v, "added").len();
                                bad.extend(list(&v, "failed").iter().map(|x| {
                                    format!("{}: {}", s(x, "machine"), plain(s(x, "why")))
                                }));
                            }
                            Err(e) => bad.push(format!("{m}: {}", plain(&e))),
                        }
                    }
                    a.refresh();
                    if bad.is_empty() {
                        f.close();
                        a.toast(&format!(
                            "{} protected. The first backups are being made.",
                            n_of(added, "KeePass folder is", "KeePass folders are")
                        ));
                    } else {
                        b.set_label("Try again");
                        b.set_sensitive(true);
                        show_error(&err, &bad.join("\n"));
                    }
                });
            });
        }
        // Somewhere it doesn't look by itself.
        let more = group("", "");
        let (f2, m2) = (f.clone(), machine.clone());
        more.add(&go_row(
            &a,
            "keepass-other",
            "A folder that isn't listed",
            "Choose where the database is",
            move |a| {
                static K: Kind = Kind {
                    id: "keepassxc",
                    title: "KeePass",
                    sub: "",
                    find: false,
                    timer: false,
                };
                form(a, &f2, &K, m2.clone(), None)
            },
        ));
        body.append(&more);
    });
}

fn look(app: &Rc<App>, f: &Flow, k: &'static Kind, machine: Option<String>) {
    let body = vbox(18);
    body.append(&waiting(&format!(
        "Looking for {} on {}…",
        k.title,
        machine.as_deref().unwrap_or("your computers")
    )));
    f.push(k.title, &body);
    let (a, f) = (app.clone(), f.clone());
    gtk::glib::spawn_future_local(async move {
        let res = detect(&a, k.id, &machine).await.unwrap_or_default();
        clear(&body);
        let mut found: Vec<Value> = vec![];
        for m in &res {
            for x in list(m, "found") {
                let mut x = x.clone();
                x["machine"] = m["machine"].clone();
                found.push(x);
            }
        }
        if !found.is_empty() {
            let g = group("Found", "");
            for x in found {
                let where_ = [s(&x, "machine"), s(&x, "dir")]
                    .iter()
                    .filter(|t| !t.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join(", ");
                let (f2, m) = (f.clone(), Some(s(&x, "machine").to_string()));
                let what = s(&x, "what").to_string();
                g.add(&go_row(&a, "found", &what, &where_, move |a| {
                    form(a, &f2, k, m.clone(), Some(x.clone()))
                }));
            }
            body.append(&g);
        } else {
            let down: Vec<&str> = res
                .iter()
                .filter(|m| m["error"].is_string())
                .map(|m| s(m, "machine"))
                .collect();
            body.append(&label(
                &format!(
                    "{} wasn't found on {}.{}",
                    k.title,
                    machine.as_deref().unwrap_or("your computers"),
                    if down.is_empty() {
                        String::new()
                    } else {
                        format!(" {} couldn't be asked.", down.join(", "))
                    }
                ),
                &["heading"],
            ));
            body.append(&label("If it runs on another server or in its own container, add that one first; it's looked for there next.", &["dim-label"]));
        }
        let g = group("", "");
        let f2 = f.clone();
        g.add(&go_row(
            &a,
            "add-there",
            "Add the computer it runs on",
            "One command to paste there",
            move |a| {
                f2.close();
                super::devices::add_computer(a, Some(k.id))
            },
        ));
        let (f2, m2) = (f.clone(), machine.clone());
        g.add(&go_row(
            &a,
            "manual",
            "I know where it is",
            "Say which folder or container",
            move |a| form(a, &f2, k, m2.clone(), None),
        ));
        body.append(&g);
    });
}

/// After adding a computer for some app: carry on looking for it there.
pub fn carry_on(app: &Rc<App>, kind: &str, machine: &str) {
    match KINDS.iter().find(|k| k.id == kind) {
        Some(k) => {
            let f = Flow::new(app, "Protect something");
            look(app, &f, k, Some(machine.to_string()));
        }
        None => start(app, Some(machine.to_string())),
    }
}

fn form(app: &Rc<App>, f: &Flow, k: &'static Kind, machine: Option<String>, found: Option<Value>) {
    let body = vbox(18);
    let comps = app.computers();
    let fv = found.clone().unwrap_or(Value::Null);
    let g = group("", "");
    let server = app.server();
    // GitHub isn't on any computer of yours, so the one that is always on fetches it.
    let preferred = machine.as_ref().or((k.id == "github").then_some(&server));
    let at = preferred
        .and_then(|m| comps.iter().position(|c| c == m))
        .unwrap_or(0);
    let labels: Vec<String> = comps
        .iter()
        .map(|c| {
            if *c == server {
                format!("{c} (your server)")
            } else {
                c.clone()
            }
        })
        .collect();
    let which = combo(
        "On",
        &labels.iter().map(String::as_str).collect::<Vec<_>>(),
        at,
    );
    if comps.len() > 1 && found.is_none() {
        g.add(&which);
    }
    let pick_m = {
        let (w, comps, fixed) = (
            which.clone(),
            comps.clone(),
            found.as_ref().and(machine.clone()),
        );
        move || {
            fixed
                .clone()
                .or_else(|| comps.get(w.selected() as usize).cloned())
                .unwrap_or_default()
        }
    };
    let is_local = app.machine(&pick_m())["local"] == true;

    let paths = if k.id == "files" {
        let (w, t) = lines_field("Files and folders, one per line", "paths", "");
        let t2 = t.clone();
        let b = folder_button(app, "Add a folder", move |p| {
            let b = t2.buffer();
            let mut e = b.end_iter();
            b.insert(
                &mut e,
                &format!("{}{p}", if b.char_count() > 0 { "\n" } else { "" }),
            );
        });
        b.set_icon_name("folder-new-symbolic");
        b.set_halign(gtk::Align::Start);
        b.set_label("Add a folder…");
        b.remove_css_class("flat");
        b.set_visible(is_local);
        let (a, b2, comps) = (app.clone(), b.clone(), comps.clone());
        which.connect_selected_notify(move |w| {
            b2.set_visible(
                comps
                    .get(w.selected() as usize)
                    .is_some_and(|m| a.machine(m)["local"] == true),
            )
        });
        w.append(&b);
        body.append(&w);
        Some(t)
    } else {
        None
    };
    let dir = matches!(k.id, "vaultwarden" | "onepassword" | "keepassxc").then(|| {
        let e = entry(
            match k.id {
                "vaultwarden" => "Its data folder",
                "keepassxc" => "Folder the database is in",
                _ => "Folder you save exports to",
            },
            if found.is_some() {
                s(&fv, "dir")
            } else if k.id == "vaultwarden" {
                "/var/lib/vaultwarden"
            } else {
                ""
            },
        );
        e.set_widget_name("dir");
        if is_local {
            let e2 = e.clone();
            e.add_suffix(&folder_button(app, "Choose a folder", move |p| {
                e2.set_text(&p)
            }));
        }
        g.add(&e);
        e
    });
    let gh = (k.id == "github").then(|| {
        let (a, t) = (entry("Account or organisation", ""), adw::PasswordEntryRow::builder().title("Token (optional)").build());
        a.set_widget_name("account");
        g.add(&a);
        g.add(&t);
        g.set_description(Some("A token is needed for private repositories. Make a fine-grained one on GitHub (Settings, Developer settings) with read-only access to Contents. It stays on that computer and is never in the backup."));
        let pick_m = pick_m.clone();
        let repos = RepoPicker::new(
            app,
            &a,
            &t,
            move || op("github-repos", json!({"machine": pick_m()})),
            None,
        );
        (a, t, repos)
    });
    if found.is_some() {
        body.prepend(&label(
            &format!(
                "{} on {}. It's backed up {}, and friends keep encrypted copies.",
                s(&fv, "what"),
                pick_m(),
                if k.timer {
                    "every hour"
                } else {
                    "shortly after anything changes"
                }
            ),
            &[],
        ));
    }
    body.append(&g);
    if let Some((_, _, repos)) = &gh {
        body.append(&repos.group);
    }

    let more = adw::ExpanderRow::builder().title("More options").build();
    let name = entry(
        "Name",
        &app.free_name(if k.id == "keepassxc" { "keepass" } else { k.id }),
    );
    more.add_row(&name);
    let mut times: Vec<(&str, &str)> = vec![];
    if !k.timer {
        times.push(("Shortly after something changes", "change"));
    }
    times.extend([
        ("Every hour", "1h"),
        ("Every 6 hours", "6h"),
        ("Once a day", "1d"),
        ("Only when I press the button", ""),
    ]);
    let when = combo(
        "Back up",
        &times.iter().map(|t| t.0).collect::<Vec<_>>(),
        (k.id == "github") as usize,
    );
    more.add_row(&when);
    let docker = s(&fv, "docker").to_string();
    let git = matches!(k.id, "forgejo" | "gitea");
    let target = entry(
        "Container, if it runs in one (docker:name or lxc:name)",
        &if git && !docker.is_empty() {
            format!("docker:{docker}")
        } else {
            String::new()
        },
    );
    if !matches!(k.id, "github" | "files") {
        more.add_row(&target);
    }
    let repos = git.then(|| {
        let c = combo(
            "How much",
            &[
                "The latest version of every branch (small)",
                "Everything, with all history",
            ],
            0,
        );
        more.add_row(&c);
        c
    });
    let db = (k.id == "vaultwarden").then(|| {
        let c = combo(
            "Database",
            &["SQLite (the usual)", "PostgreSQL", "MySQL or MariaDB"],
            0,
        );
        more.add_row(&c);
        c
    });
    let mg = group("", "");
    mg.add(&more);
    body.append(&mg);
    let (err, b) = (error_line(), main_button("add-go", "Protect it"));
    body.append(&err);
    body.append(&b);
    f.push(k.title, &body);

    let (a, f) = (app.clone(), f.clone());
    b.connect_clicked(move |b| {
        let m = pick_m();
        if m.is_empty() {
            return show_error(&err, "This computer isn't ready yet. Try again in a moment.");
        }
        let e = times[when.selected() as usize].1;
        let typed = target.text().trim().to_string();
        let mut v = op(
            "add-item",
            json!({"machine": m, "name": name.text().trim(), "plugin": k.id, "every": if e == "change" { "1d" } else { e }, "watch": e == "change", "target": typed}),
        );
        if let Some(t) = &paths {
            let l = lines_of(t);
            if l.is_empty() {
                return show_error(&err, "Say which files or folders.");
            }
            v["paths"] = json!(l);
        }
        if let Some(d) = &dir {
            if d.text().trim().is_empty() {
                return show_error(&err, "Say which folder.");
            }
            v["path"] = json!(d.text().trim());
        }
        if let Some((acc, tok, repos)) = &gh {
            let acc = acc.text().trim().trim_start_matches('@').to_string();
            if acc.is_empty() {
                return show_error(&err, "Type the GitHub account or organisation.");
            }
            v["github_account"] = json!(acc);
            v["github_token"] = json!(tok.text().trim());
            match repos.value() {
                Ok(r) => v["github_repos"] = json!(r),
                Err(e) => return show_error(&err, e),
            }
        }
        if !docker.is_empty() && !git && typed.is_empty() {
            v["docker"] = json!(docker);
        }
        if let Some(r) = &repos {
            v["repos"] = json!(if r.selected() == 1 { "full" } else { "" });
        }
        if let Some(d) = &db {
            v["plugin"] = json!(["vaultwarden", "vaultwarden-postgres", "vaultwarden-mysql"][d.selected() as usize]);
        }
        b.set_sensitive(false);
        err.set_visible(false);
        let (f, b, err, item) = (f.clone(), b.clone(), err.clone(), name.text().trim().to_string());
        a.run("add-item", v, move |a, r| match r {
            Ok(t) => {
                f.close();
                if t.contains("restore") || t.contains("Restore") || t.contains("waits") {
                    a.tell("Found an earlier backup", &t);
                    return;
                }
                a.toast(&format!("{item} is protected. Making the first backup…"));
                let i2 = item.clone();
                a.run(&format!("backup:{m}:{item}"), op("backup", json!({"machine": m, "item": item})), move |a, r| {
                    if let Err(e) = r {
                        a.tell(&format!("The first backup of {i2} didn't work"), &e);
                    }
                });
            }
            Err(e) => {
                b.set_sensitive(true);
                show_error(&err, &e);
            }
        });
    });
}
