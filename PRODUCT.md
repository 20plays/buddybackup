# Product

<!-- impeccable:product-schema 1 -->

## Platform

Linux desktop app (GTK 4 and libadwaita), with a web page as the fallback

## Stack
The desktop app is `crates/bb-app` (Rust, GTK 4, libadwaita; follows the GNOME guidelines and the desktop's own accent colour and light or dark setting). It talks to `bb api` over stdin/stdout. Whether the owner is safe is decided once, in `crates/bb/src/safety.rs`, for the app and the page alike. Its own drawing: shields for the verdict, and the chain of places each backup is kept (solid: there, dashed: missing).

The fallback where GTK can't run is a single HTML page (plain JavaScript, no framework) embedded in the `bb` binary and served on 127.0.0.1 by `bb ui` (Rust). `docs/ui-prototype/index.html` is the original clickable prototype with fake data.

## Users
Homelabbers who back each other up: technical friends running Forgejo, Vaultwarden, Gitea, KeePassXC, 1Password in LXCs, Docker, bare metal or a desktop. They open the UI occasionally, to glance at "is everything backed up and healthy", and urgently when something breaks or before a risky change (pin, restore, undelete). The primary user manages everything from a desktop and is not looking at it daily.

## Product Purpose
buddybackup is a peer backup system: each person's critical small files (app databases, password manager files, game saves, notes) are encrypted at the source and kept as one verified current copy on two or more friends' machines, so any friend's setup can be rebuilt from the others. The controller UI is the management surface: show health at a glance, surface what needs a human decision, and run restores, pins, undeletes, invites and joins. Success: a glance answers "am I safe right now?", and anything that needs attention names the item, the reason and the one action to resolve it.

## Positioning
Not a history or archive tool: one verified current copy per item per friend, plus at most one owner-pinned safety copy. Friends hold only ciphertext. Friend-to-friend over iroh: no port forwarding, and no central service beyond n0's public relays, which only help machines reach each other.

## Operating Context
Desktop, used by the owner of the data. The UI is a view over agents (in each LXC/app), a node (stores and replicates), and friends' nodes. Key states it must show: healthy, a backup running, waiting for an offline desktop, items skipped (too large), deletes held by the mass-delete guard, deletes pending (6-hour undo window), peers full or unreachable, old pins, last verified restore.

## Capabilities and Constraints
- One current verified copy per item per peer; replace only after the new copy is fully received and verified.
- Pin: at most one frozen copy per item, owner-only, counts against quota, reminder after 30 days.
- Deletes propagate to friends after 6 hours and are restorable (undelete) during that window; pinned copies are never deleted by propagation.
- Mass-delete guard holds deletes when a large share of a set disappears at once and asks the owner.
- Loose-file sets: skipped oversize files are listed under "needs attention", never fail a run; sets that suddenly grow pause and ask.
- Quota is one soft budget per owner per friend (default 2 GB); warn at 80%.
- Restore uses the current copy by default; `--pinned` and `--deleted` variants. Restores are only "done" when the plugin's verify passes. Existing data is moved aside, never deleted.
- Controller can restore but not browse decrypted contents (decryption stays on the node).
- Recovery uses a 24-word phrase plus one friend's invite ticket.
- Joining uses invite tickets (`bb invite`, `bb join`); undecided: who may invite.
- Terminology: item, set, agent, node, peer/friend, current copy, pinned copy, pending delete, needs attention.

## Brand Commitments
Name: buddybackup. Its own identity (does not need to match InferenceBuddy or other projects). No other commitments.

## Evidence on Hand
No real users or telemetry yet. All data in the prototype is synthetic and must be labeled as such. No logo or brand assets exist.

## Product Principles
1. Answer "am I safe?" before anything else; calm when healthy, specific when not.
2. Every problem names the item, why, and the single next action; no generic alerts.
3. Destructive and irreversible things (restore over live data, unpin, confirm delete) say exactly what happens and what stays recoverable.
4. Honest about time: countdowns, last verified, last seen, not vague "recently".
5. Never imply history exists: there is one current copy and at most one pin.

## Accessibility & Inclusion
Not established beyond normal expectations: keyboard operable, readable contrast, state never conveyed by color alone.
