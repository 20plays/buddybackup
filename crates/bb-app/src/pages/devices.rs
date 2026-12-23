//! The owner's machines: devices that manage everything, and computers that are backed up.

use super::*;
use crate::{is_server, op};
use gtk::Widget;
use serde_json::{json, Value};
use std::time::Duration;

pub fn draw(app: &Rc<App>, d: &Value) -> Vec<Widget> {
    let mut out: Vec<Widget> = vec![];
    let srv = app.server();
    let now = d["now"].as_u64().unwrap_or(0);

    let g = group(
        "Devices in control",
        "Each of these can manage your server and everything you protect.",
    );
    g.set_header_suffix(Some(&app.button(
        "add-device",
        "Add a device",
        "",
        add_device,
    )));
    let devs = list(&d["fleet"], "devices");
    for x in devs {
        let me = x["me"] == true;
        let r = row(
            s(x, "name"),
            &if me {
                "The one you're using".into()
            } else {
                x["last_seen"]
                    .as_u64()
                    .map(|t| format!("Last used {}", ago(now.saturating_sub(t))))
                    .unwrap_or_else(|| "Not used yet".into())
            },
        );
        r.add_prefix(&icon("computer-symbolic", ""));
        if !me {
            r.add_suffix(&forget_button(app, s(x, "id"), s(x, "name"), &srv, "It can no longer see or manage anything. Its own files aren't touched. If it was lost or stolen, do this first."));
        }
        g.add(&r);
    }
    if devs.is_empty() {
        g.add(&row(
            "Your server has to say",
            &d["fleet_error"]
                .as_str()
                .map(plain)
                .unwrap_or_else(|| "Asking it which devices it knows…".into()),
        ));
    }
    out.push(g.upcast());

    let g = group(
        "Computers",
        "Your server keeps the backups; the others send theirs to it.",
    );
    g.set_header_suffix(Some(&app.button(
        "add-computer",
        "Add a computer",
        "",
        |a| add_computer(a, None),
    )));
    for m in list(d, "machines") {
        g.add(&computer(app, m, &srv));
    }
    out.push(g.upcast());
    if let Some(g) = standby(app, d) {
        out.push(g.upcast());
    }
    if let Some(g) = extras(app) {
        out.push(g.upcast());
    }
    if let Some(g) = super::home::take_over(app, d) {
        out.push(g.upcast());
    } else if d["not_replacing"].as_u64().unwrap_or(0) > 0 {
        let g = group("", "");
        let r = row(
            "Replacing an earlier computer after all?",
            "You said this one isn't. Home can ask again.",
        );
        r.add_suffix(&app.button("ask-replacing", "Ask again", "", |a| {
            a.go("ask-replacing", op("ask-replacing", json!({})))
        }));
        g.add(&r);
        out.push(g.upcast());
    }

    let g = group("Updates", "Every computer installs new releases by itself, at its own time. Only releases signed with Buddybackup's own key are accepted.");
    let latest = d["controller"]["latest"].as_str();
    let r = row(
        &latest
            .map(|l| format!("Newest release: {l}"))
            .unwrap_or_else(|| "Newest release not known yet".into()),
        &format!("This app is {}", s(&d["controller"], "version")),
    );
    r.add_suffix(&app.button("check", "Check now", "", |a| {
        a.go("check", op("check", json!({})))
    }));
    if list(d, "machines")
        .iter()
        .any(|m| m["relation"] == "behind")
    {
        r.add_suffix(
            &app.button("update-all", "Update all", "suggested-action", |a| {
                a.go("update-all", op("update-all", json!({})))
            }),
        );
    }
    g.add(&r);
    out.push(g.upcast());
    out
}

fn forget_button(
    app: &Rc<App>,
    id: &str,
    name: &str,
    srv: &str,
    what: &'static str,
) -> gtk::Button {
    let bid = format!("forget:{name}");
    let v = op("forget", json!({"machine": srv, "arg": id}));
    let (n, b2) = (name.to_string(), bid.clone());
    app.button(&bid, "Remove", "flat", move |a| {
        let (v, id) = (v.clone(), b2.clone());
        a.confirm(&format!("Remove {n}?"), what, "Remove", true, move |a| {
            a.go(&id, v)
        })
    })
}

fn computer(app: &Rc<App>, m: &Value, srv: &str) -> adw::ExpanderRow {
    let name = s(m, "name");
    let r = adw::ExpanderRow::builder().use_markup(false).build();
    r.set_title(name);
    r.set_widget_name(&format!("computer-{name}"));
    r.set_subtitle_lines(0);
    let server = is_server(m) || name == srv;
    let items = list(&m["agent"]["Status"], "items")
        .iter()
        .filter(|i| i["stopped"] != true)
        .count();
    let mut parts = vec![];
    if let Some(e) = m["error"].as_str() {
        parts.push(format!("Can't be reached: {}", plain(e)));
    } else if m["info"].is_null() {
        parts.push("Asking it…".into());
    } else {
        if m["local"] == true && name != "this computer" {
            parts.push("This computer".into());
        }
        if server {
            parts.push("Your server".into());
        }
        if m["agent"]["Status"].is_object() {
            parts.push(if items == 0 {
                "nothing protected yet".into()
            } else {
                format!("{} protected", n_of(items, "thing", "things"))
            });
        }
        parts.push(format!(
            "version {}{}",
            s(&m["info"], "version"),
            if m["relation"] == "behind" {
                ", update available"
            } else {
                ""
            }
        ));
    }
    r.set_subtitle(&parts.join(" · "));
    r.add_prefix(&icon(
        if server {
            "network-server-symbolic"
        } else {
            "computer-symbolic"
        },
        if m["error"].is_string() {
            "warning"
        } else {
            ""
        },
    ));

    if m["agent"]["Status"].is_object() {
        let n = name.to_string();
        r.add_row(&go_row(
            app,
            "protect-on",
            "Protect something on it",
            "",
            move |a| super::protect::start(a, Some(n.clone())),
        ));
    }
    if let Some(t) = m["info"]["auto"]["note"].as_str() {
        r.add_row(&row("Updates", &plain(t)));
    }
    let id = format!("update:{name}");
    if m["relation"] == "behind" && m["info"]["can_update"] == true {
        let x = row(
            "Update it now",
            "Takes a minute; it goes back by itself if the new version doesn't start",
        );
        let (v, i2) = (op("update", json!({"machine": name})), id.clone());
        x.add_suffix(&app.button(&id, "Update", "", move |a| a.go(&i2, v.clone())));
        r.add_row(&x);
    }
    if let Some(p) = m["info"]["previous"].as_str() {
        let x = row(
            &format!("Go back to version {p}"),
            "If the current one gives trouble",
        );
        let (id, v) = (
            format!("rollback:{name}"),
            op("rollback", json!({"machine": name})),
        );
        let (i2, n) = (id.clone(), name.to_string());
        x.add_suffix(&app.button(&id, "Go back", "", move |a| {
            let (v, i2) = (v.clone(), i2.clone());
            a.confirm(
                &format!("Put the earlier version back on {n}?"),
                "It restarts. Its backups and settings stay.",
                "Go back",
                false,
                move |a| a.go(&i2, v),
            )
        }));
        r.add_row(&x);
    }
    if name == srv && m["error"].is_string() {
        r.add_row(&go_row(
            app,
            "reconnect",
            "Connect to it again",
            "With your 24 words, or a code",
            super::welcome::reconnect,
        ));
    }
    // Its name in the app: saved with the tick in the row.
    let e = entry("Name", name);
    e.set_show_apply_button(true);
    let (a, old) = (app.clone(), name.to_string());
    e.connect_apply(move |e| {
        gtk::prelude::GtkWindowExt::set_focus(&a.win, gtk::Widget::NONE);
        a.go(
            "rename",
            op(
                "rename-machine",
                json!({"machine": old, "name": e.text().trim()}),
            ),
        )
    });
    r.add_row(&e);
    if m["local"] != true && name != srv {
        let x = row(
            "Remove it",
            "For a computer or container you no longer have",
        );
        x.add_suffix(&forget_button(
            app,
            s(m, "id"),
            name,
            srv,
            "It can't back up any more. The backups it made stay on your server.",
        ));
        r.add_row(&x);
    }
    r
}

/// The main server can't be reached: the extras that could take over right now.
pub fn standby(app: &Rc<App>, d: &Value) -> Option<adw::PreferencesGroup> {
    let known = list(d, "standby");
    if known.is_empty() {
        return None;
    }
    let g = group(
        "Your server can't be reached",
        "An extra server takes over by itself after about five minutes. If you know the main one is down, don't wait. It takes its place back when it returns.",
    );
    for x in known {
        let r = row(s(x, "name"), "Has a copy of your server");
        r.add_prefix(&icon("network-server-symbolic", ""));
        let (id, name) = (s(x, "id").to_string(), s(x, "name").to_string());
        r.add_suffix(&app.button(
            &format!("extra-take-over:{name}"),
            "Take over now",
            "suggested-action",
            move |a| a.go("extra-take-over", op("extra-take-over", json!({"arg": id}))),
        ));
        g.add(&r);
    }
    Some(g)
}

/// Other computers of yours with a full copy of your server, ready to stand in for it.
fn extras(app: &Rc<App>) -> Option<adw::PreferencesGroup> {
    let srv = app.server();
    let node = app.machine(&srv)["node"].clone();
    if !node.is_object() {
        return None;
    }
    let g = group(
        "Extra servers",
        "Another computer of yours that stays on keeps a full copy of your server. If your server goes away, it stands in until the server is back.",
    );
    if node["standing_in"].as_bool() == Some(true) {
        let r = row(
            "An extra server is standing in",
            "Your main server takes its place back when it returns. If it never will, keep this one.",
        );
        let srv = srv.clone();
        r.add_suffix(&app.button("extra-keep", "Keep this one", "", move |a| {
            let v = op("extra-keep", json!({"machine": srv}));
            a.confirm(
                "Make the stand-in your server for good?",
                "If the old server comes back it becomes an extra copy, and no longer backs up apps of its own.",
                "Keep this one",
                true,
                move |a| a.go("extra-keep", v),
            )
        }));
        g.add(&r);
    }
    g.set_header_suffix(Some(&app.button(
        "add-extra",
        "Add an extra server",
        "",
        add_extra,
    )));
    for x in list(&node, "extras") {
        let r = row(
            s(x, "name"),
            &x["copied_secs"]
                .as_u64()
                .map(|t| format!("Last copied {}", ago(t)))
                .unwrap_or_else(|| "Hasn't copied anything yet".into()),
        );
        r.add_prefix(&icon("network-server-symbolic", ""));
        let (id, name) = (s(x, "id").to_string(), s(x, "name").to_string());
        let srv = srv.clone();
        r.add_suffix(
            &app.button(&format!("extra-remove:{name}"), "Remove", "", move |a| {
                let v = op("extra-remove", json!({"machine": srv, "arg": id}));
                a.confirm(
                &format!("Stop copying to {name}?"),
                "It keeps your key and what it already copied, so wipe it if you don't trust it.",
                "Remove",
                true,
                move |a| a.go("extra-remove", v),
            )
            }),
        );
        g.add(&r);
    }
    Some(g)
}

fn add_extra(app: &Rc<App>) {
    let v = op("extra-code", json!({"machine": app.server()}));
    app.run("extra-code", v, |a, r| match r {
        Ok(cmd) => {
            let b = vbox(14);
            b.append(&label("Run this on the other computer. It should be one that stays on, and one you control: it gets your key.", &[]));
            b.append(&code_box(cmd.trim()));
            b.append(&label("It works once, within a day.", &["dim-label"]));
            a.dialog("Add an extra server", &b, 540);
        }
        Err(e) => a.tell("That didn't work", &e),
    });
}

fn add_device(app: &Rc<App>) {
    let v = op("add-device", json!({"machine": app.server()}));
    app.run("add-device", v, |a, r| match r {
        Ok(t) => {
            let b = vbox(14);
            b.append(&label("1. Install Buddybackup on the other computer:", &["heading"]));
            b.append(&code_box(&format!("curl -fsSL {} | sh", s(&a.data.borrow(), "install_url"))));
            b.append(&label("2. When it opens, choose “I already use Buddybackup” and paste this code:", &["heading"]));
            b.append(&code_box(t.trim()));
            b.append(&label("The code works once and only for a day. Whoever has it can manage your backups, so don't post it anywhere.", &["dim-label"]));
            a.dialog("Add a device", &b, 540);
        }
        Err(e) => a.tell("That didn't work", &e),
    });
}

/// A server or container to back up from: one command, then it shows up by itself.
pub fn add_computer(app: &Rc<App>, then: Option<&'static str>) {
    let srv = app.server();
    let f = Flow::new(app, "Add a computer");
    let body = vbox(18);
    body.append(&waiting("Making the command…"));
    f.swap("Add a computer", &body);
    let a = app.clone();
    gtk::glib::spawn_future_local(async move {
        let r = a
            .back
            .act(op("machine-command", json!({"machine": srv, "arg": ""})))
            .await;
        while let Some(c) = body.first_child() {
            body.remove(&c);
        }
        let cmd = match r {
            Ok(t) => t,
            Err(e) => return body.append(&label(&plain(&e), &["error"])),
        };
        body.append(&label("Run this as root on that computer, or inside the container. It installs Buddybackup and starts it at boot. It works once, within a day.", &[]));
        body.append(&code_box(&cmd));
        let w = waiting("Waiting for it to connect. This carries on by itself.");
        body.append(&w);
        let Some(code) = cmd
            .split("--node ")
            .nth(1)
            .and_then(|c| c.split_whitespace().next())
            .map(String::from)
        else {
            return;
        };
        let say = w.last_child().and_downcast::<gtk::Label>().unwrap();
        while f.open() {
            gtk::glib::timeout_future(Duration::from_secs(3)).await;
            match a
                .back
                .act(op("machine-joined", json!({"machine": srv, "arg": code})))
                .await
            {
                Ok(t) => {
                    let v: Value = serde_json::from_str(&t).unwrap_or_default();
                    if v["old"] == true {
                        w.set_visible(false);
                        body.append(&by_code(&a, &f));
                        return;
                    }
                    if let Some(n) = v["name"].as_str() {
                        a.refresh();
                        f.close();
                        a.toast(&format!("{n} is added"));
                        // Its details arrive with the next overview.
                        gtk::glib::timeout_future(Duration::from_secs(2)).await;
                        super::protect::carry_on(&a, then.unwrap_or(""), n);
                        return;
                    }
                }
                Err(e) => say.set_label(&format!("It's connecting… ({})", plain(&e))),
            }
        }
    });
}

/// A server from before it could tell us who connected: the computer prints a code instead.
fn by_code(app: &Rc<App>, f: &Flow) -> gtk::Box {
    let b = vbox(12);
    let g = group("When it's done, it prints a code", "");
    let (c, n) = (
        entry("Code (starts with bbenr1-)", ""),
        entry("What do you call it?", ""),
    );
    g.add(&c);
    g.add(&n);
    let (go, err) = (main_button("enroll-go", "Add computer"), error_line());
    b.append(&g);
    b.append(&err);
    b.append(&go);
    let (a, f) = (app.clone(), f.clone());
    go.connect_clicked(move |_| {
        let (f, err) = (f.clone(), err.clone());
        a.run(
            "enroll",
            op(
                "enroll",
                json!({"ticket": c.text().trim(), "name": n.text().trim(), "addr": ""}),
            ),
            move |a, r| match r {
                Ok(_) => {
                    f.close();
                    a.toast("Added");
                }
                Err(e) => show_error(&err, &e),
            },
        );
    });
    b
}
