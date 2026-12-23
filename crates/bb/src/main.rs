mod alerts;
mod detect;
mod extra;
mod fleet;
mod github;
mod group;
mod home;
mod merge;
mod net;
mod node;
mod release;
mod safety;
mod sched;
mod service;
mod ui;
mod update;
mod version;

use anyhow::{Context, Result};
use bb_core::ops::{self, RestoreKind};
use bb_core::{crypto, store::LocalStore, Manifest};
use clap::{Parser, Subcommand};
use home::Home;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "bb", version = version::current(), about = "buddybackup: encrypted, current-copy backups for you and your friends")]
struct Cli {
    /// Where this install keeps its keys and config (default ~/.bb, or $BB_HOME).
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a new encryption identity (keep the file secret and safe!).
    Keygen {
        /// Where to write the identity file (refuses to overwrite).
        #[arg(long, default_value = "identity.txt")]
        out: PathBuf,
        /// Derive the key from a new 24-word recovery phrase and show the phrase once.
        #[arg(long)]
        phrase: bool,
        /// With --phrase: save the words to this file instead of printing them (setup shows them in the app).
        #[arg(long, hide = true)]
        save_phrase: Option<PathBuf>,
    },
    /// Rebuild after losing everything: restore your keys from the 24-word phrase, rejoin the
    /// group through one friend, and pull your encrypted backups back.
    Recover {
        /// The 24 words (quote them), or use --phrase-file. Leave both out to type them in.
        #[arg(long)]
        phrase: Option<String>,
        #[arg(long)]
        phrase_file: Option<PathBuf>,
        /// A ticket from a friend's `bb node recovery-ticket` (Friends > More > recovery ticket).
        #[arg(long)]
        ticket: String,
        /// Where this node keeps its data (default: inside the bb folder).
        #[arg(long)]
        store: Option<PathBuf>,
        /// Name friends see for you (default: this computer's name).
        #[arg(long)]
        name: Option<String>,
        /// The friend's direct address (ip:port) for LANs; normally not needed.
        #[arg(long)]
        addr: Option<String>,
    },
    /// List built-in plugins.
    Plugins,
    /// Back up an app into a store.
    Backup {
        /// Built-in plugin name (e.g. `vaultwarden`) or path to a plugin manifest.
        plugin: String,
        /// Directory standing in for a backup peer (until the node role exists).
        #[arg(long)]
        store: PathBuf,
        /// Public key to encrypt to (`age1pq1...`). Alternatively use --identity.
        #[arg(long, conflicts_with = "identity")]
        recipient: Option<String>,
        /// Identity file; only its public key is used here.
        #[arg(long)]
        identity: Option<PathBuf>,
        /// Override the plugin's data_dir.
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// `host` (default), `lxc:<name>` or `docker:<name>`.
        #[arg(long)]
        target: Option<String>,
    },
    /// Restore an app from a store.
    Restore {
        plugin: String,
        #[arg(long)]
        store: PathBuf,
        /// Identity file used to decrypt.
        #[arg(long)]
        identity: PathBuf,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        target: Option<String>,
        /// Check the backup (decrypt, unpack, integrity checks) without touching anything live.
        #[arg(long, conflicts_with = "to")]
        verify: bool,
        /// Extract into this new/empty directory instead of restoring in place.
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Show the stored copy of an app.
    Status {
        plugin: String,
        #[arg(long)]
        store: PathBuf,
    },
    /// Set up and manage this machine's agent role (runs app plugins).
    #[command(subcommand)]
    Agent(AgentCmd),
    /// Set up and manage this machine's node role (replicates to friends).
    #[command(subcommand)]
    Node(NodeCmd),
    /// Run this install's roles (agent, node) until stopped.
    Run,
    /// Keep `bb run` going in the background and start it at login.
    #[command(subcommand)]
    Service(ServiceCmd),
    /// Set up this desktop: background service, app-menu entry, and the control page.
    /// Connecting it to your server happens in the page.
    Setup,
    /// Set up this computer as your always-on server: makes your keys, stores backups (yours and
    /// your friends'), starts at boot, and prints the code that connects your desktop.
    Server {
        /// The name friends see for you (default: this computer's name).
        #[arg(long)]
        name: Option<String>,
        /// Where backups are kept (default: inside the bb folder).
        #[arg(long)]
        store: Option<PathBuf>,
    },
    /// Make this server or container a machine your controller manages. Copy the exact command
    /// from the controller page (Computers > Add a computer).
    Connect {
        /// Your public key (`age1pq1...`), shown in the command on the controller page.
        #[arg(long)]
        key: String,
        /// One-time code that links this machine to your storage.
        #[arg(long)]
        node: Option<String>,
        /// The storage machine's address on your network, only if it can't be found by itself.
        #[arg(long)]
        addr: Option<String>,
    },
    /// Make this computer an extra server: a full copy of your main one, which stands in for it
    /// while it is away. Copy the command from the app (Computers > Add an extra server).
    Extra {
        #[arg(long, required_unless_present_any = ["take_over", "keep"])]
        code: Option<String>,
        /// On an extra: the main server is dead, take over now.
        #[arg(long, conflicts_with_all = ["code", "keep"])]
        take_over: bool,
        /// With --take-over: stay the main one, even if the old one comes back.
        #[arg(long, requires = "take_over")]
        for_good: bool,
        /// On a server that took over: stay the main one.
        #[arg(long, conflicts_with = "code")]
        keep: bool,
        #[arg(long)]
        name: Option<String>,
        /// Where to keep the copy.
        #[arg(long)]
        store: Option<PathBuf>,
    },
    /// What the desktop app talks to (not for people).
    #[command(hide = true)]
    Api,
    /// Open the controller as a web page on this machine (127.0.0.1 only).
    Ui {
        #[arg(long, default_value_t = 7777)]
        port: u16,
    },
    /// Open the control page in your browser (starting it if needed). This is what the app-menu
    /// launcher runs, so nobody needs a terminal.
    Open,
    /// Check that this binary runs and say which version and target it is (used by updates).
    #[command(hide = true)]
    Selftest,
    /// Controller: manage enrolled agents from this machine.
    #[command(subcommand)]
    Ctl(CtlCmd),
    /// Show or change this machine's settings (the app's Settings page does the same).
    Settings {
        /// Install new releases by itself: on or off.
        #[arg(long)]
        auto_update: Option<String>,
        /// Where to send alerts (an ntfy topic URL or any URL that takes a POST). "off" clears it.
        #[arg(long)]
        alert_url: Option<String>,
        /// Servers: how much each friend may store here, in GB.
        #[arg(long)]
        quota_gb: Option<f64>,
        /// Servers: friend copies wanted of each item.
        #[arg(long)]
        copies: Option<usize>,
    },
    /// For the maintainer: make the release signing key, sign and check release binaries.
    #[command(subcommand, hide = true)]
    Release(ReleaseCmd),
}

#[derive(Subcommand)]
enum ReleaseCmd {
    /// Make a new release signing key (the secret goes to --out; the public key is printed).
    Keygen {
        #[arg(long)]
        out: PathBuf,
    },
    /// Sign release binaries (bb-<arch>-linux): writes <file>.sig beside each.
    Sign {
        #[arg(long)]
        key: PathBuf,
        #[arg(long)]
        tag: String,
        files: Vec<PathBuf>,
    },
    /// Check release binaries against their .sig files.
    Verify {
        #[arg(long)]
        tag: String,
        files: Vec<PathBuf>,
    },
}

#[derive(Subcommand)]
enum AgentCmd {
    /// Turn on the agent role and say where backups go and which key they encrypt to.
    Init {
        #[arg(long)]
        store: PathBuf,
        /// Public key to encrypt to (`age1pq1...`).
        #[arg(long, conflicts_with = "identity")]
        recipient: Option<String>,
        /// Identity file: its public key is used, and the agent may also restore locally with it.
        #[arg(long)]
        identity: Option<PathBuf>,
    },
    /// Add an app or file set this agent protects.
    AddItem {
        /// Name of the item (what you see in the controller).
        name: String,
        /// Built-in plugin name or manifest path.
        #[arg(long)]
        plugin: String,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Where the app lives: `host` (default), `lxc:<name>` or `docker:<name>`.
        #[arg(long)]
        target: Option<String>,
        /// Back up on this interval, e.g. 30m, 6h, 1d. Catches up if the machine was off.
        #[arg(long)]
        every: Option<String>,
        /// Also back up shortly after the files change (e.g. a KeePassXC database).
        #[arg(long)]
        watch: bool,
        /// Git servers (Forgejo, Gitea): `tips` = the latest commit of every branch, no history
        /// (default); `full` = the whole repositories with history.
        #[arg(long)]
        repos: Option<String>,
    },
    /// Add a set of loose files (game saves, notes, configs) as an item.
    AddFiles {
        name: String,
        /// A file, directory or glob. Repeat for more. `~` is your home folder.
        #[arg(long = "path", required = true)]
        paths: Vec<String>,
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        /// Skip (and ask about) any single file bigger than this. Default 100.
        #[arg(long)]
        max_mb: Option<u64>,
        #[arg(long)]
        every: Option<String>,
        #[arg(long)]
        watch: bool,
    },
    /// Change when an item backs up (`--every off` to stop scheduling it).
    Schedule {
        item: String,
        #[arg(long)]
        every: Option<String>,
        #[arg(long)]
        watch: Option<bool>,
    },
    /// Send backups to your node instead of a folder. Use a ticket from `bb node ticket`,
    /// or `--local` when the node role runs on this same install.
    LinkNode {
        ticket: Option<String>,
        #[arg(long)]
        local: bool,
        #[arg(long)]
        addr: Option<String>,
        /// A controller ticket of this machine's, left on the node for the page to pick up.
        #[arg(long, hide = true)]
        back: Option<String>,
    },
    /// Make a one-time ticket (valid 24 hours) that lets one controller enroll.
    Ticket,
    /// List controllers allowed to manage this agent.
    Controllers,
    /// Stop a controller managing this agent.
    Revoke { name_or_id: String },
}

#[derive(Subcommand)]
enum NodeCmd {
    /// Turn on the node role.
    Init {
        /// Where the node keeps its own copies and friends' replicas.
        #[arg(long)]
        store: PathBuf,
        /// Name friends see for you.
        #[arg(long)]
        name: String,
        /// Most one friend may store here, in GB.
        #[arg(long, default_value_t = 2.0)]
        quota_gb: f64,
        /// Friend copies to keep of each item.
        #[arg(long, default_value_t = 2)]
        copies: usize,
        /// The group identity file. The node can then decrypt for agents that hold no key, and its
        /// node ID is derived from the identity, so a recovery phrase brings back the same ID.
        #[arg(long)]
        identity: Option<PathBuf>,
    },
    /// One-time ticket for one of YOUR machines (agent or controller) to use this node.
    /// A one-use code for adding an extra server (another of your computers that keeps a full copy)
    ExtraCode,
    /// Stop copying to an extra server
    ExtraRemove {
        name: String,
    },
    Ticket,
    /// One-time invite (24 hours) for a friend to join your group.
    Invite,
    /// Join a friend's group with their invite.
    Join {
        invite: String,
        /// Name the group sees for you.
        #[arg(long)]
        name: String,
        /// The inviter's direct address (ip:port) for LANs; normally not needed.
        #[arg(long)]
        addr: Option<String>,
    },
    /// Remove a member from the group (the creator, or someone they appointed).
    Remove {
        name: String,
    },
    /// Leave the group and start a group of one. Friends delete your copies after 6 hours.
    Leave,
    /// Creator only: who may invite people (owner, appointed, everyone), and whom to appoint.
    /// Appointed people may also remove members.
    Group {
        #[arg(long)]
        invite: Option<String>,
        /// A member's name; repeat for more. Replaces who is appointed (left out: no change).
        #[arg(long)]
        appoint: Vec<String>,
    },
    /// Give this node the group identity so it can decrypt for agents that hold no key.
    Key {
        identity: PathBuf,
    },
    /// A ticket a friend can use to rebuild after a total loss (made on a friend's node).
    RecoveryTicket,
    /// List group members.
    Members,
    /// Set a member's direct address (ip:port) for LAN-only groups.
    MemberAddr {
        name: String,
        addr: String,
    },
}

#[derive(Subcommand)]
enum CtlCmd {
    /// Make a one-time invite for a friend, on your node (creator only).
    Invite { node: String },
    /// Make a ticket a friend can use to rebuild after losing everything, on your node.
    RecoveryTicket { node: String },
    /// Ask a node what its friends hold, and make it sync now.
    NodeStatus { node: String },
    /// Freeze the current verified copy of an item on your node and friends.
    Pin {
        node: String,
        item: String,
        /// There is already a pin: replace it (the old one is lost).
        #[arg(long)]
        replace: bool,
    },
    /// Remove the pinned copy.
    Unpin { node: String, item: String },
    /// Start the 6-hour delete countdown for an item.
    Delete { node: String, item: String },
    /// Cancel a pending delete.
    Undelete { node: String, item: String },
    /// Start backing up an item again that you stopped protecting (within the 6 hours).
    /// Run `bb ctl undelete` on the node too, so friends keep their copies.
    Resume { agent: String, item: String },
    /// Download the encrypted copy of an item from the node (or its friends).
    Fetch {
        node: String,
        item: String,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        pinned: bool,
    },
    /// Enroll an agent using the ticket it printed.
    Enroll {
        ticket: String,
        /// What to call this agent here.
        #[arg(long)]
        name: String,
        /// Optional direct address (ip:port) for LANs; normally not needed.
        #[arg(long)]
        addr: Option<String>,
    },
    /// List enrolled agents.
    Agents,
    /// Show the version of every enrolled agent and node, and whether it can be updated.
    Versions,
    /// Update agents and nodes to a new `bb` binary (this controller's own, unless --binary).
    Update {
        /// One agent or node by name. Leave out and use --all for everything.
        target: Option<String>,
        #[arg(long, conflicts_with = "target")]
        all: bool,
        /// A `bb` binary built for the target machine. Defaults to the one running now.
        #[arg(long)]
        binary: Option<PathBuf>,
        /// Only report what would change.
        #[arg(long)]
        check: bool,
        /// Allow installing an older version.
        #[arg(long)]
        force: bool,
    },
    /// Go back to the version a machine ran before its last update.
    Rollback { target: String },
    /// Ask an agent for the state of its items.
    Status { agent: String },
    /// Back up one item now.
    Backup { agent: String, item: String },
    /// Per-item health: last good backup, failures, held sets, last verified restore.
    Health { agent: String },
    /// Decide things about a loose-file set: preview, allow, never, limit, confirm.
    Files {
        agent: String,
        set: String,
        #[command(subcommand)]
        op: FilesCmd,
    },
    /// Restore one item from the current copy.
    Restore {
        agent: String,
        item: String,
        /// Check the backup without touching anything live.
        #[arg(long, conflicts_with = "to")]
        verify: bool,
        /// Extract into this new/empty directory on the agent instead of replacing live data.
        #[arg(long)]
        to: Option<PathBuf>,
        /// Restore the pinned copy instead of the current one.
        #[arg(long, conflicts_with = "deleted")]
        pinned: bool,
        /// The item is pending delete (within 6 hours): cancel the delete everywhere, then restore it.
        #[arg(long)]
        deleted: bool,
    },
}

#[derive(Subcommand)]
enum FilesCmd {
    /// What would be backed up: the total, the largest files, what is skipped.
    Preview,
    /// Back up this over-limit file or pattern anyway.
    Allow { path: String },
    /// Never back this file or pattern up.
    Never { path: String },
    /// Raise the per-file limit, in MB.
    Limit { mb: u64 },
    /// Go ahead with a held set (it grew a lot, files vanished, or everything changed).
    Confirm,
}

fn restore_kind(verify: bool, to: Option<PathBuf>) -> RestoreKind {
    if verify {
        RestoreKind::Verify
    } else if let Some(to) = to {
        RestoreKind::Extract(to)
    } else {
        RestoreKind::InPlace
    }
}

fn print_health(h: &[sched::ItemHealth]) {
    for i in h {
        let when = i.last_ok_age.map(ago).unwrap_or_else(|| "never".into());
        let every = i
            .every_secs
            .map(|e| format!(", every {}", ago_span(e)))
            .unwrap_or_default();
        let ver = i
            .last_verified_age
            .map(|a| format!(", restore last verified {}", ago(a)))
            .unwrap_or_else(|| ", restore never verified".into());
        println!(
            "{:<16} {:<8} last good backup {when}{every}{ver}",
            i.name,
            i.status.to_uppercase()
        );
        if let Some(e) = &i.last_err {
            println!("    error: {e}");
        }
        if let Some(h) = &i.held {
            println!("    held: {h}");
        }
        for n in &i.notes {
            println!("    note: {n}");
        }
    }
}

fn ago_span(s: u64) -> String {
    match s {
        0..=3599 => format!("{} min", s / 60),
        3600..=86399 => format!("{} h", s / 3600),
        _ => format!("{} d", s / 86400),
    }
}

fn print_backup(r: &ops::BackupSummary) {
    match r.outcome {
        ops::Outcome::Unchanged => {
            println!(
                "`{}`: nothing changed since the last backup; nothing was sent.",
                r.item
            );
            for n in &r.notes {
                println!("note: {n}");
            }
        }
        ops::Outcome::Held => println!(
            "`{}` is HELD, nothing was sent and friends' copies are untouched: {}",
            r.item,
            r.held.clone().unwrap_or_default()
        ),
        ops::Outcome::BackedUp => print_backup_done(r),
    }
    for n in &r.notes {
        println!("note: {n}");
    }
    if r.notes.iter().any(|n| n.starts_with("skipped")) {
        println!(
            "Decide about skipped files with `bb ctl files <agent> {} allow|never|limit`.",
            r.item
        );
    }
}

fn print_backup_done(r: &ops::BackupSummary) {
    println!(
        "Backed up `{}`: {} databases, {} files, {} bytes encrypted.\nsha256 {}",
        r.item, r.sqlite, r.files, r.size, r.sha256
    );
}

fn print_restore(r: &ops::RestoreSummary) {
    let label = match &r.kind {
        RestoreKind::Verify => "Verified",
        RestoreKind::Extract(_) => "Extracted",
        RestoreKind::InPlace => "Restored",
        RestoreKind::List => "Listed",
    };
    println!(
        "{label} `{}`: {} files, {} databases passed integrity check{}.",
        r.item,
        r.files,
        r.sqlite_checked,
        if r.healthy { ", app is healthy" } else { "" }
    );
    for w in &r.warnings {
        println!("warning: {w}");
    }
    if let Some(a) = &r.aside {
        println!(
            "Previous data moved aside to {} (delete it once you're happy).",
            a.display()
        );
    }
}

/// "30m", "6h", "1d", "90s", or "off".
pub(crate) fn parse_every(s: &str) -> Result<Option<u64>> {
    let s = s.trim();
    if s == "off" || s == "none" {
        return Ok(None);
    }
    let (n, unit) = s.split_at(s.len().saturating_sub(1));
    let n: u64 = n
        .parse()
        .with_context(|| format!("`{s}` isn't a time like 30m, 6h or 1d"))?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86400,
        _ => anyhow::bail!("`{s}` isn't a time like 30m, 6h or 1d"),
    };
    anyhow::ensure!(secs >= 30, "intervals under 30 seconds aren't useful");
    Ok(Some(secs))
}

pub(crate) fn ago(secs: u64) -> String {
    match secs {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86399 => format!("{} h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86400),
    }
}

fn main() -> Result<()> {
    update::remember_launch();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Agent(c) => agent_cmd(Home::resolve(cli.home)?, c),
        Cmd::Node(c) => node_cmd(Home::resolve(cli.home)?, c),
        Cmd::Run => run(Home::resolve(cli.home)?),
        Cmd::Service(ServiceCmd::Install) => {
            println!("{}", service::install(&Home::resolve(cli.home)?)?);
            Ok(())
        }
        Cmd::Service(ServiceCmd::Uninstall) => {
            println!("{}", service::uninstall(&Home::resolve(cli.home)?)?);
            Ok(())
        }
        Cmd::Connect { key, node, addr } => {
            service::connect(&Home::resolve(cli.home)?, key, node, addr)
        }
        Cmd::Extra {
            code,
            take_over,
            for_good,
            keep,
            name,
            store,
        } => {
            let home = Home::resolve(cli.home)?;
            if take_over {
                println!("{}", extra::ask_take_over(&home, for_good)?);
            } else if keep {
                println!("{}", extra::keep(&home)?);
            } else {
                let code = code.context("which code?")?;
                println!(
                    "{}",
                    rt()?.block_on(extra::join(&home, &code, name, store))?
                );
                service::keep_running(&home);
            }
            Ok(())
        }
        Cmd::Setup => service::setup(&Home::resolve(cli.home)?),
        Cmd::Server { name, store } => service::server(&Home::resolve(cli.home)?, name, store),
        Cmd::Open => service::open_ui(&Home::resolve(cli.home)?),
        Cmd::Api => rt()?.block_on(ui::serve_api(Home::resolve(cli.home)?)),
        Cmd::Ui { port } => rt()?.block_on(ui::serve(Home::resolve(cli.home)?, port)),
        Cmd::Recover {
            phrase,
            phrase_file,
            ticket,
            store,
            name,
            addr,
        } => recover(
            Home::resolve(cli.home)?,
            phrase,
            phrase_file,
            ticket,
            store,
            name,
            addr,
        ),
        Cmd::Selftest => {
            println!(
                "{}",
                serde_json::json!({"ok": true, "version": version::current(), "target": version::target()})
            );
            Ok(())
        }
        Cmd::Ctl(c) => ctl_cmd(Home::resolve(cli.home)?, c),
        Cmd::Settings {
            auto_update,
            alert_url,
            quota_gb,
            copies,
        } => {
            let home = Home::resolve(cli.home)?;
            let auto_update = match auto_update.as_deref() {
                None => None,
                Some("on") => Some(true),
                Some("off") => Some(false),
                Some(x) => anyhow::bail!("--auto-update takes on or off, not `{x}`"),
            };
            let p = update::SettingsPatch {
                auto_update,
                alert_url: alert_url.map(|u| (u != "off").then_some(u)),
                quota_bytes: quota_gb.map(|g| (g * 1e9) as u64),
                copies,
            };
            if p.auto_update.is_some()
                || p.alert_url.is_some()
                || p.quota_bytes.is_some()
                || p.copies.is_some()
            {
                println!("{}", update::apply_settings(&home, &p)?);
            }
            let s = update::settings(&home);
            println!(
                "automatic updates: {}",
                if s.auto_update { "on" } else { "paused" }
            );
            println!(
                "alerts go to: {}",
                s.alert_url.as_deref().unwrap_or("nowhere (not set)")
            );
            if let (Some(q), Some(c)) = (s.quota_bytes, s.copies) {
                println!("each friend may store: {:.1} GB", q as f64 / 1e9);
                println!("friend copies of each item: {c}");
            }
            if let Some(a) = update::read_auto(&home).and_then(|a| a.note) {
                println!("last automatic update check: {a}");
            }
            Ok(())
        }
        Cmd::Release(c) => match c {
            ReleaseCmd::Keygen { out } => {
                let public = release::keygen(&out)?;
                println!("Secret signing key written to {} (back it up somewhere safe and offline; never commit it).", out.display());
                println!(
                    "Public key (goes in RELEASE_KEYS in crates/bb/src/release.rs):\n{public}"
                );
                Ok(())
            }
            ReleaseCmd::Sign { key, tag, files } => {
                anyhow::ensure!(!files.is_empty(), "name the release binaries to sign");
                for p in release::sign(&key, &tag, &files)? {
                    println!("signed: {}", p.display());
                }
                Ok(())
            }
            ReleaseCmd::Verify { tag, files } => {
                for f in &files {
                    release::verify_file(&tag, f)?;
                    println!("good signature: {}", f.display());
                }
                Ok(())
            }
        },
        other => local(other),
    }
}

/// Read the 24 words from the terminal (works under `curl ... | sh`, where stdin is the script).
fn ask_phrase() -> Result<String> {
    use std::io::{BufRead, Write};
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .context("no terminal to type the words into; use --phrase-file")?;
    let mut w = tty.try_clone()?;
    write!(
        w,
        "Type your 24 recovery words, separated by spaces, then press Enter:\n> "
    )?;
    w.flush()?;
    let mut line = String::new();
    std::io::BufReader::new(tty).read_line(&mut line)?;
    Ok(line)
}

fn recover(
    home: Home,
    phrase: Option<String>,
    file: Option<PathBuf>,
    ticket: String,
    store: Option<PathBuf>,
    name: Option<String>,
    addr: Option<String>,
) -> Result<()> {
    let words = match (phrase, file) {
        (Some(p), _) => p,
        (None, Some(f)) => {
            std::fs::read_to_string(&f).with_context(|| format!("reading {}", f.display()))?
        }
        (None, None) => ask_phrase()?,
    };
    let d = bb_core::recovery::derive(&words)?;
    anyhow::ensure!(
        home.config()?.node.is_none(),
        "this install already has a node; recover into a fresh --home"
    );
    home.set_secret_key(&d.node_key)?;
    let idp = home.0.join("identity.txt");
    if !idp.exists() {
        crypto::write_identity_file(
            &idp,
            &crypto::KeyPair {
                identity: d.identity,
                recipient: d.recipient.clone(),
            },
        )?;
    }
    let store = store.unwrap_or_else(|| home.0.join("store"));
    let name = name.unwrap_or_else(service::machine_name);
    home.edit_config(|cfg| {
        cfg.node = Some(home::NodeCfg {
            store,
            quota_bytes: home::default_quota(),
            copies: 2,
            name,
            identity: Some(idp.clone()),
        });
        if !cfg.roles.iter().any(|r| r == "node") {
            cfg.roles.push("node".into());
        }
        Ok(())
    })?;
    println!(
        "Keys restored. This server's ID is {} (the same as before).",
        home.secret_key()?.public()
    );
    println!("{}", rt()?.block_on(node::recover(&home, &ticket, addr))?);
    match service::install(&home) {
        Ok(msg) => println!("{msg}"),
        Err(e) => println!(
            "Couldn't start the background service ({e:#}). Start it yourself with `bb run`."
        ),
    }
    println!("\nIn the Buddybackup app on your desktop, paste this code to connect to this server again:\n\n{}\n", net::make_pair_code(&home)?);
    Ok(())
}

fn rt() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}

fn run(home: Home) -> Result<()> {
    let _only = service::only_one(&home)?;
    // With no role yet, `bb run` waits until the desktop is connected to a server.
    update::on_start(&home);
    service::prefetch_app(&home);
    rt()?.block_on(net::run(home))
}

fn agent_cmd(home: Home, c: AgentCmd) -> Result<()> {
    match c {
        AgentCmd::Init {
            store,
            recipient,
            identity,
        } => {
            let recipient = match (recipient, &identity) {
                (Some(r), _) => {
                    crypto::parse_recipient(&r)?;
                    r
                }
                (None, Some(p)) => crypto::recipient_from_identity_file(p)?,
                (None, None) => anyhow::bail!("give --recipient or --identity"),
            };
            home.edit_config(|cfg| {
                // Keep what an earlier `agent init` set up: its items and its link to a node.
                let (items, node) = cfg
                    .agent
                    .take()
                    .map(|a| (a.items, a.node))
                    .unwrap_or_default();
                cfg.agent = Some(home::AgentCfg {
                    store,
                    recipient,
                    node,
                    identity,
                    items,
                });
                if !cfg.roles.iter().any(|r| r == "agent") {
                    cfg.roles.push("agent".into());
                }
                Ok(())
            })?;
            println!(
                "Agent role enabled. Node id: {}",
                home.secret_key()?.public()
            );
            println!("Next: `bb agent add-item <name> --plugin <plugin>`, then `bb agent ticket` and `bb run` (or `bb service install`).");
        }
        AgentCmd::AddItem {
            name,
            plugin,
            data_dir,
            target,
            every,
            watch,
            repos,
        } => {
            net::check_item_name(&name)?;
            Manifest::load(&plugin)?; // reject typos now, not at 3am
            check_repos_mode(repos.as_deref())?;
            bb_core::exec::Target::from_opt(target.as_deref())?;
            let every_secs = every.as_deref().map(parse_every).transpose()?.flatten();
            home.edit_config(|cfg| {
                let a = cfg.agent.as_mut().context("run `bb agent init` first")?;
                anyhow::ensure!(
                    !a.items.iter().any(|i| i.name == name),
                    "there is already an item called `{name}`"
                );
                let mut it = home::ItemCfg::new(&name, &plugin);
                (
                    it.data_dir,
                    it.target,
                    it.every_secs,
                    it.watch,
                    it.repos_mode,
                ) = (data_dir, target, every_secs, watch, repos);
                a.items.push(it);
                Ok(())
            })?;
            println!("Added `{name}`. A running `bb run` picks it up by itself.");
        }
        AgentCmd::AddFiles {
            name,
            paths,
            exclude,
            max_mb,
            every,
            watch,
        } => {
            net::check_item_name(&name)?;
            let every_secs = every.as_deref().map(parse_every).transpose()?.flatten();
            let paths = absolute_paths(paths)?;
            home.edit_config(|cfg| {
                let a = cfg.agent.as_mut().context("run `bb agent init` first")?;
                anyhow::ensure!(
                    !a.items.iter().any(|i| i.name == name),
                    "there is already an item called `{name}`"
                );
                let mut it = home::ItemCfg::new(&name, "files");
                it.files = Some(bb_core::files::FileSetCfg {
                    paths,
                    exclude,
                    max_file_mb: max_mb,
                    priority: 0,
                });
                (it.every_secs, it.watch) = (every_secs, watch);
                a.items.push(it);
                Ok(())
            })?;
            println!(
                "Added file set `{name}`. Preview it first: `bb ctl files <agent> {name} preview`."
            );
        }
        AgentCmd::Schedule { item, every, watch } => {
            let every = every.as_deref().map(parse_every).transpose()?;
            home.edit_config(|cfg| {
                let a = cfg.agent.as_mut().context("run `bb agent init` first")?;
                let it = a
                    .items
                    .iter_mut()
                    .find(|i| i.name == item)
                    .with_context(|| format!("no item `{item}`"))?;
                if let Some(e) = every {
                    it.every_secs = e;
                }
                if let Some(w) = watch {
                    it.watch = w;
                }
                Ok(())
            })?;
            println!("Saved. A running `bb run` uses it from now on.");
        }
        AgentCmd::LinkNode {
            ticket,
            local,
            addr,
            back,
        } => {
            let cfg = home.config()?;
            anyhow::ensure!(cfg.agent.is_some(), "run `bb agent init` first");
            let link = if local {
                anyhow::ensure!(
                    cfg.roles.iter().any(|r| r == "node"),
                    "this install has no node role; run `bb node init`"
                );
                home::NodeRef {
                    id: home.secret_key()?.public().to_string(),
                    addr: None,
                }
            } else {
                let t = ticket.context("give a ticket from `bb node ticket`, or --local")?;
                let id = rt()?.block_on(net::enroll_raw(&home, &t, addr.clone(), back))?;
                home::NodeRef { id, addr }
            };
            home.edit_config(|cfg| {
                cfg.agent
                    .as_mut()
                    .context("run `bb agent init` first")?
                    .node = Some(link);
                Ok(())
            })?;
            println!("Backups now go to your node.");
        }
        AgentCmd::Ticket => {
            home.agent_cfg()?;
            println!("{}", net::make_ticket(&home, net::TicketFor::Controller)?);
            eprintln!("One use, valid for 24 hours. On your controller: bb ctl enroll <ticket> --name <name>");
        }
        AgentCmd::Controllers => {
            for c in home.controllers() {
                println!("{}  {}", &c.id[..12], c.name);
            }
        }
        AgentCmd::Revoke { name_or_id } => {
            let n = name_or_id.trim();
            anyhow::ensure!(
                n.len() >= 4,
                "give a controller's name, or at least 4 characters of its id"
            );
            home.locked(|| {
                let mut cs = home.controllers();
                let matches: Vec<String> = cs
                    .iter()
                    .filter(|c| c.name == n || c.id.starts_with(n))
                    .map(|c| c.name.clone())
                    .collect();
                anyhow::ensure!(!matches.is_empty(), "no such controller");
                anyhow::ensure!(
                    matches.len() == 1,
                    "that matches more than one controller ({}); be more specific",
                    matches.join(", ")
                );
                cs.retain(|c| c.name != n && !c.id.starts_with(n));
                home.save_controllers(&cs)
            })?;
            println!("Revoked. It takes effect on its next request.");
        }
    }
    Ok(())
}

fn node_cmd(home: Home, c: NodeCmd) -> Result<()> {
    match c {
        NodeCmd::Init {
            store,
            name,
            quota_gb,
            copies,
            identity,
        } => {
            anyhow::ensure!(copies >= 1, "copies must be at least 1");
            let identity = match identity {
                Some(p) => {
                    ops::load_identity(&p)?;
                    let text = std::fs::read_to_string(&p)?;
                    let line = text
                        .lines()
                        .map(str::trim)
                        .find(|l| l.starts_with("AGE-SECRET-KEY-PQ-"))
                        .context("no key in the identity file")?;
                    home.set_secret_key(&bb_core::recovery::node_key_from_identity(line)?)?;
                    Some(std::fs::canonicalize(&p)?)
                }
                None => None,
            };
            home.edit_config(|cfg| {
                cfg.node = Some(home::NodeCfg {
                    store,
                    quota_bytes: (quota_gb * 1e9) as u64,
                    copies,
                    name: name.clone(),
                    identity,
                });
                if !cfg.roles.iter().any(|r| r == "node") {
                    cfg.roles.push("node".into());
                }
                Ok(())
            })?;
            let me = home.secret_key()?.public().to_string();
            if home.group_meta().is_none() {
                // This node starts a group and signs its member list; only it can invite.
                group::first_list(&home, &name)?;
            }
            println!("Node role enabled. Node id: {me}");
            println!("Next: `bb node invite` to bring a friend in, `bb node ticket` to connect your own agents, then `bb run`.");
        }
        NodeCmd::ExtraCode => {
            println!("{}", extra::make_code(&home)?);
            eprintln!("One use, 24 hours. On the other computer: bb extra --code <code>");
        }
        NodeCmd::ExtraRemove { name } => println!("{}", extra::remove(&home, &name)?),
        NodeCmd::Ticket => {
            home.node_cfg()?;
            println!("{}", net::make_ticket(&home, net::TicketFor::Controller)?);
            eprintln!("One use, 24 hours. On your agent: bb agent link-node <ticket>. On your controller: bb ctl enroll <ticket> --name node");
        }
        NodeCmd::Invite => {
            println!("{}", node::make_invite(&home)?);
            eprintln!(
                "One use, 24 hours. Your friend runs: bb node join <invite> --name <their name>"
            );
        }
        NodeCmd::Join { invite, name, addr } => {
            println!(
                "{}",
                rt()?.block_on(async {
                    let ep = net::endpoint(&home, vec![]).await?;
                    let lock = tokio::sync::Mutex::new(());
                    let r = node::join(&home, &ep, &lock, &invite, &name, addr).await;
                    ep.close().await;
                    r
                })?
            );
        }
        NodeCmd::Remove { name } => println!(
            "{}",
            with_node(
                &home,
                |n| async move { node::remove_member(&n, &name).await }
            )?
        ),
        NodeCmd::Leave => println!(
            "{}",
            with_node(&home, |n| async move { node::leave_group(&n).await })?
        ),
        NodeCmd::Group { invite, appoint } => match invite {
            None => {
                let v = node::group_view(&home).context("this node isn't in a group")?;
                println!(
                    "creator: {}\nyou: {}\nwho may invite: {}\nappointed: {}",
                    v.creator,
                    v.role,
                    v.policy,
                    if v.admins.is_empty() {
                        "nobody".into()
                    } else {
                        v.admins.join(", ")
                    }
                );
            }
            Some(p) => {
                // Without --appoint, keep whoever is appointed now.
                let appoint = if appoint.is_empty() {
                    node::group_view(&home)
                        .map(|v| v.admins)
                        .unwrap_or_default()
                } else {
                    appoint
                };
                println!(
                    "{}",
                    with_node(&home, |n| async move {
                        node::group_settings(&n, &p, &appoint).await
                    })?
                )
            }
        },
        NodeCmd::Key { identity } => {
            ops::load_identity(&identity)?; // must be a valid identity file
            let p = std::fs::canonicalize(&identity)?;
            home.edit_config(|cfg| {
                cfg.node
                    .as_mut()
                    .context("run `bb node init` first")?
                    .identity = Some(p);
                Ok(())
            })?;
            println!("This node can now decrypt for your agents. Restart `bb run` to use it.");
        }
        NodeCmd::RecoveryTicket => {
            println!("{}", node::make_recovery_ticket(&home)?);
            eprintln!("No secret in it. Give it to the friend who lost their setup; they run `bb recover`.");
        }
        NodeCmd::Members => {
            let me = home.secret_key()?.public().to_string();
            for m in home.members() {
                println!(
                    "{:<14} {}{}{}",
                    m.name,
                    &m.id[..12],
                    if m.id == me { "  (you)" } else { "" },
                    m.addr.map(|a| format!("  {a}")).unwrap_or_default()
                );
            }
        }
        NodeCmd::MemberAddr { name, addr } => {
            home.locked(|| {
                let mut m = home.members();
                let x = m
                    .iter_mut()
                    .find(|x| x.name == name)
                    .with_context(|| format!("no member called `{name}`"))?;
                x.addr = Some(addr);
                home.save_members(&m)
            })?;
            println!("Saved.");
        }
    }
    Ok(())
}

fn node_resp(r: node::OwnerResp) -> Result<()> {
    match r {
        node::OwnerResp::Ok { note } => println!("{note}"),
        node::OwnerResp::Err(e) => anyhow::bail!("{e}"),
        node::OwnerResp::Status(s) => return print_node_status(s),
        _ => {}
    }
    Ok(())
}

fn print_node_status(s: node::NodeStatus) -> Result<()> {
    println!("wanted friend copies: {}", s.wanted_copies);
    if s.peers.is_empty() {
        println!("  no friends in your group yet; invite one with `bb node invite`");
    }
    for p in &s.peers {
        if p.reachable {
            println!(
                "  friend {:<12} holds {} of your items, {} of {} MB used, {}",
                p.name,
                p.holding,
                p.used / 1_000_000,
                p.quota / 1_000_000,
                p.version
                    .as_deref()
                    .map_or("an old bb (before 0.3)".to_string(), |v| format!("bb {v}"))
            );
        } else {
            println!("  friend {:<12} UNREACHABLE", p.name);
        }
    }
    for i in &s.items {
        let mut extra = String::new();
        if i.state.pinned.is_some() {
            extra.push_str(&format!(", pinned on [{}]", i.pin_holders.join(", ")));
        }
        if let Some(d) = i.state.pending_delete {
            let left = d.saturating_sub(home::now());
            extra.push_str(&format!(
                ", PENDING DELETE, leaves friends in {}:{:02}:{:02}",
                left / 3600,
                left % 3600 / 60,
                left % 60
            ));
        }
        println!("  {:<16} on [{}]{extra}", i.name, i.holders.join(", "));
    }
    for w in &s.warnings {
        println!("warning: {w}");
    }
    Ok(())
}

fn ctl_cmd(home: Home, c: CtlCmd) -> Result<()> {
    home.ensure_local_controller()?;
    let rt = rt()?;
    let short = Duration::from_secs(60);
    let long = Duration::from_secs(30 * 60);
    match c {
        CtlCmd::Invite { node } => {
            node_resp(rt.block_on(net::ask_node(&home, &node, node::OwnerReq::Invite, None))?)?
        }
        CtlCmd::RecoveryTicket { node } => node_resp(rt.block_on(net::ask_node(
            &home,
            &node,
            node::OwnerReq::RecoveryTicket,
            None,
        ))?)?,
        CtlCmd::NodeStatus { node } => {
            node_resp(rt.block_on(net::ask_node(&home, &node, node::OwnerReq::Status, None))?)?
        }
        CtlCmd::Pin {
            node,
            item,
            replace,
        } => node_resp(rt.block_on(net::ask_node(
            &home,
            &node,
            node::OwnerReq::Pin { item, replace },
            None,
        ))?)?,
        CtlCmd::Unpin { node, item } => node_resp(rt.block_on(net::ask_node(
            &home,
            &node,
            node::OwnerReq::Unpin { item },
            None,
        ))?)?,
        CtlCmd::Delete { node, item } => node_resp(rt.block_on(net::ask_node(
            &home,
            &node,
            node::OwnerReq::Delete { item },
            None,
        ))?)?,
        CtlCmd::Undelete { node, item } => node_resp(rt.block_on(net::ask_node(
            &home,
            &node,
            node::OwnerReq::Undelete { item },
            None,
        ))?)?,
        CtlCmd::Fetch {
            node,
            item,
            out,
            pinned,
        } => {
            match rt.block_on(net::ask_node(
                &home,
                &node,
                node::OwnerReq::Get { item, pinned },
                Some(&out),
            ))? {
                node::OwnerResp::Blob { sha256, size } => println!(
                    "Fetched {size} bytes to {} (sha256 {sha256}, checked).",
                    out.display()
                ),
                node::OwnerResp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer from the node"),
            }
        }
        CtlCmd::Enroll { ticket, name, addr } => {
            rt.block_on(net::enroll(&home, &ticket, &name, addr))?;
            println!("Enrolled `{name}`. Try: bb ctl status {name}");
        }
        CtlCmd::Agents => {
            for a in home.agents() {
                println!("{:<16} {}", a.name, &a.id[..12]);
            }
        }
        CtlCmd::Versions => {
            let mine = version::current();
            println!("this controller: bb {mine} ({})", version::target());
            for a in home.agents() {
                match rt.block_on(update::get_info(&home, &a.name)) {
                    Ok(i) => {
                        let flag = match version::cmp(&i.version, mine) {
                            std::cmp::Ordering::Less => "  UPDATE AVAILABLE",
                            std::cmp::Ordering::Greater => "  (newer than this controller)",
                            _ => "",
                        };
                        let mut extra = String::new();
                        if let Some(u) = &i.last_update {
                            extra = format!("  last update {}->{}: {}", u.from, u.to, u.status);
                        }
                        if !i.can_update {
                            extra.push_str("  [cannot self-update: binary not writable]");
                        }
                        println!(
                            "{:<16} {:<14} {:<8} {}{flag}{extra}",
                            a.name,
                            i.roles.join("+"),
                            i.version,
                            i.target
                        );
                    }
                    Err(e) => println!("{:<16} UNREACHABLE: {e:#}", a.name),
                }
            }
        }
        CtlCmd::Update {
            target,
            all,
            binary,
            check,
            force,
        } => {
            anyhow::ensure!(target.is_some() || all, "name one agent/node, or use --all");
            let bin = match binary {
                Some(b) => b,
                None => update::own_binary()?,
            };
            let (ver, tgt) = update::binary_version(&bin).context("checking the binary to push")?;
            println!("pushing bb {ver} ({tgt}) from {}", bin.display());
            let mut names: Vec<(String, bool)> = vec![];
            for a in home.agents() {
                if target.as_deref().is_none_or(|t| t == a.name) {
                    let info = rt.block_on(update::get_info(&home, &a.name));
                    let is_node = info
                        .as_ref()
                        .map(|i| i.roles.iter().any(|r| r == "node"))
                        .unwrap_or(false);
                    match info {
                        Ok(i) if i.target != tgt => println!(
                            "{:<16} skipped: it is {} and this binary is {tgt}",
                            a.name, i.target
                        ),
                        Ok(_) => names.push((a.name.clone(), is_node)),
                        Err(e) => println!("{:<16} skipped: {e:#}", a.name),
                    }
                }
            }
            anyhow::ensure!(
                target.is_none() || !names.is_empty(),
                "nothing to do for `{}`",
                target.unwrap_or_default()
            );
            // Agents first, nodes last, one at a time: if something is wrong, stop early.
            names.sort_by_key(|(_, n)| *n);
            for (name, _) in names {
                if check {
                    let i = rt.block_on(update::get_info(&home, &name))?;
                    let what = if version::cmp(&i.version, &ver) == std::cmp::Ordering::Equal {
                        "up to date".to_string()
                    } else {
                        format!("would go {} -> {ver}", i.version)
                    };
                    println!("{name:<16} {what}");
                    continue;
                }
                let o = rt.block_on(update::update_one(
                    &home,
                    &name,
                    &bin,
                    &ver,
                    force,
                    Duration::from_secs(90),
                ));
                println!(
                    "{:<16} {}{}",
                    o.agent,
                    if o.ok { "" } else { "FAILED: " },
                    o.text
                );
                anyhow::ensure!(
                    o.ok,
                    "stopped after `{}` failed; the rest were not touched",
                    o.agent
                );
            }
        }
        CtlCmd::Rollback { target } => println!(
            "{target}: {}",
            rt.block_on(update::rollback_one(&home, &target))?
        ),
        CtlCmd::Status { agent } => {
            match rt.block_on(net::ask(&home, &agent, net::Req::Status, short))? {
                net::Resp::Status {
                    version,
                    can_restore,
                    items,
                    warnings,
                    attention,
                    ..
                } => {
                    println!(
                        "{agent}: bb {version}{}",
                        if can_restore {
                            ""
                        } else {
                            ", holds no decryption key"
                        }
                    );
                    for i in items {
                        let c = i.copy;
                        if i.stopped {
                            println!("  {:<16} STOPPED (being removed from friends; undo with `bb ctl undelete <node> {}` and `bb ctl resume {agent} {}`)", i.name, i.name, i.name);
                            continue;
                        }
                        match (c.error, c.age_secs, c.size) {
                            (Some(e), _, _) => println!("  {:<16} PROBLEM: {e}", i.name),
                            (None, Some(a), Some(sz)) => {
                                println!("  {:<16} {} bytes, verified {}", i.name, sz, ago(a))
                            }
                            _ => println!("  {:<16} no backup yet", i.name),
                        }
                        if let Some(n) = i.node {
                            println!(
                                "    friend copies {}/{} on [{}]",
                                n.holders.len(),
                                n.wanted,
                                n.holders.join(", ")
                            );
                            if n.pinned {
                                println!("    pinned on [{}]", n.pin_holders.join(", "));
                            }
                            if let Some(d) = n.pending_delete_secs {
                                println!(
                                    "    PENDING DELETE, leaves friends in {}:{:02}:{:02}",
                                    d / 3600,
                                    d % 3600 / 60,
                                    d % 60
                                );
                            }
                        }
                    }
                    for w in warnings {
                        println!("warning: {w}");
                    }
                    if !attention.is_empty() {
                        println!("needs attention:");
                        for a in attention {
                            println!("  - {a}");
                        }
                    }
                }
                net::Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer from the agent"),
            }
        }
        CtlCmd::Resume { agent, item } => {
            match rt.block_on(net::ask(&home, &agent, net::Req::Resume { item }, short))? {
                net::Resp::Text(t) => println!("{t}"),
                net::Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer from the agent"),
            }
        }
        CtlCmd::Health { agent } => {
            match rt.block_on(net::ask(&home, &agent, net::Req::Health, short))? {
                net::Resp::Health(h) => print_health(&h),
                net::Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer from the agent"),
            }
        }
        CtlCmd::Files { agent, set, op } => {
            let op = match op {
                FilesCmd::Preview => net::FilesOp::Preview,
                FilesCmd::Allow { path } => net::FilesOp::Allow(path),
                FilesCmd::Never { path } => net::FilesOp::Never(path),
                FilesCmd::Limit { mb } => net::FilesOp::Limit(mb),
                FilesCmd::Confirm => net::FilesOp::Confirm,
            };
            match rt.block_on(net::ask(
                &home,
                &agent,
                net::Req::Files { item: set, op },
                short,
            ))? {
                net::Resp::Text(t) => println!("{}", t.trim_end()),
                net::Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer from the agent"),
            }
        }
        CtlCmd::Backup { agent, item } => {
            match rt.block_on(net::ask(&home, &agent, net::Req::Backup { item }, long))? {
                net::Resp::Backup(r) => print_backup(&r),
                net::Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer from the agent"),
            }
        }
        CtlCmd::Restore {
            agent,
            item,
            verify,
            to,
            pinned,
            deleted,
        } => {
            let kind = restore_kind(verify, to);
            let which = if pinned {
                net::Which::Pinned
            } else if deleted {
                net::Which::Deleted
            } else {
                net::Which::Current
            };
            match rt.block_on(net::ask(
                &home,
                &agent,
                net::Req::Restore { item, kind, which },
                long,
            ))? {
                net::Resp::Restore(r) => print_restore(&r),
                net::Resp::Err(e) => anyhow::bail!("{e}"),
                _ => anyhow::bail!("unexpected answer from the agent"),
            }
        }
    }
    Ok(())
}

fn local(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Keygen {
            out,
            phrase,
            save_phrase,
        } => {
            let kp = if phrase {
                let words = bb_core::recovery::new_phrase()?;
                let d = bb_core::recovery::derive(&words)?;
                if let Some(f) = &save_phrase {
                    use std::io::Write;
                    use std::os::unix::fs::OpenOptionsExt;
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(f)?
                        .write_all(words.to_string().as_bytes())?;
                } else {
                    println!(
                        "YOUR RECOVERY PHRASE. Write it on paper now; it is shown only once.\n"
                    );
                    println!("    {words}\n");
                    println!("Anyone with these words can read your backups. With them (and a friend) you can rebuild everything.");
                }
                crypto::KeyPair {
                    identity: d.identity,
                    recipient: d.recipient,
                }
            } else {
                crypto::generate()
            };
            crypto::write_identity_file(&out, &kp)?;
            if save_phrase.is_none() {
                println!("Wrote {} (mode 0600).", out.display());
                println!("Public key (safe to share): {}", kp.recipient);
                println!("\nKeep the identity file safe and OFFLINE-backed-up. Without it your backups can't be decrypted.");
            }
        }
        Cmd::Plugins => {
            for n in bb_core::builtin_plugin_names() {
                if *n == "files" {
                    println!("{n:<14} loose files: named sets of paths with size guardrails (`bb agent add-files`)");
                    continue;
                }
                let m = Manifest::load(n)?;
                println!("{n:<14} {}", m.plugin.description);
            }
        }
        Cmd::Backup {
            plugin,
            store,
            recipient,
            identity,
            data_dir,
            target,
        } => {
            let manifest = Manifest::load(&plugin)?;
            let recipient = match (recipient, identity) {
                (Some(r), _) => crypto::parse_recipient(&r)?,
                (None, Some(p)) => {
                    crypto::parse_recipient(&crypto::recipient_from_identity_file(&p)?)?
                }
                (None, None) => anyhow::bail!("give --recipient or --identity"),
            };
            let name = &manifest.plugin.name;
            let mut spec = ops::ItemSpec::simple(&plugin, name, data_dir.as_deref());
            spec.target = target;
            let r = ops::backup(&spec, &store, &recipient)?;
            print_backup(&r);
        }
        Cmd::Restore {
            plugin,
            store,
            identity,
            data_dir,
            target,
            verify,
            to,
        } => {
            let manifest = Manifest::load(&plugin)?;
            let id = ops::load_identity(&identity)?;
            let kind = restore_kind(verify, to);
            let mut spec =
                ops::ItemSpec::simple(&plugin, &manifest.plugin.name, data_dir.as_deref());
            spec.target = target;
            let r = ops::restore_item(&spec, &store, &id, kind)?;
            print_restore(&r);
        }
        Cmd::Status { plugin, store } => {
            let manifest = Manifest::load(&plugin)?;
            let store = LocalStore::open(&store)?;
            let (_blob, meta) = store
                .current_verified(&manifest.plugin.name)
                .context("status")?;
            println!(
                "`{}`: verified copy, {} bytes, sha256 {}, created {}s ago",
                manifest.plugin.name,
                meta.size,
                meta.sha256,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_secs()
                    .saturating_sub(meta.created_unix)
            );
        }
        _ => unreachable!(),
    }
    Ok(())
}

/// Make file-set paths absolute, so they don't depend on where `bb run` happens to start.
fn absolute_paths(paths: Vec<String>) -> Result<Vec<String>> {
    let cwd = std::env::current_dir()?;
    Ok(paths
        .into_iter()
        .map(|p| {
            if p.starts_with('/') || p.starts_with('~') {
                p
            } else {
                cwd.join(&p).to_string_lossy().into_owned()
            }
        })
        .collect())
}

pub(crate) fn check_repos_mode(r: Option<&str>) -> Result<()> {
    anyhow::ensure!(matches!(r, None | Some("tips") | Some("full")), "--repos must be `tips` (latest commit of every branch, the default) or `full` (all history)");
    Ok(())
}

#[derive(clap::Subcommand)]
enum ServiceCmd {
    /// Start `bb run` at login (or, run by root, at boot) and keep it running. Works with
    /// systemd and runit.
    Install,
    /// Stop starting it at login.
    Uninstall,
}

/// Run one group change from the command line with a short-lived endpoint.
fn with_node<F, Fut>(home: &Home, f: F) -> Result<String>
where
    F: FnOnce(node::Node) -> Fut,
    Fut: std::future::Future<Output = Result<String>>,
{
    rt()?.block_on(async {
        let ep = net::endpoint(home, vec![]).await?;
        let n = node::Node::new(std::sync::Arc::new(Home(home.0.clone())), ep.clone());
        let r = f(n).await;
        ep.close().await;
        r
    })
}
