#!/usr/bin/env python3
"""The tests' way of pressing what the app presses: `api.py <bb> --home H --port N` runs
`bb api` (the app's own channel) and passes /api/overview and /api/do on to it."""
import json, os, subprocess, sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

bb, home, port = sys.argv[1], sys.argv[3], int(sys.argv[5])
lock, waiting, child, last = threading.Lock(), {}, None, 0


def read(p):
    for line in p.stdout:
        v = json.loads(line)
        if v.get("event") == "updated":
            break
        with lock:
            w = waiting.pop(v.get("id"), None)
        if w:
            w[1].update(v)
            w[0].set()
    # Replaced or gone: the next request starts the current program, as the app does.
    global child
    with lock:
        if child is p:
            child = None
            for done, _ in waiting.values():
                done.set()
            waiting.clear()


def ask(req):
    global child, last
    done, got = threading.Event(), {}
    with lock:
        if child is None:
            child = subprocess.Popen([bb, "--home", home, "api"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            threading.Thread(target=read, args=(child,), daemon=True).start()
        last += 1
        waiting[last] = (done, got)
        child.stdin.write(json.dumps(dict(req, id=last)) + "\n")
        child.stdin.flush()
    done.wait(600)
    return got.get("result", {"error": got.get("error", "bb api stopped")})


class H(BaseHTTPRequestHandler):
    def answer(self, v):
        b = json.dumps(v, separators=(",", ":"), ensure_ascii=False).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)

    def do_GET(self):
        self.answer(ask({"overview": True}))

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        try:
            self.answer(ask({"do": json.loads(body)}))
        except ValueError as e:
            self.answer({"error": f"bad request: {e}"})

    def log_message(self, *a):
        pass


s = ThreadingHTTPServer(("127.0.0.1", port), H)
print(f"Controller UI: http://127.0.0.1:{port}/#{os.urandom(16).hex()}", flush=True)
s.serve_forever()
