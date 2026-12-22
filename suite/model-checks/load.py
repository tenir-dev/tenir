# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""Sends streamed requests at a steady rate and says what each came to.
load.py <url> <token file> <seconds> <requests per second> <out.jsonl> [class,class...] [tokens]"""
import http.client, json, sys, threading, time, urllib.parse

url, token, seconds, rate, out = sys.argv[1], open(sys.argv[2]).read().strip(), float(sys.argv[3]), float(sys.argv[4]), sys.argv[5]
classes = sys.argv[6].split(",") if len(sys.argv) > 6 else ["chat"]
tokens = int(sys.argv[7]) if len(sys.argv) > 7 else 20
where = urllib.parse.urlparse(url)
lock, lines = threading.Lock(), []

def one(i):
    cls = classes[i % len(classes)]
    began = time.time()
    r = {"at": round(began, 2), "class": cls}
    try:
        c = http.client.HTTPConnection(where.hostname, where.port, timeout=60)
        h = {"Authorization": f"Bearer {token}", "Content-Type": "application/json"}
        if cls != "none":
            h["Tenir-Class"] = cls
        c.request("POST", "/v1/chat/completions", json.dumps({"model": "support-assistant", "stream": True, "max_tokens": tokens,
            "ignore_eos": True, "stream_options": {"include_usage": True},
            "messages": [{"role": "user", "content": f"request {i} " + "word " * 50}]}), h)
        a = c.getresponse()
        r["code"], r["version"] = a.status, a.getheader("x-version")
        body, first = b"", None
        while chunk := a.read1(65536):
            first = first or time.time()
            body += chunk
        r["ttft"] = round((first or time.time()) - began, 3)
        r["done"] = b"[DONE]" in body
        if a.status != 200:
            r["body"] = body[:200].decode(errors="replace")
    except Exception as e:
        r["error"] = f"{type(e).__name__}: {e}"
    r["took"] = round(time.time() - began, 3)
    with lock:
        lines.append(r)

threads, start, n = [], time.time(), 0
while time.time() - start < seconds:
    t = threading.Thread(target=one, args=(n,)); t.start(); threads.append(t); n += 1
    time.sleep(max(0, start + n / rate - time.time()))
for t in threads:
    t.join()
lines.sort(key=lambda r: r["at"])
with open(out, "w") as f:
    for r in lines:
        f.write(json.dumps(r) + "\n")
count = {}
for r in lines:
    ok = r.get("code") == 200 and r.get("done")
    key = f"{r.get('version')} {'ok' if ok else r.get('code') or r.get('error')}" + ("" if ok or r.get("code") != 200 else " cut")
    count[key] = count.get(key, 0) + 1
ttft = sorted(r["ttft"] for r in lines if r.get("code") == 200 and "ttft" in r)
print(json.dumps({"sent": len(lines), "outcomes": count, "ttft_p50": ttft[len(ttft)//2] if ttft else None, "ttft_max": ttft[-1] if ttft else None}))
