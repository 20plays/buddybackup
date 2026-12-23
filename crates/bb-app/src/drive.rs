//! For tests only (debug builds): press, type and photograph the app from a script, without
//! a person or a real screen. `BB_APP_DRIVE` holds one step per line:
//!   wait <seconds> | until <text> | gone <text> | click <name> | press <words on a button> | open <name> | more <name> | type <name>=<text> | shot <file.png> |
//!   dump <file> | quit
//! `BB_APP_SIZE` is the window's size, like 400x780.

use crate::App;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

/// The first visible widget with this name, depth first.
pub fn find(w: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if w.widget_name() == name && w.is_visible() {
        return Some(w.clone());
    }
    let mut c = w.first_child();
    while let Some(x) = c {
        if let Some(f) = find(&x, name) {
            return Some(f);
        }
        c = x.next_sibling();
    }
    None
}

pub fn size() -> (i32, i32) {
    std::env::var("BB_APP_SIZE")
        .ok()
        .filter(|_| cfg!(debug_assertions))
        .and_then(|s| {
            s.split_once('x')
                .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        })
        .unwrap_or((980, 700))
}

pub fn each(w: &gtk::Widget, f: &mut impl FnMut(&gtk::Widget)) {
    f(w);
    let mut c = w.first_child();
    while let Some(x) = c {
        each(&x, f);
        c = x.next_sibling();
    }
}

/// The last button on screen saying this (a dialog's come after the page's).
fn labelled(w: &gtk::Widget, text: &str) -> Option<gtk::Widget> {
    let mut c = w.last_child();
    while let Some(x) = c {
        if let Some(f) = labelled(&x, text) {
            return Some(f);
        }
        c = x.prev_sibling();
    }
    let b = w.downcast_ref::<gtk::Button>()?;
    let mut t = String::new();
    words(w, &mut t);
    (t.trim() == text && b.is_sensitive() && b.is_mapped()).then(|| w.clone())
}

/// Every word on screen, in order.
fn words(w: &gtk::Widget, out: &mut String) {
    if !w.is_mapped() {
        return;
    }
    if let Some(l) = w.downcast_ref::<gtk::Label>() {
        out.push_str(&l.text());
        out.push('\n');
    } else if let Some(t) = w.downcast_ref::<gtk::Text>() {
        out.push_str(&t.text());
        out.push('\n');
    }
    let mut c = w.first_child();
    while let Some(x) = c {
        words(&x, out);
        c = x.next_sibling();
    }
}

fn press(w: &gtk::Widget) {
    if let Some(b) = w.downcast_ref::<gtk::Button>() {
        b.emit_clicked();
    } else if let Some(r) = w.downcast_ref::<gtk::ListBoxRow>() {
        if let Some(a) = w
            .downcast_ref::<adw::ActionRow>()
            .filter(|a| a.activatable_widget().is_some())
        {
            adw::prelude::ActionRowExt::activate(a);
        } else if let Some(l) = r.parent().and_downcast::<gtk::ListBox>() {
            l.emit_by_name::<()>("row-activated", &[r]);
        }
    } else {
        w.activate();
    }
}

pub fn start(app: &Rc<App>) {
    if !cfg!(debug_assertions) {
        return;
    }
    let Ok(script) = std::env::var("BB_APP_DRIVE") else {
        return;
    };
    let a = app.clone();
    glib::spawn_future_local(async move {
        for step in script.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let (what, arg) = step.split_once(' ').unwrap_or((step, ""));
            let root: gtk::Widget = a.win.clone().upcast();
            let seen = || {
                let mut t = String::new();
                words(&root, &mut t);
                t
            };
            let mut ok = false;
            for _ in 0..300 {
                ok = match what {
                    "until" => seen().contains(arg),
                    "gone" => !seen().contains(arg),
                    "click" => match find(&root, arg).filter(|w| w.is_sensitive() && w.is_mapped())
                    {
                        Some(w) => {
                            press(&w);
                            true
                        }
                        None => false,
                    },
                    "press" => match labelled(&root, arg) {
                        Some(w) => {
                            press(&w);
                            true
                        }
                        None => false,
                    },
                    "open" => match find(&root, arg).and_downcast::<adw::ExpanderRow>() {
                        Some(e) => {
                            e.set_expanded(true);
                            true
                        }
                        None => false,
                    },
                    "more" => match find(&root, arg).and_downcast::<adw::SpinRow>() {
                        Some(e) => {
                            e.set_value(e.value() + 1.0);
                            true
                        }
                        None => false,
                    },
                    "type" => {
                        let (n, t) = arg.split_once('=').unwrap_or((arg, ""));
                        match find(&root, n) {
                            Some(w) => {
                                if let Some(v) = w.downcast_ref::<gtk::TextView>() {
                                    v.buffer().set_text(t);
                                } else if let Some(e) = w.dynamic_cast_ref::<gtk::Editable>() {
                                    e.set_text(t);
                                }
                                true
                            }
                            None => false,
                        }
                    }
                    _ => true,
                };
                if ok {
                    break;
                }
                glib::timeout_future(std::time::Duration::from_millis(100)).await;
            }
            if !ok {
                eprintln!("DRIVE FAILED: {step}\n--- on screen:\n{}", seen());
                std::process::exit(3);
            }
            match what {
                "wait" => {
                    glib::timeout_future(std::time::Duration::from_secs_f64(
                        arg.parse().unwrap_or(1.0),
                    ))
                    .await
                }
                "shot" => {
                    glib::timeout_future(std::time::Duration::from_millis(500)).await;
                    let p = gtk::WidgetPaintable::new(Some(&a.win));
                    let (w, h) = (a.win.width() as f64, a.win.height() as f64);
                    let snap = gtk::Snapshot::new();
                    p.snapshot(&snap, w, h);
                    if let (Some(n), Some(r)) =
                        (snap.to_node(), a.win.native().and_then(|n| n.renderer()))
                    {
                        let _ = r.render_texture(&n, None).save_to_png(arg);
                    }
                }
                "dump" => {
                    let _ = std::fs::write(arg, seen());
                }
                "quit" => {
                    a.back.shut_down();
                    std::process::exit(0);
                }
                _ => glib::timeout_future(std::time::Duration::from_millis(80)).await,
            }
            eprintln!("drive: {step}");
        }
    });
}
