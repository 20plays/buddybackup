# buddybackup — Plan

Status: **everything buildable is built and passes its automated tests (M1 to M4, node update management, the controller UI). What's left is the real-machine tests, which are yours to run** (buddybackup is never given server access): see "Real-machine tests" below. Automated tests: `tests/e2e-local.sh`, `e2e-m2.sh`, `e2e-m3.sh`, `e2e-m4.sh`, `e2e-update.sh`, `e2e-recover.sh` and the rest of `tests/run-all.sh` plus `cargo test`; all print ALL PASSED.

## How to read this file

Every item is a checkbox.

- When a thing is done, its text is ~~crossed out~~.
- A box is only checked (`[x]`) once **everything under it** is crossed out. A parent item stays unchecked until all of its children are done.
- Milestone items (under "Milestones") are checked when the spec items they cover are all crossed out.

## Goal

- [ ] A group of homelab friends act as each other's redundancy for critical small files. Each person's important data is backed up to several friends' machines, so if one setup is lost the data can be recovered from the others.

## Requirements

- [x] ~~Backups are **encrypted**; friends holding them can't read them.~~
- [x] ~~Backups are **fetchable at any time** by the owner.~~
- [x] ~~**Small files only** (configs, databases, password manager data, git server data), not bulk storage.~~
- [x] ~~Each person is backed up to **more than one** friend.~~
- [x] ~~**Easy for a new friend to join.**~~
- [x] ~~**Adding an app is easy.** The backup targets are specific apps, so the tool must know how to get a good, restorable backup of each one.~~

## Principle: current, critical backups only (not history)

This is a redundancy system, not a history or archive system.

- [x] ~~**One current copy per item per peer.** Each friend holds exactly one verified, complete, uncorrupted copy of each thing they're backing up for someone. No version history, no daily/weekly snapshots. The one exception is an owner-pinned copy.~~
- [x] ~~**Replace safely.** A new upload is stored beside the current copy, fully received, hash-checked and (where a plugin can) integrity-verified. Only then does it atomically replace the old one, and the old one is deleted. A failed or corrupt upload never destroys the last good copy.~~
- [x] ~~**Pin: one frozen safety copy.** Before doing something risky (an upgrade, a migration, a big cleanup), the owner can pin one backup per item (app or loose-file set). Pinning freezes the current verified copy: it is never replaced, pruned or deleted by propagation until the owner unpins it. Normal backups carry on beside it, so a friend holds at most two copies of an item.~~
  - [x] ~~Only a verified, complete copy can be pinned; the pin is replicated to the same peers as the current copy.~~
  - [x] ~~Pinning again replaces the existing pin (asks first). Unpinning deletes it from peers.~~
  - [x] ~~Only the owner can pin or unpin; a peer can't.~~
  - [x] ~~A pin doesn't expire, but `bb ctl status` reminds the owner of pins older than 30 days.~~
  - [x] ~~Pinned copies count against the owner's quota.~~
  - [x] ~~Restore can use either copy: `bb restore <item> --pinned`.~~
- [x] ~~**Deletes propagate fast, with a 6-hour undo.** When the owner stops protecting an item, friends keep their copy for 6 hours, then remove it.~~
  - [x] ~~During the window the item is "pending delete": still held, still restorable, and marked in `bb ctl status` and the UI with the time left.~~
  - [x] ~~`bb restore <item> --deleted` (or "Undelete" in the UI) brings it back at any point in the window and cancels the pending delete on all peers.~~
  - [x] ~~After 6 hours, peers permanently remove it; unless it is pinned, it can't be recovered.~~
  - [x] ~~A pinned copy is never subject to the 6-hour delete. Deleting an item doesn't delete its pin.~~
- [x] ~~**Mass-delete guard.** If a large share of a set vanishes at once (e.g. a missing mount makes the folder look empty), deletes for that set are held and the owner is asked, instead of wiping friends' copies. Held deletes don't count against the 6 hours until confirmed.~~
- [x] ~~**Tradeoff, accepted:** with no history, a corrupted or ransomware-encrypted source overwrites the good backup on the next run. Mitigations:~~
  - [x] ~~The pin (above).~~
  - [x] ~~Plugin verify steps reject a snapshot that fails integrity checks (e.g. a SQLite file that won't open).~~
  - [x] ~~A mass-change guard pauses a set whose files all change at once.~~

## Apps to support

- [x] ~~Owner: **Forgejo**, **Vaultwarden**~~
- [x] ~~Friends: **Gitea**, **1Password**, **KeePassXC**~~
- [x] ~~More later, so apps are plugins.~~

## Decisions made so far

- [x] ~~**Language:** Rust~~
- [x] ~~**Transport:** iroh (p2p, NAT traversal, no port forwarding or VPN), as in InferenceBuddy~~
- [x] ~~**Owner's deployment:** everything in separate LXCs; manage from the desktop~~
- [x] ~~**Friends' deployments:** may differ: Docker, bare metal, desktop-only (KeePassXC)~~
- [x] ~~**Group size / copies:** configurable, default 2 copies~~
- [x] ~~**Architecture:** one binary, composable roles~~
- [x] ~~**Plan written and approved**~~

## Architecture: one binary, composable roles

`bb` is a single binary. Each install enables the roles it needs.

- [x] ~~**agent:** runs app plugins; makes and verifies snapshots; performs restores. Encrypts at the source using only the age *public* key.~~
- [x] ~~**node:** holds the group identity; replicates ciphertext to friends over iroh; stores friends' replicas; enforces per-owner quotas.~~
- [x] ~~**controller:** management only: enroll agents, set schedules, trigger backups, view status and health, run restores, update machines. CLI (`bb ctl ...`) and a local web UI (`bb ui`).~~

Example setups that must work (each runs on loopback in the automated tests; the real-machine versions are listed under "Real-machine tests"):

- [ ] **Owner's homelab:** an agent in each app LXC (Forgejo, Vaultwarden) (or one agent on the host reaching them with `--target lxc:<name>`), a node LXC (which also runs an agent for anything local), and the controller on the desktop.
- [ ] **Everything on one bare-metal box:** `bb` with agent and node roles together. Plugins use `host` targets; the agent hands ciphertext to the node role in-process.
- [ ] **A friend with a desktop and a small always-on box (KeePassXC):** `bb server` on the always-on box (keys, storage for friends, boot service, prints a code), `bb setup` on the desktop (the app; paste the code). A desktop on its own can't be a node any more: it holds no keys and needn't stay on. Automated on loopback (`tests/e2e-desktop.sh`); the real machines are yours to try.

Design intent:

- [x] ~~Agents stay small and hold no group keys, so a compromised app container can't read other backups or peer connections.~~
- [x] ~~Backups don't need the desktop to be on; agents and the node run their own schedules (with catch-up). The controller is for management.~~
- [x] ~~All components talk over iroh and authenticate by node ID. Pairing uses one-time tickets (`bb ctl enroll`, `bb node join`).~~

### Desktops (KeePassXC, game saves)

- [x] ~~A computer that is agent + node + controller at once can manage itself: the controller side uses its own identity (`controller.key`) because an install can't connect to itself, and "this computer" is listed in the UI automatically (no tickets).~~
- [x] ~~`bb setup`: one command for a desktop: background service at login, app-menu entry, and the app (which connects it to your server). Safe to run again.~~
- [x] ~~`bb service install|uninstall`: starts `bb run` at login (a systemd user unit) so scheduled and watched backups happen without anyone launching anything. Missed backups catch up when the computer is back on.~~
- [x] ~~The page finds a KeePass database folder by itself (on the same computer), includes a key file kept beside the database, and never restores over the live file (a restore saves a copy into a folder to open in KeePassXC).~~
- [x] ~~Platform: Linux (your friend group's platform). Windows and macOS are not supported and not claimed.~~
- [ ] Try a real Linux desktop with KeePassXC (`docs/TESTING-M4.md`, section 0).

## Pipeline

`app plugin -> snapshot bundle -> compress -> encrypt (age, at source) -> node -> replicate to N friends`

- [x] ~~**Plugin** produces a consistent snapshot and verifies it.~~
- [x] ~~**Encryption** uses `age` with the owner's key. File names and metadata are encrypted too; peers see only an opaque blob ID, size and timestamp.~~
- [x] ~~**Replication:** each owner has a set of N peers (default 2). Placement is deterministic so a restoring owner can compute where data lives. Peers enforce a size quota per owner. Warn if fewer than N peers are reachable.~~
- [x] ~~**Fetch / restore:** the owner asks peers for the current blob, verifies its hash, decrypts it, and the plugin's restore step applies it. Peers serve blobs only to the owner's node ID.~~
- [x] ~~**Joining:** the group's creator runs `bb node invite`; the new friend runs `bb node join <invite>`. The new node is added to a shared peer list signed by the creator (members can't forge it); only the creator can invite or remove.~~
- [x] ~~**Group permissions (0.4):** the creator chooses who may invite (`owner`, `appointed`, `everyone`) and whom to appoint, in a creator-signed charter. Invites by others, removals by appointed people, and leaves are separate signed records merged as a set; the list in effect is the creator's signed base list plus valid invites minus valid removals and leaves. The creator's node folds them into a new base list as they arrive (and co-signs removals so they survive later changes of who is appointed), so older versions, which read only the base list, keep up. The base list's signed bytes are unchanged (pinned by a unit test). Only a creator-signed base list brings back someone who was removed or left. The creator can't leave while others are in the group. Tested in `tests/e2e-group.sh`, and by hand with a 0.3.0 server in a group.~~

## Plugins

- [x] ~~Each app is a small declarative manifest (TOML) with a hook for custom steps: what to dump, which paths to include, how to verify, how to restore.~~
- [x] ~~Target types: `host`, `docker`, `lxc`, `local-desktop`. The manifest is identical across them; only the exec/path layer changes (e.g. `lxc exec`, `docker exec`). (`local-desktop` is `host` on the desktop.)~~

Per app (each is built in and tested with stand-ins; the real-app runs are under "Real-machine tests"):

- [x] ~~**Vaultwarden:** SQLite `.backup` (or Postgres/MySQL dump: `vaultwarden-postgres`, `vaultwarden-mysql`) plus `rsa_key*`, `attachments/`, `sends/`, `config.json`.~~
- [x] ~~**Forgejo:** `forgejo dump` (DB, `app.ini`, issues, PRs, LFS). Git repositories: `tips` (default, the latest commit of every branch and tag, no history) or `full` (everything); `full` over the size cap falls back to tips with a warning, never to database-only.~~
- [x] ~~**Gitea:** same approach as Forgejo.~~
- [x] ~~**GitHub (0.4):** every repository of one account or organisation. Before each backup the agent mirrors them (branches and tags, full history; not GitHub's pull-request refs) into its own folder, then backs the mirrors up. Private repositories need a token (or the GitHub CLI's login on that machine); the token is stored 0600 on that machine, sent to curl on stdin and to git through its environment (never on a command line), and excluded from the backup and from the page. A failed listing or fetch fails the backup, so the last good one stays. Repositories deleted on GitHub stay in the mirror. Tested in `tests/e2e-github.sh` against a stand-in API.~~
- [x] ~~**KeePassXC:** copy the `.kdbx` once fully written and check its header (no password needed). Triggered by a debounced file watch.~~
- [x] ~~**1Password:** decided: a watched export folder (`.1pux` exports). There is no supported unattended dump.~~
- [x] ~~**Loose files:** the built-in `files` plugin (below).~~

### Loose files (built-in `files` plugin)

For things that aren't an app: game saves, notes, text files that might matter. Built in, so no manifest is needed; the user just points it at paths.

- [x] ~~**Config:** one or more named *sets*, each with paths, globs and excludes (`bb agent add-files`). Works on any target type, including `local-desktop`.~~
- [x] ~~**Triggers:** schedule, file watch (debounced), or manual `bb ctl backup`. Same catch-up-when-online behavior as other desktop agents.~~
- [x] ~~**Limits are guardrails, never failures.** A limit never annoys the user or breaks a backup, and only necessary data is backed up:~~
  - [x] ~~App plugin data is exempt from size caps (databases, keys, `.kdbx` files). Caps apply only to loose-file sets.~~
  - [x] ~~A skipped file never fails a run. Everything under the limit goes; oversize files are skipped and listed under "needs attention", reported once rather than every run. The run still counts as a success.~~
  - [x] ~~Decide once. For a skipped file the user can allow it (file or pattern), exclude it forever, or raise the limit (`bb ctl files <agent> <set> allow|never|limit`). The choice is remembered.~~
  - [x] ~~Surprise growth pauses, not uploads. If a set suddenly grows a lot (10x, or +200 MB), that set is held and asks. Other sets keep running.~~
  - [x] ~~Preview first: `bb ctl files <agent> <set> preview` shows what would be backed up, the total, and the largest files, before anything uploads.~~
  - [x] ~~Only what's necessary: built-in default excludes (caches, temp files, thumbnails, logs, `node_modules`, `target/`, build output). Plugins mark regenerable data as unnecessary. Unchanged sets are never re-sent.~~
- [x] ~~**One soft budget instead of many caps.** The main knob is the owner's total quota on each friend (default 2 GB).~~
  - [x] ~~Under ~80% nothing happens; above it status warns.~~
  - [x] ~~At the limit the lowest-priority data stops first: loose files don't take a friend's last 10%, so new loose files wait. Essential app data and anything already backed up are never dropped to make room.~~
  - [x] ~~A per-file default of 100 MB is only a sanity check that triggers the skip-and-ask behavior.~~
  - [x] ~~If one friend's disk is full, the node places the replica on another peer and warns instead of failing.~~
  - [x] ~~Loose-file sets count against the same per-owner quota, and sets are low priority so they are first to wait when the quota is tight.~~
- [x] ~~**Current copy only:** a set is one snapshot, so a file deleted from it is gone from the backup after the next run (pin first to keep one). The mass-delete guard holds a set that loses half its files, or all of them however small it is; nothing is sent until the owner says go ahead.~~
- [x] ~~**Consistency:** files are copied then re-checked, and a file that changes mid-copy is retried, so a half-written save isn't captured. Restore checks archive integrity.~~
- [x] ~~**Restore:** `bb ctl restore <agent> <set>` puts files back to their original paths, or `--to <dir>` to extract elsewhere. Existing files are moved aside, never overwritten silently.~~
- [x] ~~Desktop agents may be offline, so schedules (`--every`) catch up when online rather than running on a strict cron.~~

## Disaster recovery

- [x] ~~A **24-word recovery phrase** from which both the age key and the iroh node key derive, shown once at setup (`bb keygen --phrase`) so it can be written down. (Identities are age post-quantum keys; the phrase derives that key's secret seed, and the node key derives from the same seed.)~~
- [x] ~~The age private key lives on the node (with the phrase as the offline backup). Agents only hold the public key.~~

## Restore

### Case 1: an app is lost; node and keys are fine (common)

- [x] ~~Rebuild an empty LXC, install `bb` with the agent role, enroll it (`bb agent ticket`, `bb ctl enroll`).~~
- [x] ~~From the desktop: `bb ctl restore <agent> vaultwarden`.~~
- [x] ~~The node fetches the blob: local copy first, then friends' replicas in order. The hash is checked; a corrupt or tampered copy is skipped and the next peer is tried.~~
- [x] ~~The node decrypts with the age key and streams plaintext only to the enrolled agent over the encrypted iroh connection. Agents and the controller never hold the private key.~~
- [x] ~~The agent's plugin applies the snapshot: stop the app, place files and DB, fix ownership, start the app.~~
- [x] ~~The plugin runs its verify step (e.g. Vaultwarden: SQLite integrity check, app responds). A restore is only "done" if verify passes.~~

### Case 2: everything is lost (node, desktop, keys)

- [x] ~~On a fresh machine, `bb recover` takes the 24-word phrase plus a recovery ticket from any one friend (`bb node recovery-ticket`).~~
- [x] ~~The phrase re-derives the age key and iroh node key. The node ID is unchanged, so friends' nodes recognize the owner and no re-invite is needed.~~
- [x] ~~The node asks known peers for the owner's blobs ("what do you hold for my ID?"). Peers serve them only to that node ID. The signed group list is held by every member, so any friend can re-supply it.~~
- [x] ~~Re-create the agent and continue as Case 1 from the fetch step.~~

### Restore details

- [x] ~~**Verify / dry run:** `bb ctl restore --verify` pulls and decrypts the current copy and runs the plugin's checks against a scratch copy, touching nothing live. `bb ctl health` shows "last verified restore".~~
- [x] ~~**Which copy:** current by default; `--pinned` uses the pinned copy; `--deleted` restores an item within its 6-hour pending-delete window.~~
- [x] ~~**Hands-off restore:** a plugin's `load` step runs after the files are back and before the app starts (database import, unpacking a server dump), so a normal restore needs no manual steps; a failure stops before starting the app and says what to do.~~
- [x] ~~**Safety:** by default a restore moves existing data aside instead of deleting it, so a wrong restore can be undone.~~
- [x] ~~**Versions:** the manifest records plugin versions and (where the plugin has a `version_cmd`) the app version. A snapshot from a newer app than the one installed is refused for an in-place restore, and warned about otherwise.~~
- [x] ~~**KeePassXC and 1Password:** restore only into a chosen folder, never over the live file.~~

## Updates

- [ ] **Update management from the controller.** `bb ctl versions` lists every agent and node with its version, target and last update; `bb ctl update <machine>|--all [--binary file] [--check] [--force]` pushes a new binary: agents first, nodes last, one at a time, stopping at the first failure.
  - [x] ~~Each machine checks the file's checksum, runs it (`bb selftest`), confirms it is built for the same CPU/OS and reports the announced version, refuses older versions without `--force`, keeps the old binary, swaps atomically and restarts itself in place.~~
  - [x] ~~Rollback: the controller rolls back by itself if the machine doesn't come back; a machine that crash-loops on start rolls itself back after three tries; `bb ctl rollback` goes back on demand.~~
  - [x] ~~Only enrolled controllers can push (node-ID check before anything is read).~~
  - [x] ~~The same from the web UI ("Machines & updates": version table, Update, Update all, Check only, Roll back).~~
  - [ ] Try it on your real machines (`docs/TESTING-M4.md`, section 9).
- [x] ~~**Automatic updates (0.3).** Every machine (`bb run`) checks for a new release every hour and installs it by itself, through the same checks and rollback as a pushed update. Each machine waits its own fixed share of 0 to 12 hours after first seeing a release (from its node ID and the tag), so a bad release never reaches everyone at once. A release that failed to start on a machine is never retried there. A machine waits for a running backup or friend sync to finish before restarting. Paused per machine from Settings or `bb settings --auto-update off`. Machines built by hand (not from a release) never replace themselves.~~
- [x] ~~**Signed releases.** A machine installs a release only if it is signed (ed25519) by a key built into `bb`, over the tag, the CPU architecture and the sha256, so an old or other-architecture binary can't be passed off as new. The key lives on the maintainer's computer, never on GitHub: CI makes a draft release, `scripts/sign-release.sh vX.Y.Z` signs and publishes it. Machines only look at the newest published release, so they never see an unsigned one. Several keys can be trusted at once for rotation.~~
- [x] ~~**Versions between machines.** Friends' nodes tell each other their version; a mismatch shows as a plain warning ("Ana is on 0.3.0 and this server on 0.3.1; theirs updates itself..."), and a friend on a version before 0.3 is told to update once by hand.~~
- **Compatibility rule for every release from 0.3 on:** machines run mixed versions for up to about 12 hours after each release, so a release must still work with the one before it: new message fields get `#[serde(default)]`, new requests are only sent to machines that report a version that knows them, and nothing old is removed in the same release that replaces it.

## Settings and alerts (0.3)

- [x] ~~Settings page (and `bb settings` on any machine): automatic updates on or paused (all your computers at once), where alerts go, the server's friend space and friend copies, removing a friend, computer names in the app.~~
- [x] ~~An item's setup can be changed after it was added: data folder, container, git mode; for file sets the paths, what's left out, the per-file limit and priority (Details, More).~~
- [x] ~~Alerts to an ntfy topic or any URL that takes a POST, plus a desktop notification where there is a desktop: a backup that failed twice in a row (once, not on every retry), a set paused for your decision, a friend's server out of reach for a day; and one all-clear when each is over. "Send a test" on the Settings page.~~
- Not changeable on purpose: an item's name (it is how the backup is found on your server and friends' servers), and your server's name as friends see it (it is in the group's signed member list, which only the group's creator signs).

## Transfers

- [x] ~~A transfer fails only when nothing has moved for 2 minutes, not after a fixed time, so a large backup over a slow relayed connection finishes. Waiting for an answer is still limited (10 minutes between friends), so a friend that hangs can't block syncing.~~

## UI

- [x] ~~Clickable design prototype: status dashboard, "needs attention" list (skipped files, held deletes, full peers, pending deletes, old pins), restore / undelete / pin, invite and join.~~ (`docs/ui-prototype/index.html`, also a private artifact. Dark by default, light available.)
- [ ] Real UI built on the controller: `bb ui` serves a local web page (127.0.0.1 only, one-time key in the link, host/origin checked).
  - [x] ~~Overview: needs-you list (held sets, failures, pending deletes, old pins, unreachable machines, machines behind on updates), every item with last good backup, friends holding it, state, back up now, verify restore, pin/unpin, restore (to a folder or in place, current/pinned/deleted copy).~~
  - [x] ~~Add an item (an app, or a loose-file set) and enroll a machine.~~
  - [x] ~~Everything in the plan is reachable from the page, in plain words: back up now, test a restore, restore (folder first, or in place; latest, frozen or pending-delete copy; folder only for KeePassXC/1Password), freeze/unfreeze a safety copy, stop protecting with its 6-hour undo, change the schedule, loose-file decisions (what's included, skipped big files: back up anyway / never / raise the limit, held sets: go ahead), invite a friend, join a friend's group, recovery ticket, add a computer, update/roll back.~~
  - [x] ~~Friends: who holds what and how full each friend is; make an invite or a recovery ticket.~~
  - [x] ~~Several computers with different services: Home groups what's protected by computer ("On forgejo-lxc", "On vw-lxc", "On desktop"); Protect something asks which computer first (or starts from "Protect something here" on the Computers page); each computer lists what it protects; pin/stop/invite go to the node automatically even when the item lives on another computer; "Back up everything now".~~
  - [x] ~~Kept simple on purpose: Home / Friends / Computers; one sentence of status, a button per problem, details and rarely-used actions behind "Details" and "More"; defaults for everything when adding an item.~~
  - [x] ~~Machines & updates (the Computers page; see Updates).~~
  - [ ] Look at it with your real setup and tell me what's missing or wrong (docs/TESTING-M4.md, section 10).

## 0.5: a real app, proof, several devices, getting back in

- [x] ~~**Desktop app** (`crates/bb-app`, GTK 4 and libadwaita). `bb open` shows it. It starts `bb api` as its own child and talks JSON lines over stdin/stdout, so nothing listens on the network. Releases carry it as `bb-app_<arch>-linux`, signed under that name; `bb` downloads the one for its own version (existing installs only update `bb`), and falls back to the page in the browser, saying why, if it can't run.~~
- [x] ~~**One honest verdict** (`safety.rs`): safe, being backed up, only partly safe, needs you, not safe. "Safe" needs a copy on your server and at a friend. If the server can't be reached it says so instead of repeating old news.~~
- [x] ~~**Proof.** Friends hash their copies again every day over a fresh random challenge (`PeerReq::Prove`), and on request ("Check everything now"). Damaged copies are sent again; a damaged copy on your own server is replaced from a friend's. Every backup is test-restored a few minutes after the first time and then weekly.~~
- [x] ~~**Joining is visible.** Both servers connect and exchange copies within seconds of an invite being used, and both people watch the steps happen.~~
- [x] ~~**Several devices** can manage everything. The server keeps the list; the other computers follow it (within a minute). A device's access can be taken away on any other device.~~
- [x] ~~**Getting back in after a reset:** the 24 words sign a one-time challenge from the running server; or a code from another device; or a fresh code from the server. The new install can then take the old computer's place: it adopts its items, and nothing is backed up until the files are back, so an empty new database can't replace the good copy.~~
- [x] ~~**All KeePass databases at once**, on every computer.~~
- [x] ~~**runit** (Void): a system service when installed as root, the user's own runsvdir if there is one, otherwise at login, with the one command that makes it start at boot.~~
- **Trust:** the server is now the root of who may manage your computers: whoever controls it (or your 24 words) can add a device, and your other computers accept it. Before 0.5 each computer kept its own list. A computer set up before then goes on accepting its own list as well.
- **Mixed versions:** the new things need 0.5 on your server and on the computer concerned; an older one is told apart and the app says "update it first". Friends on older versions keep working, without proofs.
- [ ] Try it on real machines (`docs/TESTING-0.5.md`): a real Void install, two real households, and a real reset desktop.

## Milestones

After each milestone: show how to test it.

### M1: Vaultwarden end to end, local only (agent role alone)

- [x] ~~Cargo workspace scaffold; single `bb` binary; basic CLI (`bb keygen`, `bb backup`, `bb restore`, `bb status`, `bb plugins`).~~
- [x] ~~Plugin manifest format (TOML) and loader (built-in plugins embedded in the binary, or a manifest file).~~
- [x] ~~`docker` and `lxc` exec targets (run a plugin's commands and read/write its files in another container): `--target docker:<name>` / `lxc:<name>`. Tested with stand-ins for the docker command; the real one is in "Real-machine tests".~~
- [x] ~~Vaultwarden plugin: consistent snapshot (SQLite `.backup`, `rsa_key*`, `attachments/`, `sends/`, `config.json`).~~
- [x] ~~Bundle, compress and encrypt with `age` (public key only) at the source.~~
- [x] ~~Local directory store standing in for a node, with safe atomic replace (receive, hash-check, verify, then swap).~~
- [x] ~~Verify step: reject a snapshot whose SQLite DB fails an integrity check.~~
- [x] ~~Automated end-to-end test on a fake data folder (`tests/e2e-local.sh`).~~
- [x] ~~A short "how to test M1" guide, including the real-LXC test (`docs/TESTING-M1.md`).~~
- [ ] Real restore into a fresh container: stop app, place files, fix ownership, start app, and confirm the vault opens. (~~Tested on a fake data folder~~; the real LXC test is yours: `docs/TESTING-M1.md`.)

### M2: controller and agent over iroh

- [x] ~~Role configuration on the `bb` binary (agent, node, controller), including multiple roles in one process (`roles` in `config.toml`; `bb ctl ...` works from any install).~~
- [x] ~~Enroll an agent with a one-time ticket (`bb agent ticket`, `bb ctl enroll`). Tickets are single-use and expire after 24 hours.~~
- [x] ~~Controller can trigger a backup and restore (verify, extract, in place) and see status over iroh (`bb ctl backup|restore|status`).~~
- [x] ~~Node-ID authentication between controller and agents: an agent answers only enrolled node IDs, checked before any request is read; `bb agent revoke` removes one.~~
- [x] ~~Agents hold no decryption key by default and refuse restores unless a node decrypts for them; a single-box agent can opt in with `identity = ...`.~~
- [x] ~~Automated end-to-end test of all of the above on loopback (`tests/e2e-m2.sh`), and a guide (`docs/TESTING-M2.md`).~~
- [ ] Try it across two real machines or LXCs (owner runs it, via `docs/TESTING-M2.md`).

### M3: node role

Built and passing on loopback (`tests/e2e-m3.sh`: owner node, three friend nodes, an agent, a controller).

- [x] ~~Node role: replicate ciphertext to friends over iroh; store friends' replicas; owner-only fetch.~~
- [x] ~~Group join (`bb node invite`, `bb node join`) and the member-signed peer list: one-use 24-hour invites; the list is signed by the group's creator and verified by everyone (`tests/e2e-recover.sh` covers forged and tampered lists, creator-only invites and removal).~~
- [x] ~~Deterministic placement, default 2 copies, warnings when peers are unreachable.~~
- [x] ~~Quotas (soft budget) and the 80% / 100% behavior, including loose files waiting first.~~
- [x] ~~Pin and unpin (pinning again asks: `--replace`).~~
- [x] ~~6-hour pending-delete window with undelete, plus the mass-delete guard (held sets).~~
- [x] ~~Restore through the node when the agent holds no key (the node decrypts and streams plaintext to the agent).~~
- [ ] Try it across real machines (owner runs it, via `docs/TESTING-M3.md`).

### M4: more plugins, recovery and health

Built and passing on loopback (`tests/e2e-m4.sh`, `tests/e2e-recover.sh`, `tests/e2e-update.sh`).

- [x] ~~Loose-files plugin with all guardrails.~~
- [x] ~~KeePassXC plugin (file watch, desktop agent).~~
- [x] ~~Forgejo and Gitea plugins.~~
- [x] ~~1Password plugin.~~
- [x] ~~Recovery phrase flow (`bb keygen --phrase`, `bb recover`).~~
- [x] ~~Scheduling (including catch-up when online) and health reporting (`bb ctl health`, "needs attention", last verified restore).~~
- [x] ~~Update management for agents and nodes, in the CLI and the controller UI.~~
- [ ] Try it on real machines (owner runs it, via `docs/TESTING-M4.md`).

## Real-machine tests (yours to run)

- [ ] Desktop: `bb setup` and `bb ui` on a real desktop with KeePassXC (Linux), including that saving the database triggers a backup and that it still runs after a reboot (`docs/TESTING-M4.md`, section 0).

buddybackup is never given access to your servers. Each of these has an automated stand-in that passes; these confirm it on the real thing. Report back what happens and I'll fix what breaks.

- [ ] M1: real Vaultwarden LXC backup and restore (`docs/TESTING-M1.md`).
- [ ] M2: agent and controller on two real machines (`docs/TESTING-M2.md`).
- [ ] M3: a node with real friends, over the internet (`docs/TESTING-M3.md`).
- [x] ~~Adding a container is one pasted command (`bb connect`, made by the controller page) plus one pasted code back; as root it installs a system service (no linger). Tested end to end on loopback (`tests/e2e-container.sh`); the real LXC and systemd boot are yours (`docs/TESTING-M4.md` 0b).~~
- [x] ~~Published on GitHub (20plays/buddybackup) with one-line install (`install.sh`: downloads the release binary, checks its checksum, runs `bb setup` or `bb connect`), CI, and release builds for x86_64 and aarch64. The real x86_64 install from GitHub was run end to end; the aarch64 binary is built but not run.~~
- [x] ~~Desktop users never need a terminal after install: setup opens the control page and adds Buddybackup to the app menu (`bb open` starts the page if needed and opens the browser). Tested headlessly (the menu entry, the page starting itself, reuse); actually clicking the launcher in your desktop is yours.~~
- [x] ~~First-run guide in the app (how it works, the node must stay on, invite two friends, protect something) plus a "Getting set up" card on Home; slow buttons gray out the box and show a spinner; backups default to "shortly after something changes" (30s quiet, at most one per 2 minutes, plus a daily safety net, and SQLite WAL changes are noticed); Protect something finds the app's folder on your computers (Vaultwarden, Forgejo, Gitea, KeePassXC) instead of asking. Tested by the end-to-end scripts; the look of the new screens is yours to check.~~
- [x] ~~The node lives on an always-on server (`bb server`, prints one code); the desktop is an agent plus the app (`bb setup`) and holds no keys, so it can't be asked to stay on. The app's first screen connects the server (paste the code); the 24 words are shown after that, fetched from the server and deleted there once confirmed. Friends are invited whenever the person is ready (a quiet note on Home, not a step). Slow buttons keep their box open and gray until the result replaces it (no vanishing popup).~~
- [x] ~~Update management works from GitHub releases: the app checks the newest release and updates every machine you own (desktop, server, containers), one at a time, with checksum verification and rollback. Releases stamp their real version from the git tag.~~
- [ ] Partial (incremental) backups: not built. Each backup is one encrypted snapshot of the whole item; unchanged items are skipped. Worth it only if items get big; decide when that happens.
- [ ] M4: `--target lxc:` / `docker:` against a real container; the Forgejo and Gitea dumps against the real apps; KeePassXC on a desktop (including the app-menu launcher); 1Password export folder; recovery on a spare machine; updating real machines; the UI (`docs/TESTING-M4.md`).

## Review fixes (2026-12-20)

A full review (`REVIEW.md`) found security, data-safety and polish problems. All are fixed, except the four decisions listed at the end of `REVIEW.md`, which are yours. Highlights: tickets carry their purpose (a container's code can't become a controller); agents can't touch other machines' items; the store never loses the last good copy in a crash; small file sets on an unmounted drive are held, not wiped; the 6-hour undo works from the app; the item name list is replicated (encrypted) so recovery finds items by name; Git-server dumps no longer need the `git` user to write into bb's scratch folder; apps in containers get a consistent SQLite copy; status no longer calls every friend; the app handles an offline server and restarts itself after an update.

## Open decisions

Decided:

- [x] ~~**Recovery phrase** for deriving identity keys, not a separate key file.~~
- [x] ~~**Replicas:** default 2, configurable per group, warn if fewer than N peers are reachable.~~
- [x] ~~**Retention:** no history. One verified current copy per item; deletes propagate after 6 hours.~~
- [x] ~~**Forgejo/Gitea repos:** choose per item, branch tips only (default) or the whole git server.~~
- [x] ~~**Controller decryption:** restore only (no browsing snapshot contents).~~
- [x] ~~**Node placement:** its own always-on LXC.~~
- [x] ~~**GUI:** CLI first, GUI later (the web UI now exists).~~
- [x] ~~**Agent updates:** were manual; now pushed from the controller, with rollback.~~
- [x] ~~**Recovery inputs:** phrase plus one friend's recovery ticket.~~
- [x] ~~**Quota and limits:** 2 GB total quota per owner per friend; 100 MB per-file sanity default that skips and asks.~~
- [x] ~~**Pin scope:** one pin per item; remind about pins older than 30 days.~~
- [x] ~~**1Password flow:** a watched export folder (1Password has no supported unattended dump).~~
- [x] ~~**Invites:** decided in 0.4: the creator chooses (only them, them and appointed people, or everyone); removal is the creator's and appointed people's. See Joining, above.~~

Known limits (not bugs; decide if any matter to you):

- Linux only. (The code avoids Linux-specific calls where it's free, but nothing else has been built or run.)
- The page in the browser (used only where the app can't run) can't browse for a folder, so the page suggests where KeePass databases are (same computer only) and otherwise asks you to type the path.

- Friends' delete timers start when they receive the delete, on their own clock, so the real window can run a little over 6 hours.
- Your controllers are all-powerful: any enrolled controller can use every machine. Agents linked to a node are confined: they can't update or administer the node, and can read or change only the items they put there themselves (covered in `tests/e2e-m3.sh`).
- The 6-hour expiry itself is proven by unit tests; the automated end-to-end tests don't wait six hours.
- Restoring Forgejo, Gitea and the Postgres/MySQL Vaultwarden variants is automatic (a plugin `load` step), but it is tested only against stand-ins. The scripts assume a conventional install (paths at the top of each plugin file); check them on your real setup.
- The recovery ticket trusts the one friend it names for the group's creator ID; a friend you don't trust shouldn't give you one.
