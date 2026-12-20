# Testing M4: more plugins, recovery, health, updates and the controller UI

Everything here passes automatically on one machine (`tests/e2e-m4.sh`, `tests/e2e-update.sh`,
`tests/e2e-recover.sh`). The parts below need *your* machines, so they're yours to run. Nothing
here needs you to give anyone access to your server: you run the commands.

Build once and copy `dist/bb` (a static binary, no dependencies) to each machine:

```bash
cargo build --release --target x86_64-unknown-linux-musl
cp target/x86_64-unknown-linux-musl/release/bb dist/bb
```

## 0. A desktop with KeePassXC (agent, node and controller on one computer)

On the desktop (Linux):

```bash
bb setup --name alex                       # first: your own group
bb setup --name alex --invite <invite>     # or: join a friend's group (they make one under Friends > Invite)
```

It makes your recovery key (**write the 24 words down**), sets up storage for friends' copies, and
starts bb in the background at login. Run it again any time; it only does what's missing.
Then `bb ui`, open the link, choose **Protect something > KeePassXC**. If your database is on this
computer the page suggests its folder. Check:

* Save the database in KeePassXC: within about 20 seconds a backup runs by itself (Home shows "backed up just now").
* Restart the computer: bb is running again without you doing anything (`bb ctl status "this computer"`).
* Details > Restore saves a copy into a folder; open that file in KeePassXC. It never overwrites your database.
* If the database also uses a key file, keep it in the same folder: it is included.
* On Linux, to keep it running while logged out: `loginctl enable-linger $USER`.

Stop it starting at login with `bb service uninstall`.

## 0b. Adding a container (Vaultwarden, Forgejo, Gitea in their own LXC)

Needs section 0 done on your desktop first (it gives you the controller page and the storage).

1. `bb ui`, then Computers, then Add a computer, then Make the command. It shows one line: `bb connect --key age1pq1… --node bbenr1-…`.
2. Paste it in the container as root (LXC: `lxc exec <container> -- sh`). It downloads `bb` from the GitHub release and installs it. If the container can't reach your desktop by name, add `--addr <desktop-ip>:<port>` at the end (the port is in `<bb home>/local-addr` on the desktop).
3. It prints a `bbenr1-…` code. Paste it in the same dialog under "Already ran the command there?", give the container a name, and Add.
4. Home, then Protect something, pick the container, pick Vaultwarden or Forgejo, and follow the page.

As root it installs a system service (starts at boot; no `loginctl enable-linger`, which only matters for a normal user on a desktop). Check: `lxc exec <container> -- systemctl status buddybackup`, then reboot the container and confirm it comes back. In a container without systemd (many Docker images) it says so and tells you the command to run; make that the container's start command.

Automatic check of everything except the real service install: `tests/e2e-container.sh`.

## 1. Apps in another container (docker / lxc targets)

The agent can run on the LXC host (or any machine that has the `lxc` / `docker` command) and
reach an app inside a container. Nothing needs installing in the container.

```bash
# On the Proxmox/LXC host, with the lxc command available:
bb agent add-item vaultwarden --plugin vaultwarden --target lxc:vaultwarden --every 6h
# Docker instead:
bb agent add-item forgejo --plugin ./forgejo.toml --target docker:forgejo --every 12h
```

What to check: `bb ctl backup <agent> vaultwarden` succeeds; `bb ctl restore <agent> vaultwarden --to /tmp/vw-check`
puts the files on the agent's machine. Only then try `--verify`, and last of all an in-place restore
on a spare container.

## 2. Forgejo / Gitea

Copy `plugins/forgejo.toml` (or `gitea.toml`), set the paths and the user the service runs as, then
`bb agent add-item forgejo --plugin ./forgejo.toml`. The database, settings, issues, PRs and users
always go. For the git repositories you choose:

* **tips (default):** the latest commit of every branch and tag, no history. Small. Needs `git`
  where the app lives. Add `--repos tips` (or leave it out).
* **full:** the whole git server, history included: `--repos full`. If the repositories are over
  `repos_cap_mb` (default 1024), the backup falls back to tips and says so; raise the number if you want
  full history of a big server.

A restore places the dump file; in tips mode each repository is a `repos-tips/<owner>/<repo>.git.tar`
next to it (untar each into its repository folder). Unzipping the dump back into Forgejo is manual
(the plugin prints the steps). Tips restores shallow repositories: no `git log` past the last commit,
and anyone with a full clone can push the history back.

## 3. KeePassXC and 1Password

* KeePassXC: `bb agent add-item keys --plugin keepassxc --data-dir ~/Passwords --watch`. Save the
  database in KeePassXC and, about 20 seconds after it goes quiet, a backup runs by itself. A broken
  or half-written `.kdbx` is refused and the last good copy is kept.
* 1Password: it has no way to dump an account unattended, so export to a folder
  (File > Export > 1PUX) and watch it: `bb agent add-item op --plugin onepassword --data-dir ~/1password-export --watch`.
  The export is plain text. bb encrypts it before it leaves the machine, but delete old exports yourself.

## 4. Loose files

```bash
bb agent add-files saves --path "~/.local/share/Steam/userdata" --path "~/Documents/notes" --every 1d
bb ctl files <agent> saves preview        # what goes, the total, the biggest files, what is skipped
bb ctl backup <agent> saves
bb ctl files <agent> saves allow /path/to/big.bin     # or: never <path>, limit <MB>
bb ctl files <agent> saves confirm        # when a set is HELD
```

A set is *held* (nothing sent, friends' copies untouched) when it grows 10x or 200 MB, when half its
files vanish (an unmounted drive), or when nearly every file changes at once. Held sets are listed
in "needs attention" and in the UI with a "Go ahead" button.

## 5. Scheduling and health

`--every 6h` backs up on an interval and *catches up*: a laptop that was off just runs when it is
back. `bb ctl health <agent>` shows, per item, the last good backup, failures, held sets and when a
restore was last verified. Run `bb ctl restore <agent> <item> --verify` now and then; it proves
your backup can actually be opened.

## 6. Restore when the agent holds no key

Give the node the group identity once (`bb node key identity.txt`, then restart `bb run`). Agents
then restore through the node: it fetches (friends if needed), decrypts, and streams the plain
snapshot to the agent over the encrypted connection. Restore a pinned copy with `--pinned`; an
item still inside its 6-hour delete window with `--deleted`.

## 7. Recovery after losing everything

Set up with a phrase so this is possible:

```bash
bb keygen --phrase --out identity.txt        # shows 24 words once. Write them on paper.
bb node init --store /srv/bb --name me --identity identity.txt
```

After a total loss, on a fresh machine, with one friend online:

```bash
# friend:   bb node recovery-ticket
bb recover --phrase "word1 ... word24" --ticket <their ticket> --store /srv/bb --name me
bb run
```

The node comes back with the same node ID, so friends need no re-invite, and it pulls your
encrypted copies back from them. Then re-create your agents with `bb agent init --identity ~/.bb/identity.txt`.
Try this with a spare machine before you need it.

## 8. Group membership

Only the group's creator (the node that ran `bb node init` first) can invite or remove people.
The member list is signed by the creator, so a friend can't add a stranger. `bb node remove <name>`
drops someone; they are refused from then on.

## 9. Updating your machines

From the controller: `bb ctl versions` lists every agent and node and its version.

```bash
bb ctl update --all --check                    # what would change
bb ctl update --all                            # agents first, then nodes, one at a time
bb ctl update homelab-node --binary ./bb       # one machine, from a binary you built
bb ctl rollback homelab-node                   # go back to the version it had before
```

Each machine checks the file's checksum, runs it (`bb selftest`), confirms it is built for the same
CPU/OS, keeps the old binary, swaps the new one in and restarts itself in place (same process ID, so
systemd doesn't notice). If the new version doesn't come back, the controller rolls it back; if it
keeps crashing on start, the machine rolls itself back after three tries. A machine only accepts
updates from controllers you enrolled. The binary's folder must be writable by the user `bb run`
uses (for example `/usr/local/bin` when it runs as root); otherwise `bb ctl versions` says so.

## 10. The controller UI

```bash
bb ui
```

It prints a link like `http://127.0.0.1:7777/#<key>`; open it in your browser on that machine. It
only listens on 127.0.0.1 and needs the key in the link. To reach it from another computer use an
SSH tunnel (`ssh -L 7777:127.0.0.1:7777 you@controller-box`), not a public port.

It is deliberately small. With several computers (say Forgejo in one LXC, Vaultwarden in another, KeePassXC on your desktop, one node) Home groups your things by computer, and **Protect something** asks which computer first:

* **Home:** one sentence ("Everything is safe" or "2 things need you"), what needs you with one button
  each, and your protected things with **Back up now** and **Details**. **Protect something** walks you
  through adding an app or files with sensible defaults.
* **Details** for an item: status, last backup, which friends hold it, then **Back up now** and
  **Restore** (look at it in a folder first, or put it back), and under **More**: test a restore,
  freeze a safety copy, stop protecting (6-hour undo).
* **Friends:** who holds your copies and how full they are; **Invite a friend**; a recovery ticket
  under More.
* **Computers:** every machine and its version; **Update** / **Update all**; **Add a computer**; going
  back a version; installing a specific build under Update options.
