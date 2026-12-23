//! Settings: few, and each saved as it is changed.

use super::*;
use crate::op;
use gtk::Widget;
use serde_json::{json, Value};

pub fn draw(app: &Rc<App>, d: &Value) -> Vec<Widget> {
    let mut out: Vec<Widget> = vec![];
    let ms: Vec<&Value> = list(d, "machines")
        .iter()
        .filter(|m| m["info"]["settings"].is_object())
        .collect();
    let set = |m: &Value| m["info"]["settings"].clone();

    let g = group("Alerts", "A message when a backup keeps failing, waits for a decision, or a friend's server has been away for a day. This desktop also shows a notification.");
    let url = ms
        .iter()
        .find_map(|m| set(m)["alert_url"].as_str().map(String::from))
        .unwrap_or_default();
    let e = entry(
        "Send them to (an ntfy.sh topic or any address that takes a posted message)",
        &url,
    );
    e.set_show_apply_button(true);
    let a = app.clone();
    e.connect_apply(move |e| {
        gtk::prelude::GtkWindowExt::set_focus(&a.win, gtk::Widget::NONE);
        a.go(
            "alert-url",
            op("settings-all", json!({"alert_url": e.text().trim()})),
        )
    });
    g.add(&e);
    let r = row("Try it", "Sends a test message from your computers");
    r.add_suffix(&app.button("test-alert", "Send a test", "", |a| {
        a.go("test-alert", op("test-alert", json!({})))
    }));
    g.add(&r);
    out.push(g.upcast());

    let g = group("Updates", "");
    let on = !ms.is_empty() && ms.iter().all(|m| set(m)["auto_update"] == true);
    let sw = adw::SwitchRow::builder()
        .title("Install new versions automatically")
        .subtitle("On all your computers, each at its own time within 12 hours. A version that won't start is undone.")
        .active(on)
        .sensitive(!app.is_busy("auto"))
        .build();
    let a = app.clone();
    sw.connect_active_notify(move |s| {
        a.go(
            "auto",
            op("settings-all", json!({"auto_update": s.is_active()})),
        )
    });
    g.add(&sw);
    out.push(g.upcast());

    for m in ms.iter().filter(|m| set(m)["quota_bytes"].is_u64()) {
        let (name, st) = (s(m, "name").to_string(), set(m));
        let g = group("Your server", "");
        let gb = st["quota_bytes"].as_u64().unwrap_or(0) as f64 / 1e9;
        let copies = st["copies"].as_u64().unwrap_or(2);
        let q = adw::SpinRow::with_range(0.0, 100_000.0, 1.0);
        q.set_title("Space each friend may use on it (GB)");
        q.set_digits(if gb.fract() > 0.0 { 1 } else { 0 });
        q.set_value(gb);
        let c = adw::SpinRow::with_range(1.0, 5.0, 1.0);
        c.set_title("Copies of each of your things at friends");
        c.set_subtitle("More copies survive more friends leaving, but use more of their space");
        c.set_value(copies as f64);
        g.add(&q);
        g.add(&c);
        let save = app.button("save-server", "Save", "", {
            let (q, c) = (q.clone(), c.clone());
            move |a| {
                if let Some(b) = crate::drive::find(a.nav.upcast_ref(), "unsaved") {
                    b.set_widget_name("save-server");
                }
                gtk::prelude::GtkWindowExt::set_focus(&a.win, gtk::Widget::NONE);
                a.go(
                    "save-server",
                    op(
                        "settings",
                        json!({"machine": name, "quota_gb": q.value(), "copies": c.value() as u64}),
                    ),
                )
            }
        });
        save.set_sensitive(false);
        q.set_widget_name("space");
        for r in [&q, &c] {
            let (b, q, c) = (save.clone(), q.clone(), c.clone());
            r.connect_value_notify(move |_| {
                let changed = (q.value() - gb).abs() > 0.01 || c.value() as u64 != copies;
                b.set_sensitive(changed);
                b.set_widget_name(if changed { "unsaved" } else { "save-server" });
            });
        }
        g.set_header_suffix(Some(&save));
        out.push(g.upcast());
    }

    let g = group("Getting back in", "If you reset or lose this computer: install Buddybackup again, choose “I already use Buddybackup”, and type your 24 words. Another device you've added can also make a code for it.");
    let r = row(
        "Your 24 words",
        if d["onboarding"]["phrase_pending"] == true {
            "Not written down yet"
        } else {
            "You said you wrote them down. For safety they aren't kept anywhere, so they can't be shown again."
        },
    );
    if d["onboarding"]["phrase_pending"] == true {
        r.add_suffix(&app.button(
            "phrase",
            "Show them",
            "suggested-action",
            super::welcome::words,
        ));
    }
    g.add(&r);
    g.add(&go_row(
        app,
        "more-devices",
        "Devices in control",
        &match list(&d["fleet"], "devices").len() {
            0 => "Your server has to say".into(),
            1 => "Only this one. A second device is a second way in.".to_string(),
            n => format!("{n} devices"),
        },
        |a| a.open("devices"),
    ));
    out.push(g.upcast());
    out
}
