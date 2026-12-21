# buddybackup

Encrypted backups of your small, critical files (Vaultwarden, Forgejo, Gitea, KeePassXC, game saves, configs) kept by a few friends' machines. They hold copies they can't read; you can fetch yours any time. Linux only. Built on [iroh](https://iroh.computer) peer-to-peer connections (direct when possible; n0's public relays help machines find each other and carry traffic when they can't connect directly, so no port forwarding is needed) and post-quantum [age](https://age-encryption.org) encryption.

## Install

You need two kinds of computer:

- **A server that is always on** (a home server, mini PC, Raspberry Pi, or a small rented Linux server). It keeps your encrypted backups, and later your friends' too. Run this on it:

  ```sh
  curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh -s -- server
  ```

  It makes your keys, starts at boot, and prints one code. (Without root it asks systemd to keep it running while you're logged out; if that needs your password it tells you the one command to run.)

- **Your desktop**, for choosing what to protect and managing everything. Run:

  ```sh
  curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh
  ```

  It opens the Buddybackup app (and adds it to your app menu). Paste the server's code there, write down your 24 recovery words when the app shows them, and choose what to protect. No terminal needed after that.

### An app in a container

In the app: Computers, Add a computer, Make the command. Paste that one line in the container as root. It installs `bb`, links to your server, starts at boot, and prints a short code to paste back in the app.

### Lost your server?

Set up a new one from your 24 words plus a recovery ticket from any friend (they make it on their Friends page):

```sh
curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh -s -- recover --ticket bbrec1-...
```

It asks for the words, pulls your encrypted backups back from friends, lists your items by name, and prints a code. Paste that code in the app (Computers, Reconnect) and restore what you need.

### Updating

Nothing to do: from 0.3 on, every computer (yours and your friends') installs new releases by itself, each at its own time within about 12 hours, and goes back to the old version by itself if the new one won't start. Only releases signed with buddybackup's release key are installed. You can pause it on the Settings page (or `bb settings --auto-update off` on a server). The Computers page's "Update all" updates everything you own right away.

Computers on a version before 0.3 can't update themselves yet: click "Update all" once (each friend does the same in their own app).

### Alerts

On the Settings page, paste an ntfy topic address (install the free ntfy app, subscribe to a topic name nobody would guess, use `https://ntfy.sh/<that name>`) or any address that accepts a posted message. You get one message when a backup keeps failing, is paused waiting for you, or a friend's server has been out of reach for a day, and one when it's fixed.

### Friends and groups

A group is a few friends whose servers keep encrypted copies of each other's backups (2 copies each by default; nobody can read what they hold). The person who starts a group decides who may invite others, on the Settings page: only them, them and people they choose, or everyone. People they choose can also remove members (not the creator, and not each other), so the group keeps going while the creator is away. Anyone except the creator can leave (Friends, then More); friends then delete their copies of your backups after 6 hours, and you delete theirs. To join another group, leave yours first.

Everyone should be on 0.4 or later. A friend on an older version still takes part, and sees new members once the creator's server has signed them in (within seconds while it's online), but can't use an invite from someone other than the creator.

## What it does

- Each backup is encrypted to your key before it leaves the machine, kept on your server, and copied to 2 friends once you've invited them.
- Keep a pinned safety copy before risky changes. Stopping protection of an item has a 6-hour undo. (Inside a file set, a deleted file is gone from the backup after the next run; freeze a safety copy first if you might want it back.)
- Git servers back up the latest commit of every branch by default (or the whole thing if you choose).
- GitHub: every repository of your account or organisation, with every branch, tag and its full history (Protect something, then GitHub). Give it a read-only token for private repositories; the token stays on that computer and is never part of the backup. Issues, pull requests and wikis aren't included.
- Lose everything? Your 24 words plus a friend's recovery ticket bring it all back (see "Lost your server?").

See [PLAN.md](PLAN.md) for the full design and status, and [docs/TESTING-M4.md](docs/TESTING-M4.md) for the real-machine test steps.

## Releasing (maintainer)

1. Push a tag: `git tag v0.3.0 && git push origin v0.3.0`. CI runs every test, builds the binaries and makes a **draft** release. Nobody sees a draft.
2. On your own computer, where the signing key is (`~/.config/buddybackup-release/release.key`; back it up offline, never commit it): `scripts/sign-release.sh v0.3.0`. It checks the checksums, signs, uploads the signatures and publishes. Every machine then updates itself within about 12 hours.

A release must keep working with the one before it, because machines run mixed versions for those hours (see "Compatibility rule" in PLAN.md). If the key is ever lost or exposed: make a new one with `bb release keygen --out <file>`, add its public key to `RELEASE_KEYS` in `crates/bb/src/release.rs` next to the old one, release, sign that release with the old key, and drop the old key a few releases later.

## Build

```sh
cargo build --release
cargo test --workspace
for t in local m2 m3 m4 update recover desktop container; do ./tests/e2e-$t.sh; done
```

Licensed under MIT or Apache-2.0, at your option.
