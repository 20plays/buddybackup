# Buddybackup guide

[← Back to the README](../README.md) · [Screenshots](SCREENSHOTS.md)

## Setting up

You need the desktop app and a server.

1. Install the app on your desktop:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh
   ```

2. In the app, choose **Set up a new server**. Run the command it shows on a computer that's always on:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh -s -- server
   ```

   It makes your keys, starts at boot and prints one code. (Without root it asks systemd to keep it running while you're logged out; if that needs your password it tells you the one command to run.)
3. Paste the code into the app.
4. Write down your 24 recovery words when the app shows them.
5. Choose **Protect something**.

## Agents: other computers and containers

The computer running the app can be backed up straight away. For anything else, choose **Computers → Add a computer** and make the command. Run it as root on that computer or inside the container. It installs Buddybackup, links to your server and starts at boot.

## Extra servers

If you have more than one computer that stays on, the others can each keep a full copy of your server: **Computers → Add an extra server**, and run the command there.

- It copies your backups, your records and your key every minute. Use only a computer you control.
- Your friends change nothing, and it isn't counted as one of their copies.
- If your server is gone for about five minutes, an extra stands in for it under the same ID, so your computers and friends find it as before. You get an alert if you've set one up.
- Know it's dead? Press **Take over now** on the Computers page, or run `bb extra --take-over` on the extra.
- When your server comes back, it gets whatever happened meanwhile, including things you removed, and takes its job back. If you changed the very same thing on both, the stand-in's version wins.
- Server never coming back, or moving to new hardware? **Keep this one** on the Computers page (or `bb extra --keep`). The old one then becomes an extra and stops backing up apps of its own.
- If you set up a new server from your 24 words, add your extra servers to it again.
- A backup made just before your server died is fetched back from a friend, or sent again by the computer that made it.

## What you can protect

| What | Notes |
| --- | --- |
| KeePass | Every `.kdbx` database on your computers, at once or one folder at a time. |
| Files and folders | Game saves, notes, documents, configs. Single files over 100 MB are left out until you say otherwise. |
| GitHub | Branches, tags and full history. Issues, pull requests and wikis aren't included. |
| Vaultwarden, Forgejo, Gitea | Git servers keep the latest commit of every branch by default, or everything if you choose. |
| 1Password | Exports you save into a folder. |

### GitHub

Restoring gives you an ordinary folder of files for each repository (`mirrors/<owner>/<name>`), and beside it `<name>.git` with every branch and all history. To put one back on GitHub, create an empty repository there and run `git push --mirror <its address>` inside the `.git` folder.

Every repository is backed up by default, including ones you make later. To pick some, turn off **Back up every repository**, choose **Show them** and tick the ones you want. Repositories you untick are no longer backed up, and their local copy is deleted (unless GitHub has blocked them, so it can't be copied again).

A read-only token (access to Contents) is needed for private repositories. It stays on that computer and is never part of the backup.

If GitHub has blocked a repository (a DMCA takedown, for example) or removed it, it is skipped and the others are still backed up. A copy made before that happened stays in your backup.

## What a backup holds

A backup holds what you have now, without old versions. If you delete or overwrite a file, the next backup no longer has the old one. Before a risky change, freeze a safety copy on the item's page: it stays until you remove it.

A repository that GitHub has removed or blocked keeps the copy already made. Branches you delete or rewrite on GitHub go from the backup too.

If all of a file set vanishes at once, or more than half of a set of five or more files (a drive not mounted, say), the backup pauses and asks you first.

## Friends and groups

A group is a few friends whose servers keep encrypted copies of each other's backups (2 copies each by default; nobody can read what they hold). The person who starts a group decides who may invite others: only them, people they choose, or everyone. People they choose can also remove members, but not the creator or each other. Anyone except the creator can leave; friends then delete their copies of your backups after 6 hours.

## Lost your server?

Set up a new one from your 24 words plus a recovery ticket from any friend (they make it on their Friends page):

```sh
curl -fsSL https://raw.githubusercontent.com/20plays/buddybackup/main/install.sh | sh -s -- recover --ticket bbrec1-...
```

It asks for the words, pulls your encrypted backups back from friends and prints a code. Paste that code in the app (**Computers → Reconnect**) and restore what you need.

## Updates

Every computer installs new releases by itself within about 12 hours, and goes back to the old version if the new one won't start. Only releases signed with Buddybackup's release key are installed.

## Alerts

On the Settings page, paste an ntfy topic address (`https://ntfy.sh/<a name nobody would guess>`) or any address that accepts a posted message. You get a message when a backup keeps failing, is paused waiting for you, or a friend's server has been out of reach for a day.

## For maintainers

See [PLAN.md](../PLAN.md) for the design. To release, push a `v*` tag, then run `scripts/sign-release.sh <tag>` where the signing key is.
