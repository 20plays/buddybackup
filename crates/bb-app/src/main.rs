//! Buddybackup, the desktop app. It shows and changes; `bb` does the work (see `backend`).
//!
//! Pages are drawn from the latest overview by plain functions, and drawn again when what they
//! would say has changed. Nothing here decides whether the owner is safe: that is `bb`'s
//! `safety` module, so the app and the page in the browser can never disagree.

mod backend;
mod drive;
mod look;
mod pages;

use adw::prelude::*;
use backend::Backend;
use gtk::glib;
use look::*;
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

const APP_ID: &str = "io.github._20plays.Buddybackup";

type Draw = Box<dyn Fn(&Rc<App>, &Value) -> Vec<gtk::Widget>>;

/// A page that follows the data.
struct Live {
    page: glib::WeakRef<adw::NavigationPage>,
    body: gtk::Box,
    draw: Draw,
    shown: RefCell<String>,
}

pub struct App {
    pub win: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    root: gtk::Stack,
    split: adw::NavigationSplitView,
    pub nav: adw::NavigationView,
    side: gtk::ListBox,
    banner: adw::Banner,
    pub back: Rc<Backend>,
    pub data: RefCell<Value>,
    live: RefCell<Vec<Rc<Live>>>,
    /// Actions under way, by name: their buttons show it and can't be pressed twice.
    busy: RefCell<HashSet<String>>,
    asking: Cell<bool>,
    again: Cell<bool>,
    welcomed: Cell<bool>,
    /// Which of the Activity page's lines are shown: "all", "friends" or "me".
    pub shown_activity: Cell<&'static str>,
}

pub struct Section {
    pub id: &'static str,
    title: &'static str,
    icon: &'static str,
    draw: fn(&Rc<App>, &Value) -> Vec<gtk::Widget>,
}

pub const SECTIONS: &[Section] = &[
    Section {
        id: "home",
        title: "Home",
        icon: "user-home-symbolic",
        draw: pages::home::draw,
    },
    Section {
        id: "friends",
        title: "Friends",
        icon: "system-users-symbolic",
        draw: pages::friends::draw,
    },
    Section {
        id: "devices",
        title: "Computers",
        icon: "computer-symbolic",
        draw: pages::devices::draw,
    },
    Section {
        id: "activity",
        title: "Activity",
        icon: "document-open-recent-symbolic",
        draw: pages::home::draw_activity,
    },
    Section {
        id: "settings",
        title: "Settings",
        icon: "emblem-system-symbolic",
        draw: pages::settings::draw,
    },
];

impl App {
    fn new(gapp: &adw::Application) -> Rc<App> {
        let css = gtk::CssProvider::new();
        css.load_from_string(CSS);
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().expect("a display"),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let (w, h) = drive::size();
        let win = adw::ApplicationWindow::builder()
            .application(gapp)
            .title("Buddybackup")
            .default_width(w)
            .default_height(h)
            .width_request(360)
            .height_request(420)
            .build();
        let toasts = adw::ToastOverlay::new();
        let root = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(180)
            .build();
        toasts.set_child(Some(&root));
        win.set_content(Some(&toasts));

        // While the first answer is on its way.
        let wait = adw::StatusPage::builder()
            .title("Checking your backups")
            .build();
        let sp = gtk::Spinner::builder()
            .spinning(true)
            .width_request(32)
            .height_request(32)
            .halign(gtk::Align::Center)
            .build();
        wait.set_child(Some(&sp));
        root.add_named(&framed("Buddybackup", &wait), Some("wait"));

        let side = gtk::ListBox::builder()
            .css_classes(["navigation-sidebar"])
            .build();
        for s in SECTIONS {
            let b = hbox(12);
            b.append(&icon(s.icon, ""));
            b.append(&gtk::Label::new(Some(s.title)));
            let r = gtk::ListBoxRow::builder()
                .child(&b)
                .name(format!("nav-{}", s.id))
                .build();
            r.update_property(&[gtk::accessible::Property::Label(s.title)]);
            side.append(&r);
        }
        let nav = adw::NavigationView::new();
        let banner = adw::Banner::new("");
        let content = vbox(0);
        content.append(&banner);
        content.append(&nav);
        nav.set_vexpand(true);
        let split = adw::NavigationSplitView::builder()
            .min_sidebar_width(180.0)
            .max_sidebar_width(230.0)
            .sidebar(&adw::NavigationPage::new(
                &framed("Buddybackup", &side),
                "Buddybackup",
            ))
            .content(&adw::NavigationPage::new(&content, "Home"))
            .show_content(true)
            .build();
        root.add_named(&split, Some("main"));
        let bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            620.0,
            adw::LengthUnit::Sp,
        ));
        bp.add_setter(&split, "collapsed", Some(&true.to_value()));
        win.add_breakpoint(bp);

        let app = Rc::new(App {
            win,
            toasts,
            root,
            split,
            nav,
            side,
            banner,
            back: Backend::start(),
            data: RefCell::new(Value::Null),
            live: RefCell::default(),
            busy: RefCell::default(),
            asking: Cell::new(false),
            again: Cell::new(false),
            welcomed: Cell::new(false),
            shown_activity: Cell::new("all"),
        });
        let a = app.clone();
        app.side
            .connect_row_activated(move |_, r| a.open(SECTIONS[r.index() as usize].id));
        let a = app.clone();
        app.banner
            .connect_button_clicked(move |_| pages::welcome::banner_pressed(&a));
        let a = app.clone();
        app.split.connect_collapsed_notify(move |_| a.redraw());
        let a = app.clone();
        app.win.connect_is_active_notify(move |w| {
            if w.is_active() {
                a.refresh();
            }
        });
        let a = app.clone();
        app.win.connect_close_request(move |_| {
            a.back.shut_down();
            glib::Propagation::Proceed
        });
        app.open("home");
        app.follow();
        app
    }

    /// Show one of the sections.
    pub fn open(self: &Rc<Self>, id: &str) {
        let n = SECTIONS.iter().position(|s| s.id == id).unwrap_or(0);
        let sec = &SECTIONS[n];
        self.side
            .select_row(self.side.row_at_index(n as i32).as_ref());
        let page = self.live_page(sec.title, sec.id, sec.draw);
        self.nav.replace(&[page]);
        self.split.set_show_content(true);
    }

    pub fn live_page(
        self: &Rc<Self>,
        title: &str,
        tag: &str,
        draw: impl Fn(&Rc<App>, &Value) -> Vec<gtk::Widget> + 'static,
    ) -> adw::NavigationPage {
        let body = vbox(24);
        body.set_margin_top(24);
        body.set_margin_bottom(36);
        body.set_margin_start(12);
        body.set_margin_end(12);
        let clamp = adw::Clamp::builder().maximum_size(760).child(&body).build();
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();
        let page = adw::NavigationPage::new(&framed(title, &scroll), title);
        page.set_tag(Some(tag));
        let l = Rc::new(Live {
            page: page.downgrade(),
            body,
            draw: Box::new(draw),
            shown: RefCell::default(),
        });
        self.live.borrow_mut().push(l.clone());
        self.draw_live(&l, &settle(&self.data.borrow()).to_string());
        page
    }

    fn draw_live(self: &Rc<Self>, l: &Live, key: &str) {
        let key = format!("{key}{:?}", {
            let b = self.busy.borrow();
            let mut v: Vec<&String> = b.iter().collect();
            v.sort();
            format!("{v:?}{}", self.split.is_collapsed())
        });
        if *l.shown.borrow() == key {
            return;
        }
        // Someone typing or choosing on this page isn't interrupted; it catches up after.
        let focus = gtk::prelude::GtkWindowExt::focus(&self.win).filter(|f| f.is_ancestor(&l.body));
        if focus
            .as_ref()
            .is_some_and(|f| f.is::<gtk::Text>() || f.is::<gtk::TextView>())
            && !l.shown.borrow().is_empty()
        {
            return;
        }
        // Nor are numbers that were changed but not saved yet.
        if drive::find(l.body.upcast_ref(), "unsaved").is_some() {
            return;
        }
        // What was opened stays open, and the page stays where it was scrolled to.
        let mut open = vec![];
        drive::each(l.body.upcast_ref(), &mut |w| {
            if let Some(e) = w.downcast_ref::<adw::ExpanderRow>() {
                if e.is_expanded() {
                    open.push(e.widget_name().to_string());
                }
            }
        });
        let scroll = l
            .body
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
            .map(|s| s.vadjustment());
        let at = scroll.as_ref().map(|a| a.value());
        let named: Option<String> = focus.map(|f| f.widget_name().to_string());
        *l.shown.borrow_mut() = key;
        let d = self.data.borrow().clone();
        while let Some(c) = l.body.first_child() {
            l.body.remove(&c);
        }
        for w in (l.draw)(self, &d) {
            l.body.append(&w);
        }
        drive::each(l.body.upcast_ref(), &mut |w| {
            if let Some(e) = w.downcast_ref::<adw::ExpanderRow>() {
                if open.iter().any(|n| *n == e.widget_name()) {
                    e.set_expanded(true);
                }
            }
        });
        if let (Some(a), Some(v)) = (scroll, at.filter(|v| *v > 0.0)) {
            glib::idle_add_local_once(move || a.set_value(v));
        }
        if let Some(w) = named
            .filter(|n| !n.starts_with("Gtk") && !n.starts_with("Adw"))
            .and_then(|n: String| drive::find(l.body.upcast_ref(), &n))
        {
            w.grab_focus();
        }
    }

    pub fn redraw(self: &Rc<Self>) {
        let key = format!(
            "{}{}",
            self.shown_activity.get(),
            settle(&self.data.borrow())
        );
        self.live
            .borrow_mut()
            .retain(|l| l.page.upgrade().is_some());
        let all: Vec<Rc<Live>> = self.live.borrow().clone();
        for l in all {
            self.draw_live(&l, &key);
        }
    }

    /// Ask for fresh data every few seconds while someone is looking, rarely otherwise.
    fn follow(self: &Rc<Self>) {
        let a = self.clone();
        glib::spawn_future_local(async move {
            loop {
                a.refresh();
                let still = a.data.borrow()["machines"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|m| m["checking"] == true));
                // Something on its way: keep its progress moving.
                let moving = list(&a.data.borrow(), "machines").iter().any(|m| {
                    m["agent"]["Status"]["running"].is_string() || m["node"]["sending"].is_object()
                });
                let wait = if still || a.data.borrow().is_null() {
                    1
                } else if moving && a.win.is_active() {
                    2
                } else if a.win.is_active() {
                    5
                } else {
                    30
                };
                glib::timeout_future_seconds(wait).await;
            }
        });
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.asking.replace(true) {
            self.again.set(true);
            return;
        }
        let a = self.clone();
        glib::spawn_future_local(async move {
            loop {
                a.again.set(false);
                match a.back.overview().await {
                    Ok(d) => {
                        *a.data.borrow_mut() = d;
                        a.arrive();
                    }
                    Err(e) => a.root_error(&e),
                }
                if !a.again.get() {
                    break;
                }
            }
            a.asking.set(false);
        });
    }

    fn root_error(&self, e: &str) {
        if self.data.borrow().is_null() {
            self.banner.set_revealed(false);
            if let Some(p) = self.root.child_by_name("wait") {
                self.root.remove(&p);
            }
            let p = adw::StatusPage::builder()
                .icon_name("dialog-error-symbolic")
                .title("Buddybackup couldn't start")
                .description(glib::markup_escape_text(&plain(e)))
                .build();
            self.root
                .add_named(&framed("Buddybackup", &p), Some("wait"));
            self.root.set_visible_child_name("wait");
        }
    }

    /// New data: decide between the first-run guide and the app, then draw.
    fn arrive(self: &Rc<Self>) {
        let has = {
            let d = self.data.borrow();
            d["server"].is_string() || list(&d, "machines").iter().any(is_server)
        };
        if !has {
            if !self.welcomed.replace(true) {
                let w = pages::welcome::first_run(self);
                self.root.add_named(&w, Some("welcome"));
                self.root.set_visible_child_name("welcome");
            }
            return;
        }
        // The guide switches over by itself when it is done.
        if self.root.visible_child_name().as_deref() != Some("welcome") {
            self.root.set_visible_child_name("main");
        }
        pages::welcome::set_banner(&self.banner, &self.data.borrow());
        self.redraw();
    }

    pub fn leave_welcome(self: &Rc<Self>) {
        self.root.set_visible_child_name("main");
        self.open("home");
        self.refresh();
    }

    pub fn toast(&self, text: &str) {
        let t = adw::Toast::builder()
            .use_markup(false)
            .title(text)
            .timeout(if text.len() > 60 { 7 } else { 3 })
            .build();
        self.toasts.add_toast(t);
    }

    /// Say something in full (a failure, or more than fits a toast).
    pub fn tell(&self, title: &str, text: &str) {
        let d = adw::AlertDialog::new(Some(title), Some(&plain(text)));
        d.add_response("ok", "OK");
        d.present(Some(&self.win));
    }

    pub fn is_busy(&self, id: &str) -> bool {
        self.busy.borrow().contains(id)
    }

    /// Do something, showing it on the button called `id`, then `done` with what it said.
    pub fn run(
        self: &Rc<Self>,
        id: &str,
        op: Value,
        done: impl FnOnce(&Rc<App>, Result<String, String>) + 'static,
    ) {
        if !self.busy.borrow_mut().insert(id.to_string()) {
            return;
        }
        self.redraw();
        let (a, id) = (self.clone(), id.to_string());
        glib::spawn_future_local(async move {
            let r = a.back.act(op).await;
            a.busy.borrow_mut().remove(&id);
            done(&a, r);
            a.refresh();
            a.redraw();
        });
    }

    /// Like `run`: a short answer becomes a toast, a failure or a long answer a message.
    pub fn go(self: &Rc<Self>, id: &str, op: Value) {
        self.run(id, op, |a, r| match r {
            Ok(t) if t.is_empty() => {}
            Ok(t) if t.len() < 160 && !t.trim().contains('\n') => a.toast(&plain(&t)),
            Ok(t) => a.tell("Done", &t),
            Err(e) => a.tell("That didn't work", &e),
        });
    }

    /// A button that does one thing and shows while it is being done.
    pub fn button(
        self: &Rc<Self>,
        id: &str,
        text: &str,
        class: &str,
        press: impl Fn(&Rc<App>) + 'static,
    ) -> gtk::Button {
        let b = gtk::Button::builder()
            .valign(gtk::Align::Center)
            .name(id)
            .build();
        if self.is_busy(id) {
            let x = hbox(8);
            x.append(&gtk::Spinner::builder().spinning(true).build());
            x.append(&gtk::Label::new(Some(text)));
            b.set_child(Some(&x));
            b.set_sensitive(false);
        } else {
            b.set_label(text);
        }
        if !class.is_empty() {
            b.add_css_class(class);
        }
        let a = self.clone();
        b.connect_clicked(move |_| press(&a));
        b
    }

    /// Ask before something that can't simply be taken back.
    pub fn confirm(
        self: &Rc<Self>,
        title: &str,
        text: &str,
        yes: &str,
        danger: bool,
        then: impl FnOnce(&Rc<App>) + 'static,
    ) {
        let d = adw::AlertDialog::new(Some(title), Some(text));
        d.add_responses(&[("no", "Cancel"), ("yes", yes)]);
        d.set_response_appearance(
            "yes",
            if danger {
                adw::ResponseAppearance::Destructive
            } else {
                adw::ResponseAppearance::Suggested
            },
        );
        d.set_default_response(Some(if danger { "no" } else { "yes" }));
        d.set_close_response("no");
        let a = self.clone();
        let then = RefCell::new(Some(then));
        d.connect_response(None, move |_, r| {
            if r == "yes" {
                if let Some(f) = then.borrow_mut().take() {
                    f(&a);
                }
            }
        });
        d.present(Some(&self.win));
    }

    /// A dialog with the usual frame; `body` scrolls.
    pub fn dialog(&self, title: &str, body: &impl IsA<gtk::Widget>, width: i32) -> adw::Dialog {
        let clamp = adw::Clamp::builder()
            .maximum_size(560)
            .child(body)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(620)
            .child(&clamp)
            .build();
        let d = adw::Dialog::builder()
            .title(title)
            .child(&framed(title, &sc))
            .content_width(width)
            .build();
        d.present(Some(&self.win));
        d
    }

    // ------------------------------------------------ what the data says, in short

    pub fn server(&self) -> String {
        let d = self.data.borrow();
        d["server"].as_str().map(String::from).unwrap_or_else(|| {
            list(&d, "machines")
                .iter()
                .find(|m| is_server(m))
                .map(|m| s(m, "name").to_string())
                .unwrap_or_default()
        })
    }

    /// Too narrow for things side by side.
    pub fn narrow(&self) -> bool {
        self.split.is_collapsed()
    }

    pub fn machine(&self, name: &str) -> Value {
        list(&self.data.borrow(), "machines")
            .iter()
            .find(|m| s(m, "name") == name)
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// Computers things can be backed up from, this one first.
    pub fn computers(&self) -> Vec<String> {
        let d = self.data.borrow();
        let mut v: Vec<(bool, String)> = list(&d, "machines")
            .iter()
            .filter(|m| m["agent"]["Status"].is_object())
            .map(|m| (m["local"] != true, s(m, "name").to_string()))
            .collect();
        v.sort();
        v.into_iter().map(|(_, n)| n).collect()
    }

    /// A name nothing else is backed up under.
    pub fn free_name(&self, base: &str) -> String {
        let d = self.data.borrow();
        let mut taken: HashSet<String> = HashSet::new();
        for m in list(&d, "machines") {
            for i in list(&m["agent"]["Status"], "items")
                .iter()
                .chain(list(&m["node"], "items"))
            {
                taken.insert(s(i, "name").into());
            }
        }
        std::iter::once(base.to_string())
            .chain((2..).map(|i| format!("{base}-{i}")))
            .find(|n| !taken.contains(n))
            .unwrap()
    }
}

pub fn is_server(m: &Value) -> bool {
    m["node"].is_object()
        || m["node_error"].is_string()
        || list(&m["info"], "roles").iter().any(|r| r == "node")
}

/// A header bar over some content.
pub fn framed(title: &str, child: &impl IsA<gtk::Widget>) -> adw::ToolbarView {
    let t = adw::ToolbarView::new();
    let h = adw::HeaderBar::new();
    h.set_title_widget(Some(&adw::WindowTitle::new(title, "")));
    t.add_top_bar(&h);
    t.set_content(Some(child));
    t
}

/// Shorthand for operations.
pub fn op(name: &str, rest: Value) -> Value {
    let mut v = json!({ "op": name });
    if let (Some(a), Value::Object(b)) = (v.as_object_mut(), rest) {
        a.extend(b);
    }
    v
}

fn main() -> glib::ExitCode {
    if std::env::args().any(|a| a == "--version") {
        println!("bb-app {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }
    glib::set_application_name("Buddybackup");
    // Our own icons, so the verdict never depends on which icon theme is installed. GTK finds
    // them by itself under the application's id.
    gtk::gio::resources_register_include!("bb.gresource").expect("built-in icons");
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(|g| {
        // Opened again: bring the window that is there to the front.
        if let Some(w) = g.active_window() {
            w.present();
            return;
        }
        gtk::Window::set_default_icon_name(APP_ID);
        let a = App::new(g);
        a.win.present();
        drive::start(&a);
    });
    app.run_with_args::<&str>(&[])
}
