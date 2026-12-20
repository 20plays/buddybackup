# Testing M1 (Vaultwarden, local store)

Two tests. Test A needs nothing but this machine. Test B is the real one, on your Vaultwarden LXC.
You run test B yourself; buddybackup is never given access to your server.

## A. Fake data folder (no server)

```bash
cd ~/buddybackup
cargo build --release --target x86_64-unknown-linux-musl   # or: use dist/bb
BB=$PWD/dist/bb ./tests/e2e-local.sh                         # ends with: ALL PASSED
```

Needs `sqlite3`. It works in a temp dir and removes it afterwards.

## B. Your real Vaultwarden LXC (community-scripts install)

`dist/bb` is a single static binary (about 6 MB, no dependencies), so it runs in any LXC. Nothing is
installed in the LXC; you copy one file to `/tmp` and delete it at the end.

### 1. Find out how your Vaultwarden is set up (read-only)

Run inside the LXC (Proxmox: `pct enter <ctid>`):

```bash
systemctl cat vaultwarden | grep -iE 'ExecStart|WorkingDirectory|EnvironmentFile|User='
systemctl is-active vaultwarden
# data folder + database type (the env file path comes from EnvironmentFile above):
grep -iE 'DATA_FOLDER|DATABASE_URL|ROCKET_PORT|ROCKET_TLS|DOMAIN' <env-file-from-above>
ls -la <data folder>
```

You're looking for: the **data folder** (contains `db.sqlite3`, `rsa_key*`, `attachments/`),
the **service name** (expected `vaultwarden`), and that the database is **SQLite** (no `DATABASE_URL`, or one
ending in `.sqlite3`). If it uses Postgres/MySQL, stop: that variant isn't built yet.
Send me those few lines (no secrets: do not paste `ADMIN_TOKEN`) and I'll set the manifest for you.

### 2. Copy the binary in

On the Proxmox host (or any way you like):

```bash
pct push <ctid> /path/to/dist/bb /tmp/bb --perms 755
```

### 3. Make a manifest with your values

Inside the LXC, `/tmp/vw.toml`. Start from the built-in one (`plugins/vaultwarden.toml`) and change
`data_dir`, the `stop`/`start` commands and the `health` command to match step 1. If the health URL is
https with a self-signed certificate, use `curl -fsSk`.

### 4. Non-destructive test (does not stop Vaultwarden)

```bash
cd /tmp && ./bb keygen --out /tmp/id.txt                 # copy this file somewhere safe if you keep the backup
./bb backup /tmp/vw.toml --store /tmp/bbstore --identity /tmp/id.txt
./bb status /tmp/vw.toml --store /tmp/bbstore
./bb restore /tmp/vw.toml --store /tmp/bbstore --identity /tmp/id.txt --verify
./bb restore /tmp/vw.toml --store /tmp/bbstore --identity /tmp/id.txt --to /tmp/vw-restored
sqlite3 /tmp/vw-restored/db.sqlite3 'select count(*) from users; select count(*) from ciphers;'
```

Expected: the backup reports 1 database and some files; verify says `Verified ... passed integrity check`;
the counts match what you expect (compare to the same queries on the live `db.sqlite3`).

### 5. Real in-place restore (do this on a throwaway copy, not your live LXC)

Make a temporary full clone, restore into it, check you can log in, then destroy it:

```bash
# on the Proxmox host; a full clone needs as much disk as the LXC, and is deleted afterwards
pct clone <ctid> 9999 --full --hostname bb-test && pct start 9999
# copy bb, vw.toml and the store/id.txt into CT 9999, then inside it:
#   break something (e.g. delete the attachments folder), then
#   ./bb restore /tmp/vw.toml --store /tmp/bbstore --identity /tmp/id.txt
# open the clone's Vaultwarden in a browser and check your vault, then:
pct stop 9999 && pct destroy 9999 --purge
```

An in-place restore never deletes: your old data is moved to `<data folder>.bb-aside-<time>`.
If the clone shares an IP/hostname with the original, don't run both on the same network name at once.

### 6. Clean up

```bash
rm -rf /tmp/bb /tmp/vw.toml /tmp/id.txt /tmp/bbstore /tmp/vw-restored
```
