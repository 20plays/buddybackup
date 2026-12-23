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
