# Testing M3: the node, friends, pins and deletes

## Test A: automatic (about 30 seconds)

```bash
cargo build
./tests/e2e-m3.sh
```

It starts an owner node and three friend nodes (one with almost no space), an agent and a controller, each with its own node ID, on loopback. It checks: friends join with one-use invites; a backup lands on exactly 2 friends and a full friend is skipped; nodes hold only ciphertext; a pin survives the next backup; delete starts a countdown, stays restorable, and undelete cancels it on every friend; unpin removes it; fetch works after losing the local copy and skips a corrupted friend copy; restore through the node returns the latest data; a stranger is refused. Everything it makes is deleted afterwards.

The 6-hour expiry itself is covered by unit tests (`cargo test`), not by waiting six hours.

## Test B: with real friends (you and a friend run this)

Each person runs a node, ideally in its own LXC or on a always-on machine. Use `dist/bb`.

**You (owner), on the node machine:**

```bash
bb node init --store /var/lib/bb/node --name <your name> --copies 2
bb run                      # leave running
bb node invite              # prints bbinv1-..., send it to a friend
bb node ticket              # prints bbenr1-..., for your own agent / controller
```

**Your friend, on their node machine:**

```bash
bb node init --store /var/lib/bb/node --name <their name>
bb run
bb node join <invite> --name <their name>
```

**Your agent (in the Vaultwarden LXC):** point it at your node instead of a folder:

```bash
bb agent init --store /var/lib/bb/unused --identity /root/identity.txt
bb agent add-item vaultwarden --plugin vaultwarden --data-dir <data folder>
bb agent link-node <the bbenr1 ticket from your node>
bb run
```

**Your desktop:**

```bash
bb ctl enroll <agent ticket> --name vault
bb ctl enroll <node ticket>  --name node
bb ctl backup vault vaultwarden
bb ctl status vault              # friend copies 2/2 once two friends have joined
bb ctl node-status node
bb ctl pin node vaultwarden      # before something risky
bb ctl delete node vaultwarden   # starts the 6-hour countdown
bb ctl undelete node vaultwarden
bb ctl restore vault vaultwarden --verify
```

With only one friend you will see "1 of 2 friend copies" and a warning: that is the intended behaviour. If friends are on LANs without internet discovery, add their addresses with `bb node member-addr <name> <ip:port>`.

Do not run an in-place restore on real data until the M1 temporary-clone test has passed.
