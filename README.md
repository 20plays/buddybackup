# buddybackup

Encrypted backups of your small, critical files (Vaultwarden, Forgejo, Gitea, KeePassXC, game saves, configs) kept by a few friends' machines. They hold copies they can't read; you can fetch yours any time. Linux only. Built on [iroh](https://iroh.computer) peer-to-peer connections and post-quantum [age](https://age-encryption.org) encryption.

## Install

On your desktop (makes your keys and 24-word recovery phrase, sets up storage for friends, starts in the background):

```sh
curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh
```

It prints almost nothing: it opens the control page when it finishes (where your 24 recovery words are shown to write down), and adds **Buddybackup** to your app menu, so from then on you open it with a click and never need a terminal. (`bb open` does the same from a shell.)

Join a friend's group by adding their invite: `... | sh -s -- setup --invite <their invite>`.

### A server or container that runs an app

On the control page: Computers, Add a computer, Make the command. Paste that one line in the container as root. It installs `bb`, links to your storage, starts at boot, and prints a short code to paste back on the page. After that, "Protect something" picks the app.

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
