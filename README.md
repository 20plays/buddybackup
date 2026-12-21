# buddybackup

**Back up the files you can't afford to lose, and let a few friends hold the copies, without letting them read a single byte.**

Your password vault, your Git server, your game saves, your configs: small but critical. Buddybackup encrypts them on your machine and keeps copies on your friends' computers, and they keep yours. If your server dies, your friends hand your backups back.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh
```

That installs the Buddybackup desktop app and adds it to your app menu. Open it and it walks you through the rest.

*Linux only.*

## How it works

- **Private by default.** Everything is encrypted with post-quantum [age](https://age-encryption.org) encryption before it leaves your machine. Friends hold copies they can't read.
- **No setup headaches.** Machines connect directly over [iroh](https://iroh.computer) peer-to-peer links. No port forwarding, no accounts, no cloud bill.
- **Friends, not a company.** Make a group of friends who keep encrypted copies of each other's backups. Two copies of each, by default.
- **Pick what matters.** Vaultwarden, Forgejo, Gitea, KeePassXC, game saves, config folders, or every repository on a GitHub account, with all branches, tags and history.
- **Safety copies.** Pin a copy before a risky change, and get a 6-hour undo when you stop protecting something.
- **Hands-off.** It updates itself with signed releases, rolls back if an update won't start, and sends you an alert if a backup keeps failing.
- **Recoverable.** Lose everything and your 24 recovery words plus a ticket from any friend bring it all back.

## Learn more

- [PLAN.md](PLAN.md): the full design
- [README.md.old](README.md.old): the original technical README (server setup, recovery, releasing, building)

Licensed under MIT or Apache-2.0, at your option.
