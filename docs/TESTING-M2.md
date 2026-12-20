# Testing M2: controller and agent over iroh

M2 adds the network link: an **agent** (in an app's LXC) that you manage from a **controller** (your desktop), both identified by iroh node ID. Nothing here uses friends yet; backups still go to a local folder standing in for the node (M3).

## Test A: automatic, on this machine (about 10 seconds)

```bash
cargo build
./tests/e2e-m2.sh
```

It starts an agent and a controller with separate homes and node IDs on loopback (no internet), then checks:
a stranger is refused, a ticket works once, status / backup / verify / extract / in-place restore work from the controller, an agent without a key refuses to restore, and a revoked controller is refused. It deletes everything it made.

## Test B: two real machines (you run this)

You need `bb` on both (use `dist/bb`, the static build, in LXCs). Pick a folder for the backups on the agent's side, for example `/var/lib/bb/store`.

**On the agent machine (inside the app's LXC):**

```bash
bb keygen --out /root/identity.txt        # once; keep this file safe and OFFLINE-backed-up
bb agent init --store /var/lib/bb/store --identity /root/identity.txt
bb agent add-item vaultwarden --plugin vaultwarden --data-dir <your vaultwarden data folder>
bb agent ticket                            # prints bbenr1-...
bb run                                     # leave running (a systemd service later)
```

Using `--identity` lets this one agent also restore. To see the "no key" behaviour instead, run `bb agent init` with `--recipient age1pq1...` (the public key only).

**On your desktop:**

```bash
bb ctl enroll <ticket> --name vault
bb ctl status vault
bb ctl backup vault vaultwarden
bb ctl restore vault vaultwarden --verify          # safe: touches nothing live
bb ctl restore vault vaultwarden --to /tmp/vw-check # safe: unpack elsewhere
```

Do not run a plain `bb ctl restore vault vaultwarden` (in place) until you've done the temporary-clone test in `docs/TESTING-M1.md`.

Connections use iroh's relay and discovery servers by default, so they work across NATs. On a LAN only, you can add `--addr <ip:port>` to `enroll`.
