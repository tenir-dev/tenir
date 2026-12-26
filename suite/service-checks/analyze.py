#!/usr/bin/env python3
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
"""Says for each phase what each caller got, and the fewest ready copies
behind the address."""

import json
import sys
from collections import Counter
from pathlib import Path


def lines(path):
    for line in path.read_text().splitlines():
        try:
            yield json.loads(line)
        except ValueError:
            continue


def main():
    out, callers = Path(sys.argv[1]), sys.argv[2:]
    marks = list(lines(out / "marks.jsonl"))
    answers = {name: list(lines(out / f"{name}.jsonl")) for name in callers}
    endpoints = list(lines(out / "endpoints.jsonl")) if (out / "endpoints.jsonl").exists() else []
    slices, seen = {}, []
    for line in endpoints:
        slices[line["slice"]] = line["ready"]
        seen.append((line["at"], sum(len(ready) for ready in slices.values())))
    for this, following in zip(marks, marks[1:]):
        start, end = this["at"], following["at"]
        counts = [n for at, n in seen if start <= at < end]
        held = [n for at, n in seen if at < start][-1:]
        fewest = min(counts + held, default=None)
        print(f"PHASE {this['mark']} ({(end - start) / 1000:.0f} s): fewest ready copies {fewest}")
        for name in callers:
            these = [a for a in answers[name] if start <= a["at"] < end]
            bad = [a for a in these if a.get("error") or a["status"] != 200]
            took = sorted(a["took"] for a in these if a not in bad) or [0]
            by = dict(Counter(a.get("version", "none") for a in these))
            print(
                f"  {name:9} sent {len(these):5} lost {len(bad):4} by {by} "
                f"p50 {took[len(took) // 2]} p99 {took[int(len(took) * 0.99)]} longest {took[-1]} ms"
            )
            for text, n in Counter((a.get("error") or str(a["status"]))[:140] for a in bad).most_common(3):
                print(f"            {n} x {text}")


main()
