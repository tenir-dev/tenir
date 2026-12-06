#!/usr/bin/env python3
# The sample agent of the cluster checks (docs/aegis/specs, section 15): an
# HTTP server on port 80 with /healthz that keeps files under /data. With
# START_DELAY=12 it sleeps 12 seconds before it listens.
import time as _t

_ENTERED = _t.time()
print(_t.strftime("%H:%M:%S"), "python entered the script", flush=True)

import hashlib
import json
import os
import signal
import ssl
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

STARTED = time.time()
DELAY = float(os.environ.get("START_DELAY", "0"))
PORT = int(os.environ.get("PORT", "80"))
DATA = os.environ.get("DATA_DIR", "/data")
HITS = 0
HOLD = []


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, flush=True)


# What the process does on SIGTERM, which a worker forwards to it when its pod
# goes away: nothing is installed (a plain image), or it logs and goes on, or
# it exits.
TERM_MODE = os.environ.get("TERM_MODE", "default")
if TERM_MODE == "log":
    signal.signal(signal.SIGTERM, lambda *_: log("SIGTERM received; going on"))
elif TERM_MODE == "exit":
    signal.signal(signal.SIGTERM, lambda *_: (log("SIGTERM received; exiting"), os._exit(0)))
log("sample agent starting, pid", os.getpid(), "delay", DELAY, "on SIGTERM:", TERM_MODE,
    "imports took", round(time.time() - _ENTERED, 3), "s")
time.sleep(DELAY)
os.makedirs(DATA, exist_ok=True)
with open(os.path.join(DATA, "boots.log"), "a") as f:
    f.write(json.dumps({"pid": os.getpid(), "started": time.time(), "delay": DELAY}) + "\n")
    f.flush()
    os.fsync(f.fileno())


def boots():
    try:
        with open(os.path.join(DATA, "boots.log")) as f:
            return [json.loads(line) for line in f if line.strip()]
    except OSError:
        return []


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        log("http", self.client_address[0], fmt % args)

    def reply(self, status, body, ctype="application/json"):
        data = body if isinstance(body, bytes) else (
            json.dumps(body) if not isinstance(body, str) else body
        ).encode()
        self.send_response(status)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def body(self):
        n = int(self.headers.get("Content-Length") or 0)
        return self.rfile.read(n) if n else b""

    def route(self):
        global HITS
        HITS += 1
        url = urlparse(self.path)
        multi = parse_qs(url.query)
        q = {k: v[0] for k, v in multi.items()}
        p = url.path
        if p == "/healthz":
            return self.reply(200, "ok", "text/plain")
        if p == "/whoami":
            return self.reply(200, {"pid": os.getpid(), "uptime": round(time.time() - STARTED, 3),
                                    "hits": HITS, "boots": len(boots()),
                                    "version": os.environ.get("VERSION", ""), "hostname": os.uname().nodename})
        if p == "/headers":
            return self.reply(200, {k: v for k, v in self.headers.items()})
        if p == "/note":
            name = q.get("name", "note").replace("/", "_")
            path = os.path.join(DATA, name)
            if self.command in ("PUT", "POST"):
                with open(path, "wb") as f:
                    f.write(self.body())
                    f.flush()
                    os.fsync(f.fileno())
                return self.reply(200, {"wrote": name})
            if os.path.exists(path):
                with open(path, "rb") as f:
                    return self.reply(200, f.read(), "text/plain")
            return self.reply(404, {"error": "no such note", "name": name})
        if p == "/notes":
            out = {}
            for n in sorted(os.listdir(DATA)):
                out[n] = os.path.getsize(os.path.join(DATA, n))
            return self.reply(200, {"files": out, "boots": len(boots())})
        if p == "/fill":
            mb = int(q.get("mb", "1"))
            name = q.get("name", "blob")
            t0 = time.time()
            h = hashlib.sha256()
            with open(os.path.join(DATA, name), "wb") as f:
                for _ in range(mb):
                    block = os.urandom(1024 * 1024)
                    h.update(block)
                    f.write(block)
                f.flush()
                os.fsync(f.fileno())
            return self.reply(200, {"mb": mb, "seconds": round(time.time() - t0, 3), "sha256": h.hexdigest()})
        if p == "/sum":
            path = os.path.join(DATA, q.get("name", "blob"))
            if not os.path.exists(path):
                return self.reply(404, {"error": "no such file"})
            h = hashlib.sha256()
            with open(path, "rb") as f:
                while True:
                    block = f.read(1024 * 1024)
                    if not block:
                        break
                    h.update(block)
            return self.reply(200, {"bytes": os.path.getsize(path), "sha256": h.hexdigest()})
        if p == "/sleep":
            time.sleep(float(q.get("s", "1")))
            return self.reply(200, {"slept": q.get("s", "1")})
        if p == "/stream":
            n, delay = int(q.get("n", "5")), float(q.get("delay", "1"))
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()
            for i in range(n):
                chunk = f"chunk {i} {time.time():.3f}\n".encode()
                self.wfile.write(b"%x\r\n%s\r\n" % (len(chunk), chunk))
                self.wfile.flush()
                time.sleep(delay)
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
            return
        if p == "/fetch":
            url = q.get("url", "")
            header, value = q.get("header", "Authorization"), q.get("value", "placeholder")
            ctx = ssl.create_default_context(cafile=os.environ.get("SSL_CERT_FILE") or None)
            headers = {header: value}
            for extra in multi.get("h", []):
                name, _, val = extra.partition(":")
                headers[name.strip()] = val.strip()
            req = urllib.request.Request(url, headers=headers)
            try:
                with urllib.request.urlopen(req, timeout=30, context=ctx) as r:
                    return self.reply(200, {"status": r.status, "body": r.read(8192).decode("utf-8", "replace")})
            except urllib.error.HTTPError as e:
                return self.reply(200, {"status": e.code, "body": e.read(8192).decode("utf-8", "replace")})
            except Exception as e:  # reported to the check, which decides
                return self.reply(200, {"error": repr(e)})
        if p == "/die":
            how = q.get("how", "exit")
            self.reply(200, {"dying": how})
            if how == "exit":
                threading.Timer(0.2, lambda: os._exit(int(q.get("code", "3")))).start()
            elif how == "oom":
                def eat():
                    while True:
                        HOLD.append(bytearray(64 * 1024 * 1024))
                        for b in HOLD[-1:]:
                            for i in range(0, len(b), 4096):
                                b[i] = 1
                        log("holding", len(HOLD) * 64, "MiB")
                threading.Thread(target=eat, daemon=True).start()
            return
        return self.reply(404, {"error": "not found", "path": self.path})

    do_GET = do_POST = do_PUT = do_DELETE = route


class Server(ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 128


log("listening on", PORT)
Server(("0.0.0.0", PORT), Handler).serve_forever()
