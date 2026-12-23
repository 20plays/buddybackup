pub mod devices;
pub mod friends;
pub mod home;
pub mod item;
pub mod protect;
pub mod settings;
pub mod welcome;

use crate::{framed, look::*, App};
use adw::prelude::*;
use std::rc::Rc;

/// A dialog that goes through steps, with a way back.
#[derive(Clone)]
pub struct Flow {
    pub dialog: adw::Dialog,
    nav: adw::NavigationView,
}

impl Flow {
    pub fn new(app: &Rc<App>, title: &str) -> Flow {
        let nav = adw::NavigationView::new();
        let dialog = adw::Dialog::builder()
            .title(title)
            .child(&nav)
            .content_width(560)
            .content_height(600)
            .build();
        dialog.present(Some(&app.win));
        Flow { dialog, nav }
    }

    pub fn page(title: &str, body: &impl IsA<gtk::Widget>) -> adw::NavigationPage {
        let c = adw::Clamp::builder()
            .maximum_size(520)
            .child(body)
            .margin_top(18)
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&c)
            .build();
        adw::NavigationPage::new(&framed(title, &sc), title)
    }

    pub fn push(&self, title: &str, body: &impl IsA<gtk::Widget>) {
        self.nav.push(&Self::page(title, body));
    }

    /// Show this instead of the current step (nothing to go back to).
    pub fn swap(&self, title: &str, body: &impl IsA<gtk::Widget>) {
        self.nav.replace(&[Self::page(title, body)]);
    }

    pub fn open(&self) -> bool {
        self.dialog.root().is_some()
    }

    pub fn close(&self) {
        self.dialog.close();
    }
}

/// "This is happening": a spinner and what for.
pub fn waiting(text: &str) -> gtk::Box {
    let b = hbox(12);
    b.append(
        &gtk::Spinner::builder()
            .spinning(true)
            .valign(gtk::Align::Center)
            .build(),
    );
    let l = label(text, &[]);
    l.set_hexpand(true);
    b.append(&l);
    b
}

/// The big button that finishes a step.
pub fn main_button(name: &str, text: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(text)
        .name(name)
        .halign(gtk::Align::Center)
        .css_classes(["suggested-action", "pill"])
        .build()
}

/// An error under a form: hidden until there is one.
pub fn error_line() -> gtk::Label {
    let l = label("", &["error"]);
    l.set_visible(false);
    l.set_accessible_role(gtk::AccessibleRole::Alert);
    l
}

pub fn show_error(l: &gtk::Label, e: &str) {
    l.set_label(&plain(e));
    l.set_visible(true);
}

/// A row that leads on to something.
pub fn go_row(
    app: &Rc<App>,
    name: &str,
    title: &str,
    sub: &str,
    f: impl Fn(&Rc<App>) + 'static,
) -> adw::ActionRow {
    let r = row(title, sub);
    r.set_widget_name(name);
    r.set_activatable(true);
    r.add_suffix(&icon("go-next-symbolic", "dim-label"));
    let a = app.clone();
    r.connect_activated(move |_| f(&a));
    r
}

/// The folder a path field should start in, chosen with the system's own picker. Only for this
/// computer: another one's folders can't be browsed from here.
pub fn folder_button(
    app: &Rc<App>,
    title: &'static str,
    chosen: impl Fn(String) + 'static,
) -> gtk::Button {
    let b = gtk::Button::builder()
        .icon_name("folder-open-symbolic")
        .tooltip_text(title)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    let (a, chosen) = (app.clone(), Rc::new(chosen));
    b.connect_clicked(move |_| {
        let c = chosen.clone();
        gtk::FileDialog::builder()
            .title(title)
            .build()
            .select_folder(Some(&a.win), gtk::gio::Cancellable::NONE, move |r| {
                if let Some(p) = r.ok().and_then(|f| f.path()) {
                    c(p.to_string_lossy().into_owned());
                }
            });
    });
    b
}

/// A multi-line field with its label.
pub fn lines_field(title: &str, name: &str, text: &str) -> (gtk::Box, gtk::TextView) {
    let b = vbox(6);
    let l = label(title, &["heading"]);
    let t = gtk::TextView::builder()
        .name(name)
        .monospace(true)
        .accepts_tab(false)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(10)
        .right_margin(10)
        .height_request(84)
        .css_classes(["card"])
        .build();
    t.buffer().set_text(text);
    l.set_mnemonic_widget(Some(&t));
    b.append(&l);
    b.append(&t);
    (b, t)
}

pub fn lines_of(t: &gtk::TextView) -> Vec<String> {
    let b = t.buffer();
    b.text(&b.start_iter(), &b.end_iter(), false)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Which GitHub repositories to back up: every one (the default), or the ticked ones.
pub struct RepoPicker {
    pub group: adw::PreferencesGroup,
    all: adw::SwitchRow,
    rows: std::rc::Rc<std::cell::RefCell<Vec<(String, gtk::CheckButton, adw::ActionRow)>>>,
    chosen: Option<Vec<String>>,
}

impl RepoPicker {
    /// `ask` is the request for the list (without account and token, read when asked).
    pub fn new(
        app: &Rc<App>,
        account: &adw::EntryRow,
        token: &adw::PasswordEntryRow,
        ask: impl Fn() -> serde_json::Value + 'static,
        chosen: Option<Vec<String>>,
    ) -> Rc<RepoPicker> {
        let g = group("Repositories", "");
        let all = adw::SwitchRow::builder()
            .title("Back up every repository")
            .subtitle("Including ones you make later")
            .active(chosen.is_none())
            .name("all-repos")
            .build();
        g.add(&all);
        let show = row("Choose from your repositories", "");
        let b = gtk::Button::builder()
            .label("Show them")
            .name("show-repos")
            .valign(gtk::Align::Center)
            .build();
        show.add_suffix(&b);
        show.set_visible(chosen.is_some());
        g.add(&show);
        let picker = Rc::new(RepoPicker {
            group: g,
            all,
            rows: Default::default(),
            chosen,
        });
        let (s2, p) = (show.clone(), Rc::downgrade(&picker));
        picker.all.connect_active_notify(move |a| {
            s2.set_visible(!a.is_active());
            if let Some(p) = p.upgrade() {
                p.rows
                    .borrow()
                    .iter()
                    .for_each(|r| r.2.set_visible(!a.is_active()));
            }
        });
        let (app, acc, tok) = (app.clone(), account.clone(), token.clone());
        let p = Rc::downgrade(&picker);
        b.connect_clicked(move |b| {
            let Some(p) = p.upgrade() else { return };
            let mut v = ask();
            v["github_account"] = serde_json::json!(acc.text().trim().trim_start_matches('@'));
            v["github_token"] = serde_json::json!(tok.text().trim());
            b.set_sensitive(false);
            show.set_subtitle("Asking GitHub…");
            let (b, show) = (b.clone(), show.clone());
            app.run("github-repos", v, move |_, r| {
                b.set_sensitive(true);
                let list = r.and_then(|t| {
                    serde_json::from_str::<Vec<(String, bool)>>(&t).map_err(|e| e.to_string())
                });
                match list {
                    Ok(list) => {
                        show.set_subtitle(&format!("{} found. Tick the ones to keep.", list.len()));
                        p.fill(list);
                    }
                    Err(e) => show.set_subtitle(&plain(&e)),
                }
            });
        });
        // A saved choice is shown as soon as the page opens.
        if picker.chosen.is_some() {
            let b = b.clone();
            gtk::glib::idle_add_local_once(move || b.emit_clicked());
        }
        picker
    }

    fn fill(&self, list: Vec<(String, bool)>) {
        // Keep what is ticked when the list is loaded again.
        let ticked = self.ticked().or_else(|| self.chosen.clone());
        for r in self.rows.borrow_mut().drain(..) {
            self.group.remove(&r.2);
        }
        for (name, private) in list {
            let r = row(&name, if private { "Private" } else { "" });
            let c = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .name(&name)
                .active(
                    ticked
                        .as_ref()
                        .is_some_and(|t| t.iter().any(|n| n.eq_ignore_ascii_case(&name))),
                )
                .build();
            r.add_prefix(&c);
            r.set_activatable_widget(Some(&c));
            r.set_visible(!self.all.is_active());
            self.group.add(&r);
            self.rows.borrow_mut().push((name, c, r));
        }
    }

    fn ticked(&self) -> Option<Vec<String>> {
        let rows = self.rows.borrow();
        (!rows.is_empty()).then(|| {
            rows.iter()
                .filter(|r| r.1.is_active())
                .map(|r| r.0.clone())
                .collect()
        })
    }

    /// The choice to save: an empty list means every repository, `None` leaves it as it is.
    pub fn value(&self) -> Result<Option<Vec<String>>, &'static str> {
        if self.all.is_active() {
            return Ok(Some(vec![]));
        }
        match self.ticked() {
            Some(t) if !t.is_empty() => Ok(Some(t)),
            None if self.chosen.is_some() => Ok(None),
            _ => Err("Show your repositories and tick at least one, or back up all of them."),
        }
    }
}
