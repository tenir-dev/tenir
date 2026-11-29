#!/usr/bin/env bash
# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A build's timeline, from what GitHub, the record and Argo CD keep. It reads
# and prints; it changes nothing on GitHub or on the cluster.
#
# For each step of the platform that Tenir changed through a pull request, one
# row: the pull request opened, the gate's check that passed it, the merge,
# Argo CD seeing the merge's commit, beginning its sync at that commit and
# ending it, the Application synced and healthy there, the keeper's `applied`
# check, and the next pull request opened. Then the time from Tenir's first
# platform pull request to the placement's, split into the waits between those
# moments, each pull request's once, so that the steps of a first build, which
# share one pull request, count once; and each run of the gate's workflow split
# into the runner starting, the image's pull and the check itself.
#
#   suite/gate/timeline.sh [first [last]]   the pull requests numbered first to
#                                           last [every one]
#   suite/gate/timeline.sh watch            each change of Argo CD's
#                                           Applications, one JSON line each,
#                                           until stopped
#
# GitHub gives the pull requests, their checks and the gate's runs, and the
# record's changelog gives each step's merge commit and its checks. Argo CD
# keeps when each sync began and ended in each Application's history, but not
# when it saw a commit nor when the Application turned healthy, and the
# cluster keeps its events for an hour. So during a build run `watch` beside
# it, keep what it prints, and name that file here afterwards.
#
# It needs gh, signed in or with GH_TOKEN, jq, python3 and, for a cluster,
# kubectl, and in the environment:
#   TENIR_TIMELINE_REPOSITORY  the record repository, owner/name
# and optionally:
#   TENIR_TIMELINE_CLUSTER     the charter's cluster, whose changelog/<cluster>/
#                              is read [lab]
#   TENIR_TIMELINE_REF         the record's revision whose changelog is read
#                              [main]
#   TENIR_TIMELINE_CONTEXT     the cluster's kubectl context: Argo CD's history
#                              and its polling settings come from there; without
#                              it, Argo CD's columns are empty
#   TENIR_TIMELINE_ARGO_NAMESPACE  Argo CD's namespace [argocd]
#   TENIR_TIMELINE_WATCH       a file that `watch` printed during the build
#   TENIR_TIMELINE_VERIFY_APP_ID   the tenir-verify app, whose check alone
#                              counts [every tenir/verify but GitHub Actions']
set -uo pipefail
CTX=${TENIR_TIMELINE_CONTEXT:-}
NS=${TENIR_TIMELINE_ARGO_NAMESPACE:-argocd}

watch() {
  [ -n "$CTX" ] || { echo "watch needs TENIR_TIMELINE_CONTEXT" >&2; exit 2; }
  # A watch ends when the API server closes it, every half hour or so: start
  # it again. Each start lists every Application again, and only a change of
  # what is kept is printed. A line {"watch": "start"} comes before each
  # start: what follows it for an Application is what it was then, not when it
  # changed.
  while :; do
    echo '{"watch": "start"}'
    kubectl --context "$CTX" -n "$NS" get applications.argoproj.io -o json --watch 2> /dev/null \
      | jq -c --unbuffered '{app: .metadata.name, revision: .status.sync.revision, sync: .status.sync.status,
          health: .status.health.status, phase: .status.operationState.phase,
          op: (.status.operationState.operation.sync.revision // .status.operationState.syncResult.revision),
          opStarted: .status.operationState.startedAt, opFinished: .status.operationState.finishedAt}'
    sleep 2
  done | python3 -I -u -c '
import datetime, json, sys
last = {}
for line in sys.stdin:
    seen = json.loads(line)
    at = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")
    if "watch" in seen:
        print(json.dumps(dict(at=at, **seen)), flush=True)
        continue
    if last.get(seen["app"]) == seen:
        continue
    last[seen["app"]] = seen
    print(json.dumps(dict(at=at, **seen)), flush=True)
'
}
[ "${1:-}" = watch ] && { watch; exit; }

: "${TENIR_TIMELINE_REPOSITORY:?the record repository, owner/name}"
R=$TENIR_TIMELINE_REPOSITORY
CLUSTER=${TENIR_TIMELINE_CLUSTER:-lab}
REF=${TENIR_TIMELINE_REF:-main}
FIRST=${1:-1}
LAST=${2:-999999}
[[ "$FIRST$LAST" =~ ^[0-9]+$ ]] || { echo "first and last are pull request numbers" >&2; exit 2; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "timeline: $*" >&2; exit 1; }

# The pull requests, each with its approvals. The $ of GraphQL's variables are
# not the shell's.
# shellcheck disable=SC2016
gh api graphql --paginate -F owner="${R%%/*}" -F name="${R#*/}" -f query='
query($owner: String!, $name: String!, $endCursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(first: 40, after: $endCursor, orderBy: {field: CREATED_AT, direction: ASC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number title state createdAt mergedAt closedAt headRefName headRefOid
        author { __typename login } mergeCommit { oid }
        reviews(first: 30, states: APPROVED) { nodes { author { login } submittedAt } }
      }
    }
  }
}' --jq '.data.repository.pullRequests.nodes[]' > "$tmp/prs.jsonl" || fail "reading the pull requests of $R"

# The gate's checks on each one's head, from the REST API: GraphQL does not
# name an app that the token cannot see, such as a private tenir-verify app.
jq -r --argjson a "$FIRST" --argjson b "$LAST" 'select(.number >= $a and .number <= $b) | "\(.number) \(.headRefOid)"' "$tmp/prs.jsonl" \
  | while read -r number head; do
    gh api "repos/$R/commits/$head/check-runs?check_name=tenir/verify&filter=all&per_page=100" \
      --jq ".check_runs[] | {pr: $number, app: .app.id, slug: .app.slug, conclusion, completed: .completed_at}" 2> /dev/null
  done > "$tmp/checks.jsonl"

# The changelog's entries, and the platform's components and their packs.
gh api "repos/$R/contents/changelog/$CLUSTER?ref=$REF" --jq '.[] | select(.type == "file") | .name' > "$tmp/entries.txt" 2> /dev/null || : > "$tmp/entries.txt"
mkdir "$tmp/entries"
while read -r name; do
  gh api -H "Accept: application/vnd.github.raw" "repos/$R/contents/changelog/$CLUSTER/$name?ref=$REF" > "$tmp/entries/$name" \
    || fail "reading changelog/$CLUSTER/$name at $REF"
done < "$tmp/entries.txt"
gh api -H "Accept: application/vnd.github.raw" "repos/$R/contents/platform/$CLUSTER/platform.yaml?ref=$REF" > "$tmp/platform.yaml" 2> /dev/null || : > "$tmp/platform.yaml"

# The gate's runs while these pull requests were open.
window=$(jq -rs --argjson a "$FIRST" --argjson b "$LAST" '[.[] | select(.number >= $a and .number <= $b)]
  | if length == 0 then empty else "\(map(.createdAt) | min)..\(map(.mergedAt // .closedAt // .createdAt) | max)" end' "$tmp/prs.jsonl")
[ -n "$window" ] || fail "no pull request of $R is numbered $FIRST to $LAST"
gh api --paginate "repos/$R/actions/workflows/tenir-verify.yml/runs?per_page=100&created=$window" \
  --jq '.workflow_runs[] | {id, event, created: .created_at, title: .display_title}' > "$tmp/runs.jsonl" 2> /dev/null || : > "$tmp/runs.jsonl"
jq -r .id "$tmp/runs.jsonl" | while read -r id; do
  gh api "repos/$R/actions/runs/$id/jobs" --jq ".jobs[] | select(.conclusion != \"skipped\") | {run: $id, created: .created_at, started: .started_at,
    completed: .completed_at, runner: .runner_name, steps: [.steps[] | {name, started: .started_at, completed: .completed_at}]}"
done > "$tmp/jobs.jsonl"

# Argo CD's Applications and its polling settings.
: > "$tmp/apps.json"
: > "$tmp/settings.txt"
if [ -n "$CTX" ]; then
  kubectl --context "$CTX" -n "$NS" get applications.argoproj.io -o json > "$tmp/apps.json" || fail "reading Argo CD's Applications on $CTX"
  {
    for cm in argocd-cm argocd-cmd-params-cm; do
      kubectl --context "$CTX" -n "$NS" get configmap "$cm" -o json 2> /dev/null \
        | jq -r --arg cm "$cm" '(.data // {}) | to_entries[] | select(.key | test("reconciliation|jitter|expiration|polling"; "i")) | "\($cm) \(.key)=\(.value)"'
    done
    for w in statefulset/argocd-application-controller deployment/argocd-repo-server; do
      kubectl --context "$CTX" -n "$NS" get "$w" -o json 2> /dev/null \
        | jq -r --arg w "$w" '.spec.template.spec.containers[0] | ((.env // [])[] | select(.name | test("RECONCILIATION|JITTER|EXPIRATION"))
          | "\($w) \(.name)=\(.value // ((.valueFrom.configMapKeyRef // {}) | "\(.name):\(.key)"))"), ((.args // [])[] | select(test("reconciliation|jitter|expiration")) | "\($w) \(.)")'
    done
  } > "$tmp/settings.txt"
fi

python3 -I - "$tmp" "$FIRST" "$LAST" "$R" "$CLUSTER" "$REF" "$CTX" "${TENIR_TIMELINE_WATCH:-}" "${TENIR_TIMELINE_VERIFY_APP_ID:-}" <<'EOF'
import calendar, json, os, re, sys

tmp, first, last, repo, cluster, ref, ctx, watch_file, verify_app = sys.argv[1:10]
first, last = int(first), int(last)


def at(text):
    """A time from GitHub, the record or Argo CD, as whole seconds since 1970."""
    if not text:
        return None
    m = re.match(r"(\d{4})-(\d\d)-(\d\d)T(\d\d):(\d\d):(\d\d)", text)
    return calendar.timegm(tuple(int(g) for g in m.groups())) if m else None


def clock(t):
    return "-" if t is None else "%02d:%02d:%02d" % (t // 3600 % 24, t // 60 % 60, t % 60)


def span(a, b):
    return None if a is None or b is None or b < a else b - a


def mmss(s):
    return "-" if s is None else "%d:%02d" % (s // 60, s % 60)


def table(header, rows):
    widths = [max(len(str(r[i])) for r in [header] + rows) for i in range(len(header))]
    for r in [header] + rows:
        print("  " + "  ".join(str(c).ljust(w) for c, w in zip(r, widths)).rstrip())


# The record: each entry's steps, their merge commit and their applied check.
packs = {}
component = None
for line in open(os.path.join(tmp, "platform.yaml")):
    m = re.match(r"^- name: (\S+)", line)
    if m:
        component = m.group(1)
    m = re.match(r"^  pack: (\S+)", line)
    if m and component:
        packs[component] = m.group(1)

steps = []
for name in sorted(os.listdir(os.path.join(tmp, "entries"))):
    summary, step, check = "", None, None
    for line in open(os.path.join(tmp, "entries", name)):
        m = re.match(r"^summary: (.*)$", line)
        if m:
            summary = m.group(1).strip("\"'")
        if re.match(r"^- id: ", line):
            words = summary.split()
            comp = words[1] if len(words) > 1 else name
            step = {"label": "%s: %s" % (packs.get(comp, comp), line.split(":", 1)[1].strip()),
                    "revision": None, "applied": None}
            steps.append(step)
            check = None
        if step is None:
            continue
        m = re.match(r"^  revision: (\S+)", line)
        if m:
            step["revision"] = m.group(1)
        m = re.match(r"^  - name: (\S+)", line)
        if m:
            check = {"name": m.group(1)}
        m = re.match(r"^    (result|at): \"?([^\"]+)\"?$", line.rstrip("\n"))
        if m and check is not None:
            check[m.group(1)] = m.group(2)
            if check.get("name") == "applied" and check.get("result") == "passed" and "at" in check and step["applied"] is None:
                step["applied"] = at(check["at"])
        if re.match(r"^[a-z]", line):
            step = None
by_revision = {s["revision"]: s for s in steps if s["revision"]}

# The pull requests, and the gate's checks on each one's head.
checks_of = {}
for line in open(os.path.join(tmp, "checks.jsonl")):
    c = json.loads(line)
    if verify_app and str(c["app"]) != verify_app:
        continue
    if not verify_app and c["slug"] == "github-actions":
        continue
    if c["completed"]:
        checks_of.setdefault(c["pr"], []).append((at(c["completed"]), (c["conclusion"] or "").lower()))
prs = []
for line in open(os.path.join(tmp, "prs.jsonl")):
    p = json.loads(line)
    if not first <= p["number"] <= last:
        continue
    checks = sorted(checks_of.get(p["number"], []))
    merged = at(p["mergedAt"])
    passed = [t for t, c in checks if c == "success" and (merged is None or t <= merged)]
    bot = p["author"]["__typename"] == "Bot"
    revision = (p.get("mergeCommit") or {}).get("oid")
    head = p["headRefName"]
    if revision in by_revision and p["mergedAt"]:
        kind = "step"
    elif bot and head.endswith("-done"):
        kind = "done"  # the keeper's branch that closes a change's entry
    elif bot and "/" in head:
        kind = head.split("/")[1]
    else:
        kind = "person"
    prs.append({"number": p["number"], "title": p["title"], "kind": kind, "opened": at(p["createdAt"]),
                "merged": merged, "state": p["state"], "revision": revision,
                "first": checks[0][0] if checks else None, "checks": len(checks),
                "passed": passed[-1] if passed else None,
                "approved": min([at(r["submittedAt"]) for r in p["reviews"]["nodes"]] or [None])})
prs.sort(key=lambda p: p["opened"])
titles = {}
for p in prs:
    titles.setdefault(p["title"], []).append(p["number"])

# Argo CD: each sync's start and end, from the Applications' history, and from
# the watch, when Argo CD first saw a commit and when it was synced and healthy
# there.
syncs = {}
if os.path.getsize(os.path.join(tmp, "apps.json")):
    for app in json.load(open(os.path.join(tmp, "apps.json")))["items"]:
        status = app.get("status", {})
        for h in status.get("history", []):
            syncs.setdefault(h.get("revision"), (app["metadata"]["name"], at(h.get("deployStartedAt")), at(h.get("deployedAt"))))
        op = status.get("operationState", {})
        rev = (op.get("operation", {}).get("sync", {}) or {}).get("revision")
        if rev and rev not in syncs and op.get("phase") == "Succeeded":
            syncs[rev] = (app["metadata"]["name"], at(op.get("startedAt")), at(op.get("finishedAt")))
watched = []
if watch_file:
    for line in open(watch_file):
        line = line.strip()
        if line.startswith("{"):
            w = json.loads(line)
            w["t"] = at(w["at"])
            watched.append(w)
    for w in watched:
        if w.get("op") and w.get("phase") == "Succeeded" and w["op"] not in syncs and "watch" not in w:
            syncs[w["op"]] = (w["app"], at(w.get("opStarted")), at(w.get("opFinished")))

def turned(app, test):
    """When the watch saw test turn true for app; None if it was true from the
    watch's first look, or since a restart of the watch, so that it turned
    while nobody watched."""
    before = None
    for w in watched:
        if "watch" in w:
            before = None
            continue
        if w.get("app") != app:
            continue
        now = test(w)
        if now and before is False:
            return w["t"]
        if now and before is None:
            return None
        before = now
    return None


for s in steps:
    app, began, synced = syncs.get(s["revision"], (None, None, None))
    s.update(app=app, began=began, synced=synced, seen=None, healthy=None)
    if app:
        rev = s["revision"]
        s["seen"] = turned(app, lambda w: w.get("revision") == rev)
        s["healthy"] = turned(app, lambda w: w.get("revision") == rev and w.get("sync") == "Synced" and w.get("health") == "Healthy")

print("The record %s, cluster %s: pull requests #%d to #%d, the changelog at %s." % (repo, cluster, prs[0]["number"], prs[-1]["number"], ref))
if ctx:
    print("Argo CD from the context %s%s." % (ctx, ", and the watch in " + watch_file if watch_file else ", with no watch: when Argo CD saw each commit, and when it was healthy there, are not known"))
else:
    print("No cluster: Argo CD's columns are empty.")
print("Times are UTC, spans minutes:seconds, each time cut to the second.")

print("\nThe pull requests")
table(["#", "kind", "opened", "1st check", "checks", "approved", "passed", "merged", "title"],
      [["#%d" % p["number"], p["kind"], clock(p["opened"]), clock(p["first"]), p["checks"], clock(p["approved"]),
        clock(p["passed"]), clock(p["merged"]) if p["merged"] else p["state"].lower(), p["title"][:60]] for p in prs])

rows = []
for s in steps:
    pr = next((p for p in prs if p["revision"] == s["revision"]), None)
    if pr is None:
        continue
    later = [p for p in prs if p["opened"] > (s["applied"] or pr["merged"])]
    s.update(pr=pr, next=later[0] if later else None)
    rows.append(s)
rows.sort(key=lambda s: s["pr"]["merged"])
approved = [p for p in prs if p["approved"]]
print("  %d of them have an approval: %s" % (len(approved), " ".join("#%d" % p["number"] for p in approved) or "none"))
if not rows:
    print("\nNo step of the changelog at %s was merged by these pull requests." % ref)
    sys.exit(0)

print("\nThe steps")
table(["step", "#", "opened", "checked", "merged", "seen", "began", "synced", "healthy", "applied", "next"],
      [[s["label"], "#%d" % s["pr"]["number"], clock(s["pr"]["opened"]), clock(s["pr"]["passed"]), clock(s["pr"]["merged"]),
        clock(s["seen"]), clock(s["began"]), clock(s["synced"]), clock(s["healthy"]), clock(s["applied"]),
        "#%d %s" % (s["next"]["number"], clock(s["next"]["opened"])) if s["next"] else "-"] for s in rows])

print("\nThe waits of each step")
table(["step", "opened>merged", "merged>applied", "merged>seen", "seen>began", "began>synced", "synced>healthy", "healthy>applied", "applied>next"],
      [[s["label"], mmss(span(s["pr"]["opened"], s["pr"]["merged"])), mmss(span(s["pr"]["merged"], s["applied"])),
        mmss(span(s["pr"]["merged"], s["seen"])), mmss(span(s["seen"], s["began"])), mmss(span(s["began"], s["synced"])),
        mmss(span(s["synced"], s["healthy"])), mmss(span(s["healthy"], s["applied"])),
        mmss(span(s["applied"], s["next"]["opened"] if s["next"] else None))] for s in rows])


def total(values):
    values = [v for v in values if v is not None]
    return sum(values) if values else None


def covered(values, of):
    """A sum, and how many of the pull requests it covers when it is not all of them."""
    values = list(values)
    known = [v for v in values if v is not None]
    if not known:
        return "-"
    return mmss(sum(known)) + ("" if len(known) == of else " (%d of %d pull requests)" % (len(known), of))


# A pull request that carries several steps, as a first build does, waits
# once: its merge, Argo CD's first look at its commit and its first sync, the
# last of its steps synced and healthy, and the last of their applied checks.
def wait_of(group):
    def first(key):
        known = [s[key] for s in group if s[key] is not None]
        return min(known) if known else None

    def latest(key):
        known = [s[key] for s in group if s[key] is not None]
        return max(known) if known else None

    last = max(group, key=lambda s: s["applied"] or s["pr"]["merged"])
    return {"pr": group[0]["pr"], "seen": first("seen"), "began": first("began"), "synced": latest("synced"),
            "healthy": latest("healthy"), "applied": latest("applied"), "next": last["next"]}


waits = []
for s in rows:
    if not waits or waits[-1][0]["pr"]["number"] != s["pr"]["number"]:
        waits.append([])
    waits[-1].append(s)
waits = [wait_of(group) for group in waits]


start = rows[0]["pr"]["opened"]
place = next((p for p in prs if p["kind"] == "place" and p["opened"] >= start), None)
end = place["opened"] if place else rows[-1]["applied"]
done = [p for p in prs if p["kind"] == "done" and start <= p["opened"] <= end]
after = lambda p: next((q["opened"] for q in prs if q["opened"] > p["opened"]), None)
n, m = len(rows), len(waits)
print("\nThe build, from Tenir's first platform pull request, #%d at %s, to %s: %s" % (
    rows[0]["pr"]["number"], clock(start), "the placement's, #%d at %s" % (place["number"], clock(end)) if place else "the last applied check, at " + clock(end), mmss(span(start, end))))
def prs_(k):
    return "%d pull request%s" % (k, "" if k == 1 else "s")


over = "%d steps" % n if n == m else "%d steps in %s" % (n, prs_(m))
summary = [
    ["between a merge and its steps' applied checks passing, over %s" % over, total(span(w["pr"]["merged"], w["applied"]) for w in waits)],
    ["  the merge to Argo CD seeing its commit", covered((span(w["pr"]["merged"], w["seen"]) for w in waits), m)],
    ["  Argo CD seeing it to beginning its sync", covered((span(w["seen"], w["began"]) for w in waits), m)],
    ["  the merge to Argo CD beginning its sync", covered((span(w["pr"]["merged"], w["began"]) for w in waits), m)],
    ["  Argo CD's sync, begun to ended", covered((span(w["began"], w["synced"]) for w in waits), m)],
    ["  the sync's end to synced and healthy", covered((span(w["synced"], w["healthy"]) for w in waits), m)],
    ["  synced and healthy to the keeper's applied check", covered((span(w["healthy"], w["applied"]) for w in waits), m)],
    ["inside the %s, from opened to merged" % prs_(m), total(span(w["pr"]["opened"], w["pr"]["merged"]) for w in waits)],
    ["  opened to the check that passed", covered((span(w["pr"]["opened"], w["pr"]["passed"]) for w in waits), m)],
    ["  the check that passed to the merge", covered((span(w["pr"]["passed"], w["pr"]["merged"]) for w in waits), m)],
    ["the %s that only %s a component is done, and the wait after each" % (prs_(len(done)), "says" if len(done) == 1 else "say"), total(span(p["opened"], after(p)) for p in done)],
    ["between a passed check and the next pull request", total(span(w["applied"], w["next"]["opened"] if w["next"] else None) for w in waits)],
]
table(["where", "time"], [[w, t if isinstance(t, str) else mmss(t)] for w, t in summary])

settings = open(os.path.join(tmp, "settings.txt")).read().split("\n")
if ctx:
    print("\nArgo CD's polling on %s, as its settings say%s" % (ctx, "" if any(settings) else ": nothing set, so Argo CD's defaults"))
    for line in filter(None, settings):
        print("  " + line)

runs = {}
for line in open(os.path.join(tmp, "runs.jsonl")):
    r = json.loads(line)
    runs[r["id"]] = r
jobs = [json.loads(line) for line in open(os.path.join(tmp, "jobs.jsonl"))]
if jobs:
    print("\nThe gate's runs: queued is the run's creation to its job's start, set up the job's own steps and the app's token, image the pull of Tenir's image, check the step that runs tenir verify")
    out = []
    for j in sorted(jobs, key=lambda j: j["created"] or ""):
        r = runs.get(j["run"], {})
        if not j["started"] or not j["completed"]:
            continue
        step = lambda pred: [s for s in j["steps"] if s["started"] and s["completed"] and pred(s["name"])]
        image = step(lambda n: n == "The Tenir image")
        check = step(lambda n: n.startswith("Check each"))
        setup = step(lambda n: n == "Set up job" or n.startswith("A token"))
        pr = titles.get(r.get("title"), [])
        out.append([j["run"], r.get("event", "-"), "#%d" % pr[0] if len(pr) == 1 and r.get("event") == "pull_request_target" else "-", clock(at(r.get("created"))),
                    mmss(span(at(r.get("created")), at(j["started"]))), mmss(total(span(at(s["started"]), at(s["completed"])) for s in setup)),
                    mmss(total(span(at(s["started"]), at(s["completed"])) for s in image)),
                    mmss(total(span(at(s["started"]), at(s["completed"])) for s in check)),
                    mmss(span(at(r.get("created")), at(j["completed"]))), j.get("runner") or "-"])
    table(["run", "event", "#", "created", "queued", "set up", "image", "check", "total", "runner"], out)
    one = [o for o in out if o[1] in ("pull_request_target", "workflow_dispatch")]
    if one:
        def median(col):
            vals = sorted(int(m) * 60 + int(s) for m, s in (o[col].split(":") for o in one if o[col] != "-"))
            return mmss(vals[len(vals) // 2]) if vals else "-"
        print("  the median of the %d runs for one pull request: queued %s, set up %s, image %s, check %s, total %s" % (
            len(one), median(4), median(5), median(6), median(7), median(8)))
EOF
