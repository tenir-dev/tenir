#!/usr/bin/env python3
"""parallel_get.py <count> <actor prefix> <path>: <count> requests through the
router at once, one actor each (<prefix>-<n>), and a line per request:
<n> <status> <seconds>. Used by the capacity check."""
import concurrent.futures
import subprocess
import sys
import time

count, prefix, path = int(sys.argv[1]), sys.argv[2], sys.argv[3]


def one(n):
    t0 = time.time()
    r = subprocess.run(["viarouter", f"{prefix}-{n}", path], capture_output=True, text=True)
    lines = r.stdout.strip().splitlines()
    status = lines[-1].split()[0] if lines else "none"
    body = lines[0][:80] if len(lines) > 1 else r.stderr.strip()[:80]
    return n, status, round(time.time() - t0, 2), body


with concurrent.futures.ThreadPoolExecutor(max_workers=count) as ex:
    for n, status, secs, body in ex.map(one, range(count)):
        print(n, status, secs, body, flush=True)
