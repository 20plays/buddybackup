<div align="center">

<img src="crates/bb-app/icons/io.github._20plays.Buddybackup.svg" width="96" alt="">

# Buddybackup

**Back up the files you can't afford to lose, and let a few friends hold the copies, without letting them read a single byte.**

<img src="docs/screenshots/home.png" width="760" alt="The Buddybackup app: Everything is safe, with each protected item on your server and at a friend's">

[![Docs](https://img.shields.io/badge/Docs-1f3a35?style=for-the-badge)](docs/GUIDE.md)
[![More screenshots](https://img.shields.io/badge/More_screenshots-e5a23c?style=for-the-badge)](docs/SCREENSHOTS.md)

</div>

## How it works

1. **Install the desktop app** on your own computer. Everything else is done from inside it.
2. **Add a server**, where your backups go: a computer that's always on (a home server, mini PC, Raspberry Pi or small rented Linux server). The app gives you one command to run on it, and you paste back the code it prints.
3. **Add agents**, where the files you need backed up are. The computer running the app is already one. For another computer or a container, choose **Computers → Add a computer** and run the command there.
4. **Choose what to protect**, then invite a few friends. Their servers keep encrypted copies of your backups, and yours keeps theirs.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh
```

That installs the desktop app and adds it to your app menu.

*Linux only, with systemd or runit (Void). The app needs GTK 4 and libadwaita 1.5 or newer (`libadwaita` on Arch, Fedora and Void, `libadwaita-1-0` on Debian 13 and Ubuntu 24.04); without them, the same controls open in your browser.*

**Reset your computer, or got a new one?** Install it again, choose "I already use Buddybackup" and type your 24 words. It then offers to take the old computer's place and get your files back.

## What you get

- **You can see that it works.** One sentence says whether everything is safe, and why. Friends prove every day that their copies are whole, damaged copies are replaced by themselves, and every backup is test-restored weekly.
- **Only what you have now.** A backup holds the current version of your files, so it doesn't pile up old ones. See [what that means for deleted files](docs/GUIDE.md#what-a-backup-holds).
- **GitHub, all of it or what you pick.** Repositories GitHub has taken down are skipped, and the rest are still backed up.
- **Private by default.** Everything is encrypted with post-quantum [age](https://age-encryption.org) encryption before it leaves your machine. Friends hold copies they can't read.
- **No setup headaches.** Machines connect directly over [iroh](https://iroh.computer) peer-to-peer links. No port forwarding, no accounts, no cloud bill.

## Build from source

```sh
cargo build --release                  # bb alone; needs no GTK
cargo build --release -p bb-app        # the desktop app (needs the GTK 4 and libadwaita dev packages)
cargo test --workspace
tests/run-all.sh
```

Licensed under MIT or Apache-2.0, at your option.
