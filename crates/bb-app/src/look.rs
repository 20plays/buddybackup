//! Small shared pieces: words for times and sizes, and the few widgets every page uses.

use adw::prelude::*;
use gtk::glib;
use serde_json::Value;

/// What the app adds to the platform's own style: the chain of places a backup is kept in.
/// A solid tag is a copy that is there; a dashed one is a copy that is missing.
pub const CSS: &str = "
.place { border-radius: 6px; padding: 2px 8px; font-size: 0.86em; border: 1px solid transparent; }
.place.have { background: alpha(currentColor, 0.10); }
.place.missing { border: 1px dashed alpha(currentColor, 0.45); color: alpha(currentColor, 0.75); }
.link-line { min-width: 10px; min-height: 1px; background: alpha(currentColor, 0.35); }
.verdict-title { font-weight: 800; font-size: 1.6em; }
.code { font-family: monospace; padding: 12px; border-radius: 9px; background: alpha(currentColor, 0.07); }
.word { padding: 6px 4px; }
.num { font-feature-settings: 'tnum'; }
";

pub fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

pub fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v[k].as_array().map_or(&[], |a| a.as_slice())
}

pub fn ago(secs: u64) -> String {
    match secs {
        0..=89 => "just now".into(),
        90..=5399 => format!("{} minutes ago", (secs + 30) / 60),
        5400..=129_599 => match (secs + 1800) / 3600 {
            1 => "1 hour ago".into(),
            h => format!("{h} hours ago"),
        },
        _ => format!("{} days ago", (secs + 43200) / 86400),
    }
}

pub fn size(b: u64) -> String {
    glib::format_size(b).to_string()
}

/// How far a transfer (`done` of `total` bytes) is: a bar, and the same in words.
pub fn transfer(v: &Value) -> Option<(f64, String)> {
    let (done, total) = (v["done"].as_u64()?, v["total"].as_u64().filter(|t| *t > 0)?);
    Some((
        done.min(total) as f64 / total as f64,
        format!("{} of {}", size(done), size(total)),
    ))
}

/// "1 backup, 125 MB; the last one arrived 2 hours ago", for what a friend keeps here.
pub fn kept(p: &Value, now: u64) -> String {
    let n = p["keeping"].as_u64().unwrap_or(0) as usize;
    if n == 0 {
        return "nothing yet".into();
    }
    let mut t = n_of(n, "backup", "backups");
    // A server from before 0.6.2 only says how many.
    if let Some(b) = p["kept_bytes"].as_u64().filter(|b| *b > 0) {
        t += &format!(", {}", size(b));
    }
    if let Some(at) = p["kept_at"].as_u64() {
        t += &format!("; the last one arrived {}", ago(now.saturating_sub(at)));
    }
    t
}

pub fn n_of(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Error texts from deeper down, in the words the app uses.
pub fn plain(t: &str) -> String {
    let t = t
        .replace("the agent didn't answer", "it didn't answer")
        .replace("couldn't reach the agent", "it can't be reached")
        .replace("the node", "your server")
        .replace("that agent", "that computer")
        .replace("this agent", "that computer")
        .replace('`', "");
    // The transport's own explanation helps nobody here.
    match t.find(": No addressing information") {
        Some(i) => t[..i].to_string(),
        None => t,
    }
}

pub fn label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .css_classes(classes.iter().map(|c| c.to_string()).collect::<Vec<_>>())
        .build()
}

pub fn row(title: &str, subtitle: &str) -> adw::ActionRow {
    let r = adw::ActionRow::builder().use_markup(false).build();
    r.set_title(title);
    r.set_subtitle(subtitle);
    r.set_subtitle_lines(0);
    r
}

pub fn group(title: &str, about: &str) -> adw::PreferencesGroup {
    let g = adw::PreferencesGroup::new();
    g.set_title(&glib::markup_escape_text(title));
    if !about.is_empty() {
        g.set_description(Some(&glib::markup_escape_text(about)));
    }
    g
}

pub fn icon(name: &str, class: &str) -> gtk::Image {
    let i = gtk::Image::from_icon_name(name);
    if !class.is_empty() {
        i.add_css_class(class);
    }
    i
}

/// Icon and colour for a verdict. The words beside it always say the same.
pub fn level_icon(level: &str) -> (&'static str, &'static str) {
    match level {
        "ok" => ("bb-safe-symbolic", "success"),
        "working" => ("bb-working-symbolic", "accent"),
        "partial" => ("bb-partly-symbolic", "warning"),
        "warn" => ("bb-attention-symbolic", "warning"),
        _ => ("bb-unsafe-symbolic", "error"),
    }
}

pub fn vbox(gap: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, gap)
}

pub fn hbox(gap: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, gap)
}

pub fn entry(title: &str, text: &str) -> adw::EntryRow {
    let e = adw::EntryRow::builder().use_markup(false).build();
    e.set_title(title);
    e.set_text(text);
    e
}

pub fn combo(title: &str, choices: &[&str], selected: usize) -> adw::ComboRow {
    let c = adw::ComboRow::builder().use_markup(false).build();
    c.set_title(title);
    c.set_model(Some(&gtk::StringList::new(choices)));
    c.set_selected(selected as u32);
    c
}

/// Text to copy: selectable, with a button that says it worked.
pub fn code_box(text: &str) -> gtk::Box {
    let b = vbox(8);
    let l = label(text, &["code"]);
    l.set_selectable(true);
    // Selected with the mouse or copied with the button; not grabbed by the dialog's first focus.
    l.set_focusable(false);
    l.set_wrap_mode(gtk::pango::WrapMode::Char);
    let at = gtk::pango::AttrList::new();
    at.insert(gtk::pango::AttrInt::new_insert_hyphens(false)); // a command must stay exact
    l.set_attributes(Some(&at));
    let c = gtk::Button::with_label("Copy");
    c.set_halign(gtk::Align::Start);
    c.set_widget_name("copy");
    let t = text.to_string();
    c.connect_clicked(move |c| {
        c.clipboard().set_text(&t);
        c.set_label("Copied");
        let c = c.clone();
        glib::timeout_add_seconds_local_once(2, move || c.set_label("Copy"));
    });
    b.append(&l);
    b.append(&c);
    b
}

fn place(name: &str, have: bool, tip: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(name));
    l.set_css_classes(&["place", if have { "have" } else { "missing" }]);
    l.set_tooltip_text(Some(tip));
    // Not stretched when a row is taller for its branches.
    l.set_valign(gtk::Align::Center);
    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
    l.set_max_width_chars(18);
    if name.chars().count() <= 14 {
        l.set_ellipsize(gtk::pango::EllipsizeMode::None);
    }
    l
}

/// Where the copies of one item are: this computer, the server, each friend.
pub fn chain(i: &Value, server: &str) -> gtk::Box {
    let b = hbox(0);
    b.set_valign(gtk::Align::Center);
    let line = |b: &gtk::Box| {
        let l = hbox(0);
        l.add_css_class("link-line");
        l.set_valign(gtk::Align::Center);
        b.append(&l);
    };
    let waits = i["action"] == "restore"; // after a reset, until the files are back
    b.append(&place(
        s(i, "machine"),
        !waits,
        if waits {
            "The files aren't back on it yet"
        } else {
            "The original"
        },
    ));
    line(&b);
    let on = i["on_server"] == true;
    b.append(&place(
        if server.is_empty() { "server" } else { server },
        on,
        if on {
            "Encrypted copy on your server"
        } else {
            "No copy on your server yet"
        },
    ));
    line(&b);
    // Friends as one count, however many there are; hovering says who.
    let mut who: Vec<String> = list(i, "friends")
        .iter()
        .map(|f| match f["proven_age"].as_u64() {
            Some(a) => format!("{}: proved their copy is intact {}", s(f, "name"), ago(a)),
            None => format!("{}: says they have it; not proved yet", s(f, "name")),
        })
        .collect();
    who.sort();
    b.append(&match who.len() {
        0 => place("no friend", false, "No friend keeps a copy yet"),
        n => place(&n_of(n, "person", "people"), true, &who.join("\n")),
    });
    b
}

/// The same data with everything that only ticks (ages) rounded to what is shown, so a page is
/// rebuilt when its words change and not every few seconds.
pub fn settle(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| {
                    !matches!(
                        k.as_str(),
                        "now" | "checked_secs" | "checking" | "checked_at"
                    )
                })
                .map(|(k, v)| {
                    let ticks = k.ends_with("_age")
                        || k.ends_with("age_secs")
                        || k.ends_with("_secs") && k != "every_secs"
                        || matches!(k.as_str(), "last_backup" | "last_test" | "last_seen");
                    let v = match v.as_u64() {
                        // Unix times stay near-constant once divided; ages become their words.
                        Some(n) if ticks && n > 1_000_000_000 => Value::from(n / 600),
                        Some(n) if ticks => Value::from(ago(n)),
                        _ => settle(v),
                    };
                    (k.clone(), v)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(settle).collect()),
        _ => v.clone(),
    }
}
