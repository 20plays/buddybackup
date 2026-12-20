# buddybackup

Encrypted backups of your small, critical files (Vaultwarden, Forgejo, Gitea, KeePassXC, game saves, configs) kept by a few friends' machines. They hold copies they can't read; you can fetch yours any time. Linux only. Built on [iroh](https://iroh.computer) peer-to-peer connections and post-quantum [age](https://age-encryption.org) encryption.

## Install

You need two kinds of computer:

- **A server that is always on** (a home server, mini PC, Raspberry Pi, or a small rented Linux server). It keeps your encrypted backups, and later your friends' too. Run this on it:

  ```sh
  curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh -s -- server
  ```

  It makes your keys, starts at boot, and prints one code.

- **Your desktop**, for choosing what to protect and managing everything. Run:

  ```sh
  curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh
  ```

  It opens the Buddybackup app (and adds it to your app menu). Paste the server's code there, write down your 24 recovery words when the app shows them, and choose what to protect. No terminal needed after that.

### An app in a container

In the app: Computers, Add a computer, Make the command. Paste that one line in the container as root. It installs `bb`, links to your server, starts at boot, and prints a short code to paste back in the app.

### Updating

The app's Computers page updates everything you own (desktop, server, containers) from the newest GitHub release, one machine at a time, and rolls back by itself if something goes wrong.

## What it does

- Each backup is encrypted to your key before it leaves the machine, and kept by at least 2 friends.
- Keep a pinned safety copy before risky changes; deletes have a 6-hour undo.
- Git servers back up the latest commit of every branch by default (or the whole thing if you choose).
- Lose everything? Your 24 words plus a friend's recovery ticket bring it all back (`bb recover`).

See [PLAN.md](PLAN.md) for the full design and status, and [docs/TESTING-M4.md](docs/TESTING-M4.md) for the real-machine test steps.

## Build

```sh
cargo build --release
./tests/e2e-local.sh   # and the other tests/e2e-*.sh
```

Licensed under MIT or Apache-2.0, at your option.
