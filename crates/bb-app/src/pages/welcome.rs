//! The first minutes, and getting back in after a reset.

use super::*;
use crate::op;
use serde_json::{json, Value};

fn step(title: &str, body: &gtk::Box) -> adw::NavigationPage {
    Flow::page(title, body)
}

pub fn first_run(app: &Rc<App>) -> adw::NavigationView {
    let nav = adw::NavigationView::new();
    let p = adw::StatusPage::builder()
        .icon_name("io.github._20plays.Buddybackup")
        .title("Buddybackup")
        .description(
            "Keeps your important files on your own server and, encrypted, at your friends'.",
        )
        .build();
    let b = vbox(12);
    b.set_halign(gtk::Align::Center);
    let new = main_button("start-new", "Set up a new server");
    let old = gtk::Button::builder()
        .name("start-old")
        .label("I already use Buddybackup")
        .css_classes(["pill"])
        .build();
    b.append(&new);
    b.append(&old);
    p.set_child(Some(&b));
    nav.replace(&[adw::NavigationPage::new(
        &crate::framed("Buddybackup", &p),
        "Buddybackup",
    )]);
    let (a, n) = (app.clone(), nav.clone());
    new.connect_clicked(move |_| {
        let b = vbox(18);
        b.append(&label("Buddybackup needs one computer that's always on: a home server, a mini PC, a Raspberry Pi or a small rented server with Linux. It holds your encrypted backups, and later your friends' too.", &[]));
        b.append(&label("1. Run this on it", &["heading"]));
        b.append(&code_box(&format!("curl -fsSL {} | sh -s -- server", s(&a.data.borrow(), "install_url"))));
        b.append(&label("2. Paste the code it prints", &["heading"]));
        b.append(&code_form(&a, true));
        n.push(&step("Set up a new server", &b));
    });
    let (a, n) = (app.clone(), nav.clone());
    old.connect_clicked(move |_| n.push(&step("Get back in", &ways_in(&a, true, Some(&n)))));
    nav
}

/// Code, 24 words, or nothing left: the three ways back in.
fn ways_in(app: &Rc<App>, first: bool, nav: Option<&adw::NavigationView>) -> gtk::Box {
    let b = vbox(24);
    let w = vbox(12);
    let g = group(
        "With your 24 words",
        "The ones you wrote down when you set up your server. Your server has to be on.",
    );
    let e = entry("24 words", "");
    e.set_widget_name("words");
    e.set_input_hints(gtk::InputHints::NO_SPELLCHECK | gtk::InputHints::PRIVATE);
    g.add(&e);
    w.append(&g);
    let (err, go) = (error_line(), main_button("words-go", "Get back in"));
    let wait = waiting("Looking for your server…");
    wait.set_visible(false);
    w.append(&err);
    w.append(&wait);
    w.append(&go);
    b.append(&w);
    let a = app.clone();
    go.connect_clicked(move |go| {
        let words = e
            .text()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let n = words.split(' ').filter(|w| !w.is_empty()).count();
        if n != 24 {
            return show_error(&err, &format!("That's {n} of 24 words."));
        }
        go.set_sensitive(false);
        err.set_visible(false);
        wait.set_visible(true);
        let mut v = op("pair-words", json!({"arg": words}));
        if let (true, Ok(x)) = (cfg!(debug_assertions), std::env::var("BB_APP_PAIR_ADDR")) {
            v["addr"] = json!(x); // tests on one computer, where nothing can look addresses up
        }
        let (go, err, wait) = (go.clone(), err.clone(), wait.clone());
        a.run("pair", v, move |a, r| {
            wait.set_visible(false);
            go.set_sensitive(true);
            match r {
                Ok(_) => got_in(a, first, go.upcast_ref()),
                Err(e) => show_error(&err, &e),
            }
        });
    });

    let c = vbox(12);
    c.append(&group("With a code", "From another device: Computers, Add a device. Or run the install command on your server again; it prints one."));
    c.append(&code_form(app, first));
    b.append(&c);

    if let Some(n) = nav {
        let g = group("", "");
        let n = n.clone();
        g.add(&go_row(app, "server-gone", "My server is gone too", "Bring everything back from a friend", move |a| {
            let b = vbox(14);
            b.append(&label("You need your 24 words and a recovery ticket from one friend (they make it on their Friends page).", &[]));
            b.append(&label("1. Run this on the new server, with their ticket at the end", &["heading"]));
            b.append(&code_box(&format!("curl -fsSL {} | sh -s -- recover --ticket ", s(&a.data.borrow(), "install_url"))));
            b.append(&label("It asks for your words and fetches your backups from your friends.", &["dim-label"]));
            b.append(&label("2. Paste the code it prints", &["heading"]));
            b.append(&code_form(a, true));
            n.push(&step("My server is gone too", &b));
        }));
        b.append(&g);
    }
    b
}

fn code_form(app: &Rc<App>, first: bool) -> gtk::Box {
    let b = vbox(12);
    let g = group("", "");
    let e = entry("Code (starts with bbpair1-)", "");
    e.set_widget_name("pair-code");
    g.add(&e);
    let (err, go) = (error_line(), main_button("pair-go", "Connect"));
    let wait = waiting("Connecting to your server…");
    wait.set_visible(false);
    b.append(&g);
    b.append(&err);
    b.append(&wait);
    b.append(&go);
    let a = app.clone();
    go.connect_clicked(move |go| {
        let t = e.text().trim().to_string();
        if !t.starts_with("bbpair1-") {
            return show_error(&err, "Paste the whole code. It starts with bbpair1-.");
        }
        go.set_sensitive(false);
        err.set_visible(false);
        wait.set_visible(true);
        let (go, err, wait) = (go.clone(), err.clone(), wait.clone());
        a.run("pair", op("pair", json!({"ticket": t})), move |a, r| {
            wait.set_visible(false);
            go.set_sensitive(true);
            match r {
                Ok(_) => got_in(a, first, go.upcast_ref()),
                Err(e) => show_error(&err, &e),
            }
        });
    });
    b
}

fn got_in(app: &Rc<App>, first: bool, w: &gtk::Widget) {
    if first {
        app.leave_welcome();
    } else if let Some(d) = w
        .ancestor(adw::Dialog::static_type())
        .and_downcast::<adw::Dialog>()
    {
        d.close();
    }
    app.toast("Connected to your server");
}

/// The server no longer lets this computer in (rebuilt, or this device was removed).
pub fn reconnect(app: &Rc<App>) {
    let b = ways_in(app, false, None);
    app.dialog("Get back in", &b, 560);
}

/// Show the 24 words until the owner says they're written down.
pub fn words(app: &Rc<App>) {
    let srv = app.server();
    let v = op("get-phrase", json!({"machine": srv}));
    app.run("phrase", v, move |a, r| {
        let t = match r {
            Ok(t) if !t.trim().is_empty() => t,
            Ok(_) => {
                // Another device already showed them.
                a.go("phrase-saved", op("phrase-saved", json!({"machine": srv})));
                return a.toast("They were already shown and marked as written down");
            }
            Err(e) => return a.tell("Your server couldn't show them", &e),
        };
        let b = vbox(16);
        b.append(&label("Write these down on paper, in this order, and keep them somewhere safe. They get you back in after a reset, and bring everything back if your server is lost. Anyone who has them can read your backups.", &[]));
        let g = gtk::Grid::builder().column_homogeneous(true).column_spacing(12).row_spacing(2).build();
        for (n, w) in t.split_whitespace().enumerate() {
            let c = hbox(8);
            c.add_css_class("word");
            let i = gtk::Label::builder().label(format!("{}", n + 1)).css_classes(["dim-label", "num"]).width_chars(2).xalign(1.0).build();
            let l = gtk::Label::builder().label(w).css_classes(["heading"]).build();
            c.append(&i);
            c.append(&l);
            // Down the columns, the way people read a list.
            g.attach(&c, (n / 8) as i32, (n % 8) as i32, 1, 1);
        }
        b.append(&g);
        let ok = gtk::CheckButton::with_label("I wrote them down. They won't be shown again.");
        ok.set_widget_name("words-ok");
        let done = main_button("words-done", "Done");
        done.set_sensitive(false);
        let d2 = done.clone();
        ok.connect_toggled(move |c| d2.set_sensitive(c.is_active()));
        b.append(&ok);
        b.append(&done);
        let d = a.dialog("Your 24 words", &b, 560);
        let (a, srv) = (a.clone(), srv.clone());
        done.connect_clicked(move |_| {
            d.close();
            a.go("phrase-saved", op("phrase-saved", json!({"machine": srv})));
        });
    });
}

// ------------------------------------------------ the strip above every page

/// Backups only run while the owner is logged in, until one command is run as root.
pub fn set_banner(b: &adw::Banner, d: &Value) {
    let on = d["service_note"]
        .as_str()
        .is_some_and(|t| !t.trim().is_empty());
    b.set_title("Backups on this computer only run while you're logged in");
    b.set_button_label(Some("Fix it"));
    b.set_revealed(on);
}

pub fn banner_pressed(app: &Rc<App>) {
    let t = s(&app.data.borrow(), "service_note").trim().to_string();
    let b = vbox(14);
    b.append(&label("This system starts background programs only as root, so that needs one command from you. Run it in a terminal; it asks for your password.", &[]));
    b.append(&code_box(&t));
    b.append(&label(
        "Until then Buddybackup starts when you log in.",
        &["dim-label"],
    ));
    app.dialog("Run at boot", &b, 540);
}
