# buddybackup review (2026-12-20)

> **Status (2026-12-20):** sections 1–4 are fixed and covered by the unit tests and all
> eight e2e suites (all passing, plus new checks: agent overwrite refused, container code
> can't become a controller, undo from the app, name list hidden). Two items changed wording
> instead of code: deleting one file from a set (an undo isn't possible: the agent can't
> decrypt the old copy) and `RestoreSummary.healthy` for file sets (it isn't shown anywhere).
> Section 5 is yours to decide; nothing there was changed.
> Not verified here: Forgejo/Gitea dumps streamed with `--file -`, Docker stop/start on
> restore and the in-container SQLite copy, `loginctl enable-linger` without root, the
> installer under dash, the new CI/release workflows, and the app restarting itself after an
> update.

I read every source file, plugin, script and doc in the repo, and ran the checks:

- **Tests:** `cargo test` passes (17 unit tests). All 8 `tests/e2e-*.sh` scripts print ALL PASSED.
- **Formatting:** the code has never been run through `cargo fmt`; there are 420 diffs.
- **Clippy:** about 25 warnings, all minor.

The tests pass, but they exercise the happy paths. Most of what follows is something no test checks.

Each item has a tag:

- **[read]** means I confirmed it in the code.
- **[real box]** means it's very likely but needs a real machine to prove.

---

## 1. Fix now (security and data loss)

1. **Any ticket can be redeemed as an all-powerful controller.** [read]
   - The redeemer says what kind it is: `EnrollReq.kind` in `crates/bb/src/net.rs:671-678`. The ticket itself (`home::Ticket`) stores no kind.
   - So a container's "agent" ticket, or the `a` half of the pair code, can be redeemed as `"controller"`.
   - A controller gets everything: decrypted copies of every item (GetPlain), the recovery phrase, invites, and pushing a new binary to the server.
   - Fix: store the kind on the ticket when it's made, and ignore what the redeemer claims.

2. **A container can overwrite backups that aren't its own.** [read]
   - `node.rs:655` checks `node.names().contains_key(&item)`, but `names` is keyed by `item_key(name)`, not by the name. The check never matches.
   - Items put by the server's own agent have no "putter" recorded. A linked container can therefore Put over them, become their owner, and the bad copy then replicates to friends.
   - `e2e-m3.sh` only tests reading across agents, not writing.

3. **Linked agents can drive the agent role on a box that has both roles.** [read]
   - `Ctl::accept` (`net.rs:260`) accepts any entry in `controllers.json`, including `kind = "agent"`. `UpdateHandler` does check `!c.is_agent()` (`update.rs:311`).
   - On a node box that also runs an agent, a container can AddItem with any plugin manifest path. That means arbitrary commands as root.

4. **Small file sets wipe their own backup when the folder goes missing.** [read]
   - The shrink guard only applies when the last run had at least 5 files (`bb-core/src/files.rs:219`). The "nothing matched" stop only fires on the very first run (`files.rs:296`).
   - So a set of 1 to 4 files on an unmounted drive packs an empty snapshot. That replaces the good copy within minutes, and friends replace theirs on the next sync.

5. **The "6-hour undo" can't be reached from the app.** [read]
   - "Stop protecting" sends Delete to the node and then `Remove` to the agent (`ui.rs:269-272`), so the item drops out of the agent's status.
   - The Undo button and the "being removed" rows are built from the agent's items (`index.html:218`, `:398`), so they never appear.
   - `restore --deleted` also needs the agent to still have the item.
   - The undelete message tells you to "turn its schedule back on", but there's nothing left to turn on.
   - `e2e-desktop.sh:85` only checks that the countdown started.

6. **Re-protecting something within 6 hours deletes it anyway.** [read]
   - `LocalStore::commit_slot` never clears `pending_delete.json` (`store.rs:109-136`).
   - Add an item back with the same name inside the window, and the new copy is swept at the old deadline, everywhere.

7. **Decrypted backups can be left on disk.** [read]
   - On the agent: if the fetch fails, the early `?` (`net.rs:451-456`) skips deleting `scratch/fetch.*`. That file can be partly written plaintext.
   - On the node: `plain.*` leaks if `decrypt_to` or `sha256_file` fails (`node.rs:704-707`).
   - Nothing sweeps either scratch folder when the service starts.

8. **Disaster recovery loses every item's name, and names are the only way to restore.** [read]
   - The node keeps `names.json` in its own store (`node.rs:224`), and it's never replicated. Friends hold copies under hashed keys only.
   - After `bb recover` you get back copies listed as hex. To restore one, you must re-add an item with exactly the same name on an agent.
   - Anyone who doesn't remember they called it `vw` rather than `vaultwarden` is stuck.
   - Fix: replicate an encrypted index of names (the node holds the key and could decrypt it).

## 2. Fix soon (correctness, broken promises)

9. **Forgejo and Gitea backups very likely fail on a real install.** [real box]
   - The dump runs as `su git`, but it writes into a `tempfile::tempdir()` made by root with mode 0700 (`snapshot.rs:108,129-133`). For containers it writes into a root-made `/tmp/bb-stage-PID` (`exec.rs:115`).
   - The git user can't write to either, and the stand-in tests run everything as one user.

10. **Backups of apps in another container copy the live database.** [read]
    - With `lxc:` or `docker:` targets, the whole data folder is copied out with `lxc file pull` or `docker cp`, and the SQLite online backup then runs on that copy (`snapshot.rs:112-118`).
    - The db file and its `-wal` are copied at different moments, so the snapshot isn't consistent.
    - PLAN and the plugin comment promise `.backup`. The fix is to run `sqlite3 .backup` inside the target.

11. **"Shortly after something changes" really means once a day for many apps.** [read]
    - Watching works by fingerprinting a local folder (`ops.rs:187`).
    - Forgejo and Gitea have no local files to watch (data_dir is the restore folder), so their watch never fires.
    - The Postgres and MySQL Vaultwarden databases aren't files, and `lxc:`/`docker:` paths aren't local either.
    - All of these fall back to the daily safety net, while the app says otherwise.

12. **A server installed without root stops backing up after a reboot or logout.** [read]
    - It gets a systemd *user* unit, and nothing turns on linger.
    - `service::server`, `setup` and `connect` throw away `install()`'s success message (`service.rs:124,151,176`), which is where the `loginctl enable-linger` hint lives.
    - The README says the server "starts at boot".

13. **If the server is unreachable, the app shows "Connect your server" again.** [read]
    - `home()` decides from `data.machines.some(m => m.node)` (`index.html:255`), and a server that's down has no `node` data. The Friends tab disappears too.
    - Pasting a code then fails with "already connected". It should key off `onboarding.server` or the agents list.

14. **The store can lose the good copy in a crash.** [read]
    - The comment in `store.rs:122` says metadata is written first, but the code renames the blob first (`:127-128`).
    - In either order there's a crash window where the old good blob is gone and the item reads as "corrupt".
    - `pin()` writes `pinned.json` in place, not atomically (`:188`).
    - Fix: content-addressed blob names, then an atomic switch of the metadata.

15. **Restore and backup can run at the same time.** [read] `Ctl::restore` doesn't take the `busy` lock (`net.rs:422`), so a watched backup can snapshot halfway through an in-place restore.

16. **Opening the app runs two full syncs with every friend, every 30 seconds.** [read]
    - Every `OwnerReq::Status` runs `node.sync()` under the global lock (`node.rs:711`). That means listing every friend, merging member lists, and possibly uploading.
    - The page polls every 30 s (`index.html:529`), and each refresh hits it twice (agent status calls node status, then the page asks the node directly).
    - Each offline friend adds 10 to 20 s of connect timeouts. Each request also binds a brand-new iroh endpoint (`net::ask`, `ask_node`, `update::call`).
    - Fix: Status should read a cached result, and the UI process should keep one endpoint.

17. **Stale copies stay on friends forever.** [read]
    - Once enough friends hold an item (`have >= want`), sync stops updating the rest (`node.rs:419-443`).
    - Friends further down the placement order, or friends that came before a member change, keep old copies that are never refreshed or removed, and they slowly eat quota.
    - Replicas of removed members are never cleaned up either.

18. **Two computers can't each have an item with the same name.** [read]
    - The node keys items by name only. The app defaults the name to the app's id (`index.html:355`, e.g. `files`, `vaultwarden`).
    - A second desktop that adds "Files and folders" then fails every backup with "belongs to another machine". Or, with bug 2, it overwrites the first one.

19. **Vaultwarden found in Docker is restored with `systemctl stop vaultwarden`.** [read]
    - Detection finds Docker installs (`detect.rs:70`), but the built-in plugin's stop, start and health hooks assume systemd and port 8000.
    - The app still offers "Put it back where it was", and there is no way to change the hooks from the app.

20. **Re-running `bb agent init` drops the link to the server.** [read] `main.rs:579-580` calls `take()` on the agent config and then reads `node` from the now-empty field.

21. **Temp file names collide.** [read]
    - Several names are built from PID plus the current second (`node.rs` `put.`/`plain.`/`fetch.`, `net.rs` scratch).
    - Two uploads in the same second overwrite each other's file.
    - `exec::scratch_name()` is per process, so two dumps in one container collide.

22. **Some paths aren't quoted in shell commands.**
    - Affected: `place_remote` (`restore.rs:240-272`), `repos_size_mb`, `BB_DATA_DIR={1}` in `snapshot.rs:136`, and the systemd `ExecStart`.
    - A path with a space breaks them.
    - `place_remote` also puts file names from the snapshot into a shell `mv` command.

23. **Fetched blobs pile up on the node.** [read] When the node fetches from friends, the file in `store/fetch/` (`node.rs:769`) is never deleted. Interrupted uploads leave `incoming.*.tmp` behind too.

24. **The app keeps running old code after an update.** [read] Self-update re-execs `bb run` only. The separate `bb ui` page process keeps serving the old binary and HTML until you log out.

25. **Restores to a folder on a server default to `/tmp`, readable by everyone.** [read]
    - The default is `/tmp/bb-restored/<name>` (`index.html:376`).
    - Extraction keeps the files' original permissions inside a 0755 folder, so other users on that server can read a decrypted vault.

## 3. Polish (UX, wording)

- **CLI instructions leak into the app**, which promises "no terminal needed". Examples: `--replace`, `bb ctl files <agent> … confirm`, `bb agent link-node`, `bb node key`, "Run `bb setup` on this computer". `enrollDlg`'s "needs a storage computer" text is stale since the server-first change.
- **The UI parses CLI-worded strings with regexes**, such as `/files <agent> (\S+) allow/` and `/friend\(s\) reachable/` in `needs()`. Any wording change silently breaks it. Send structured fields instead.
- **The "aside" location for file sets is a fake path.** It's shown as the literal `*.bb-aside-<stamp>` (`files.rs:400`). The `RestoreSummary.healthy` value is always false for file sets.
- **Deleting one file from a set is not undoable.** The very next snapshot drops it (no 6-hour window per file). PLAN says "deleted files are removed from friends after 6 hours", which is true only for whole items. Either fix the wording or keep deleted files for 6 hours.
- **Dark mode:** the busy dialog uses hardcoded light colors (`index.html:103-105`).
- **Native `confirm()` popups** sit next to the custom dialogs. "Back up everything now" doesn't use the busy state. You can't replace a pin from the app (only remove it and freeze again).
- **Recovery is terminal-only** (`bb recover` plus re-adding agents by hand), while everything else is in the app.
- **Running the installer with `sudo` on a desktop** silently gives a root system service and no menu entry. Warn about it. A user install also doesn't put `~/.local/bin` on PATH.
- **Messages disagree about restarting.** Many say "Restart `bb run`", but the agent re-reads its config on every tick.
- **The README claims "at least 2 friends"** and "no server / no port forwarding" (it uses n0 relays). Neither is true on a fresh install.

## 4. Hygiene (code quality, CI)

- CI doesn't check `cargo fmt` (420 diffs) or `clippy`. The release workflow doesn't run tests before publishing, and nothing builds with `--locked`.
- Two `walkdir` major versions are compiled in: bb uses 2, bb-core uses 3.
- Duplicate helpers drift apart: `shq` is defined twice, `mb()` three times with different units (MiB vs MB), and the quota default is 2 GiB in `home.rs` but 2e9 in `node init` and `recover`.
- Leftover scraps:
  - `let _ = &remote_dir;` (`snapshot.rs:159`)
  - `let _ = cfg;` (`node.rs:1030`, `main.rs:562`)
  - `have + (0) < want` and an empty `if have >= want {}` (`node.rs:419,440`)
  - `#[allow(dead_code)] const _: &str = META_NAME;` (`files.rs:405`)
  - `let _ = health;` (`main.rs:891`)
  - `let _ = home2;` (`update.rs:460`)
- Dead code: the `.steps-card`/`.todo` CSS, the `pick-folder` action, `/api/find`, and a duplicated "check" branch in the `update` handler (`ui.rs:358` and `:375`).
- Stringly-typed logic:
  - `text.starts_with("confirmed")` (`net.rs:563`)
  - `note.contains("restarting")` (`update.rs:338,513`)
  - `contains("no backup of")` (`ops.rs:242`)
  - `outcome: String` instead of an enum
- `create()` and `pack()` in `snapshot.rs` duplicate the whole tar/zstd/age and metadata code.
- Windows `cfg` branches and comments remain throughout a Linux-only project.
- Config and state files are read, changed and written without locks across processes (`config.toml`, `sched.json`, `putters.json`). Several JSON files are written non-atomically (`putters.json`, `pending_delete.json`, `pinned.json`).
- A damaged `controllers.json` or `group.json` silently reads as empty: you're locked out, or have no friends, with no message.
- Only 17 unit tests. Nothing covers `node::sync`, quota, placement, the agent confinement rules, or the UI's JS.
- Stale docs:
  - `store.rs` says "standing in for a node until M2/M3".
  - Comments in `home.rs` mention "M2/M3".
  - `PRODUCT.md` describes "a static prototype, framework undecided".
  - PLAN cites "the note in the README" about partial backups, which doesn't exist.
  - PLAN still lists the "desktop-only friend" setup and `bb setup --invite`, both gone since the server-first change.

## 5. Decisions for you

- **Sign releases.** The installer and the updater check a checksum downloaded from the same GitHub release. That proves the download is intact, not who made it. Anyone who gets push access to the releases can ship a binary that you then push to the key-holding server. minisign or cosign would close that gap.
- **Git servers default to "tips".** That's the latest commit of every branch, with no history. A restored Forgejo then has shallow repositories, which may break PR diffs and old references. Is that the default you want?
- **Plaintext phrase on the server.** The recovery phrase stays in plain text on the server until you click "I wrote them down". If nobody ever confirms, it stays there forever. A time limit might be wise.
- **Only the group creator can invite.** If the creator's server is lost for good and never recovered, the group can't change who is in it.
