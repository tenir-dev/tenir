# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# shellcheck shell=bash disable=SC2154 # the run's variables are suite/onboard.sh's
# The agent part of the onboarding test: suite/onboard.sh sources it, and with
# --agent <dir> runs it once tenir onboard has kept the sample task, before
# it takes anything down. It does what docs/guides/first-agent.md tells a
# team and its ops to do, with the commands a person types (tenir, gh,
# kubectl, and curl inside a pod), each printed before it runs and kept in
# the step's log under logs/agent/ with its output and the time it took. The
# person is gh's account, which must be in the charter's ops and in the
# team that tenir onboard made: tenir onboard writes the charter so, with the
# person as both. In twelve steps:
#
#    1 images    the test pushes the sample layouts of <dir> with crane to
#                the team's own path of the registry, and checks each digest
#    2 charter   ops let the team run agents, in a pull request in the
#                person's name, and make the pull Secret with kubectl
#    3 declare   tenir declare --agent, the card, tenir accept
#    4 approve   ops approve Tenir's pull requests for the agent platform's
#                build and the agent's placement, until it is placed
#    5 served    Tenir tries it, lets its callers in, and the door serves it
#    6 proven    a scenario proves it, and it is kept
#    7 call      pods call it through the door: 201 and 200 for a caller it
#                lists, 403 for one it does not
#    8 resume    a session left idle is suspended, and one GET resumes it,
#                timed in the pod against the agent's resumeWithin
#    9 task      the sample task caller calls it, and its run says so
#   10 version   a new image, placed beside, proven and given to new
#                sessions; an old session keeps its note
#   11 worker    with a second worker ready, the worker pod that holds a
#                session is deleted; the next call of that session answers
#                with its note, from another worker
#   12 end       tenir status of the agent and of the task: kept
#
# A step that fails keeps, beside its log, what a person would look at: the
# workloads' status, the open pull requests and the gate's verdict on each,
# and the last lines of the keeper's log. Steps 1 to 6 are a chain: once one
# fails, the rest do not run. Steps 7 to 11 each need only what they stand
# on, and step 12 always runs. Every wait has a limit, reads no faster than
# every 15 seconds, and on its limit says what it last read and what it
# waited for. Every text a wait looks for is the product's own, and the
# comment beside it names where the product makes it.
#
# Each step can be run again: one that finds its work done (its pull
# request merged, its file on main) goes on. To run a failed run again from
# a step, on the platform it kept with TENIR_ONBOARD_KEEP=1:
#
#   TENIR_ONBOARD_RUN=<the run's folder> \
#     suite/onboard.sh --reset <record> --agent <dir> --agent-from <step> WHERE
#
# with the same WHERE as the run. It resets nothing, installs nothing and
# does not run tenir onboard: it goes on from <step> in the run's own
# folder, Tenir's folder and install, and its logs go to a new folder of
# the run's. It takes nothing down at its end, whatever TENIR_ONBOARD_KEEP
# says, and prints the command that does.
#
# In the environment, optionally:
#   TENIR_ONBOARD_AGENT_REPOSITORY  where the test pushes the sample images,
#                                   the team's own path of the registry
#                                   [<registry>/team-<team>]; it must be
#                                   under the registry that the charter names,
#                                   where the gate takes an agent's image from

# The steps, in order, and what each needs to have passed before it runs.
agent_steps=(images charter declare approve served proven call resume task version worker end)
agent_titles=(
  "the sample images reach the team's path of the registry"
  "ops let the team run agents"
  "the team declares the agent and accepts its card"
  "ops approve what waits for them, until the agent is placed"
  "Tenir tries the agent, lets its callers in, and the door serves it"
  "a scenario proves the agent, and it is kept"
  "pods call the agent through the door"
  "a session is suspended, and one GET resumes it"
  "the sample task calls the agent"
  "a new version of the agent"
  "the worker that holds a session is replaced"
  "the agent and the task are kept"
)
agent_needs=("" "" "images charter" "declare" "approve" "served" "served" "call" "served" "call proven" "call" "")
# The layouts --agent names, as the workflow sample-images keeps them.
agent_layouts=(notes-1.0 notes-2.0 caller-1.0)
# The callers' namespace and accounts, as the guide names them.
agent_callers=agent-callers
# The door's address, as a caller names it (docs/guides/first-agent.md, 5).
agent_door=https://agents.tenir-door.svc
# How long Tenir promises a session takes to resume: the longest
# resumeWithin it drafts (crates/tenir-keeper/src/draft.rs, PROPOSED_RESUME).
agent_promise=8
# How often a wait reads GitHub, the keeper or the cluster.
agent_every=15

agent_dir="" agent_from=""
agent_result=() agent_time=() agent_note=()
agent_first_failure="" agent_resume_line="" agent_proof_line=""

# Whether the caller image of the layouts $1 calls another team's notes
# than the team $2: prints why, and succeeds then.
caller_team_wrong() {
  local path
  path=$(head -n 1 "$1/caller-1.0/CALL_PATH" 2>/dev/null)
  [[ ${path} == "$2/notes/"* ]] && return 1
  echo "the caller image calls ${path:-nothing}, not $2's notes: run the workflow sample-images with its input team set to $2"
}

# The step number of the step named $1, from 1, or nothing.
agent_step_number() {
  local i
  for i in "${!agent_steps[@]}"; do
    if [[ ${agent_steps[i]} == "$1" ]]; then
      echo $((i + 1))
      return 0
    fi
  done
  return 1
}

# The layouts of the folder $1, each checked: an OCI layout with a
# REFERENCE that names the image by its digest. Prints what is wrong, and
# fails then.
agent_check_layouts() {
  local name dir ref wrong=""
  for name in "${agent_layouts[@]}"; do
    dir=$1/${name}
    if [[ ! -f ${dir}/index.json || ! -f ${dir}/oci-layout ]]; then
      wrong="${wrong} ${name} is not an OCI layout there;"
      continue
    fi
    ref=$(head -n 1 "${dir}/REFERENCE" 2>/dev/null)
    [[ ${ref} =~ ^[^@[:space:]]+:[^@:/[:space:]]+@sha256:[0-9a-f]{64}$ ]] ||
      wrong="${wrong} ${name} has no REFERENCE that names its image by its digest;"
  done
  [[ -s $1/caller-1.0/CALL_PATH ]] || wrong="${wrong} caller-1.0 has no CALL_PATH;"
  [[ -z ${wrong} ]] && return 0
  wrong=${wrong# }
  echo "${wrong%;}"
  return 1
}

# Runs $2... and stops it once $1 seconds have passed, with status 124.
bounded() {
  local limit=$1 pid end
  shift
  "$@" &
  pid=$!
  end=$(($(date +%s) + limit))
  while kill -0 "${pid}" 2>/dev/null; do
    if (($(date +%s) >= end)); then
      kill -TERM "${pid}" 2>/dev/null
      sleep 2
      kill -KILL "${pid}" 2>/dev/null
      wait "${pid}" 2>/dev/null
      return 124
    fi
    sleep 1
  done
  wait "${pid}"
}

# The Python the part reads and edits files with, its first word naming
# what it does. It needs nothing beyond Python's own library: the record's
# YAML files are edited as text, in the forms Tenir writes them, and a form
# it does not know is refused with what it found.
agent_py() {
  python3 -I - "$@" <<'EOF'
import base64, calendar, json, re, sys, time

what, args = sys.argv[1], sys.argv[2:]

def die(text):
    print(text)
    sys.exit(1)

def load(path):
    try:
        return json.load(open(path))
    except (OSError, ValueError):
        return None

def epoch(text):
    """Seconds since the epoch of an RFC 3339 time in UTC, such as GitHub's
    2026-12-18T10:00:00Z or jiff's 2026-12-17T00:04:20.484012659Z; 0 for a
    text that is not one."""
    try:
        return calendar.timegm(time.strptime((text or "").strip()[:19], "%Y-%m-%dT%H:%M:%S"))
    except ValueError:
        return 0

def seconds(text):
    total, rest = 0, text.strip().strip("\"'")
    for number, unit in re.findall(r"(\d+)([smhd])", rest):
        total += int(number) * {"s": 1, "m": 60, "h": 3600, "d": 86400}[unit]
    return total

def lines_of(path):
    return open(path).read().split("\n")

def write(path, lines):
    text = "\n".join(lines)
    if not text.endswith("\n"):
        text += "\n"
    open(path, "w").write(text)

def top(lines, key):
    """The index of the top-level line `key:`, and the end of its block:
    the lines after it that are indented, or items of a list at column 0."""
    for i, line in enumerate(lines):
        if re.match(r"^%s:(\s|$)" % re.escape(key), line):
            j = i + 1
            while j < len(lines) and (lines[j].startswith(" ") or lines[j].startswith("- ")):
                j += 1
            return i, j
    return None, None

def unquote(item):
    return item.strip().strip("\"'")

def add_to_list(lines, at, end, key, item, flow_quote=True):
    """Adds `item` to the list `key` found between `at` and `end`, in its
    flow or its block form. Returns whether it changed."""
    for i in range(at, end):
        m = re.match(r"^(\s*)%s:\s*(.*)$" % re.escape(key), lines[i])
        if not m:
            continue
        indent, rest = m.group(1), m.group(2).strip()
        if rest.startswith("[") and rest.endswith("]"):
            items = [unquote(x) for x in rest[1:-1].split(",") if x.strip()]
            if item in items:
                return False
            shown = '"%s"' % item if flow_quote else item
            inner = rest[1:-1].strip()
            lines[i] = "%s%s: [%s]" % (indent, key, (inner + ", " + shown) if inner else shown)
            return True
        if rest == "":
            j, last, item_indent = i + 1, None, None
            while j < len(lines):
                n = re.match(r"^(\s*)- (.*)$", lines[j])
                if n and len(n.group(1)) >= len(indent):
                    if unquote(n.group(2)) == item:
                        return False
                    last, item_indent = j, n.group(1)
                    j += 1
                    continue
                break
            if last is None:
                die("%s: has no items under it, in a form this test edits" % key)
            lines.insert(last + 1, "%s- %s" % (item_indent, item))
            return True
        die("%s: is %r, a form this test does not edit" % (key, rest))
    return None

if what == "charter":
    # The charter that tenir onboard writes, with what an agent needs that
    # it lacks: the mayRun entry for agents, the team's callers, and the
    # registry's pullSecret (docs/guides/first-agent.md, 2). Prints the
    # pull Secret's name.
    src, out, team = args
    lines = lines_of(src)
    at, end = top(lines, "mayRun")
    if at is None:
        die("the charter has no mayRun")
    block = lines[at:end]
    if not any(re.search(r"type:\s*agent\b", l) for l in block):
        flow = re.match(r"^mayRun:\s*\[(.*)\]\s*$", lines[at])
        if flow:
            inner = flow.group(1).strip()
            entry = "{ type: agent, sandbox: gvisor }"
            lines[at] = "mayRun: [%s]" % ((inner + ", " + entry) if inner else entry)
        else:
            items = [i for i in range(at + 1, end) if re.match(r"^\s*- ", lines[i])]
            if not items:
                die("the charter's mayRun has no entries in a form this test edits")
            indent = re.match(r"^(\s*)- ", lines[items[-1]]).group(1)
            lines.insert(items[-1] + 1, "%s- { type: agent, sandbox: gvisor }" % indent)
    pull = None
    at, end = top(lines, "registry")
    if at is None:
        die("the charter names no registry, where Tenir copies an agent's image")
    flow = re.match(r"^registry:\s*\{(.*)\}\s*$", lines[at])
    if flow:
        found = re.search(r"pullSecret:\s*([A-Za-z0-9.-]+)", flow.group(1))
        if found:
            pull = found.group(1)
        else:
            pull = "tenir-registry-pull"
            lines[at] = "registry: {%s, pullSecret: %s }" % (flow.group(1).rstrip(), pull)
    elif lines[at].strip() == "registry:":
        for i in range(at + 1, end):
            found = re.match(r"^\s+pullSecret:\s*([A-Za-z0-9.-]+)", lines[i])
            if found:
                pull = found.group(1)
        if pull is None:
            if end == at + 1:
                die("the charter's registry is empty")
            indent = re.match(r"^(\s*)", lines[at + 1]).group(1)
            pull = "tenir-registry-pull"
            lines.insert(at + 1, "%spullSecret: %s" % (indent, pull))
    else:
        die("the charter's registry is %r, a form this test does not edit" % lines[at])
    at, end = top(lines, "callers")
    want = ["callers:", "  %s:" % team, "    namespaces: [agent-callers]"]
    if at is None:
        while lines and lines[-1] == "":
            lines.pop()
        lines.extend(want)
    elif re.match(r"^callers:\s*\{\s*\}\s*$", lines[at]):
        lines[at:at + 1] = want
    else:
        block = "\n".join(lines[at:end])
        if not re.search(r"^  %s:" % re.escape(team), block, re.M) or "agent-callers" not in block:
            die("the charter's callers name others than %s's agent-callers, in a form this test does not edit" % team)
    write(out, lines)
    print(pull)

elif what == "callers":
    # An agent's file with one more caller in serve.callers.
    src, out, caller = args
    lines = lines_of(src)
    at, end = top(lines, "serve")
    if at is None:
        die("the agent's file has no serve")
    if add_to_list(lines, at + 1, end, "callers", caller) is None:
        die("the agent's file has no serve.callers")
    write(out, lines)

elif what == "image":
    # A workload's file with another image, in place of the one it names,
    # whether on one line or folded over several, as Tenir writes a long one.
    src, out, image = args
    lines = lines_of(src)
    at, end = top(lines, "image")
    if at is None:
        die("the workload's file has no image")
    lines[at:end] = ["image: %s" % image]
    write(out, lines)

elif what == "image-of":
    # The image a workload's file names.
    lines = lines_of(args[0])
    at, end = top(lines, "image")
    if at is None:
        die("the workload's file has no image")
    value = lines[at].split(":", 1)[1].strip()
    if value in (">-", ">", "|-", "|", ""):
        value = "".join(l.strip() for l in lines[at + 1:end])
    print(unquote(value))

elif what == "pass":
    # A workload's file with the pass rule $3, unless it has one.
    src, out, rule = args
    lines = lines_of(src)
    if top(lines, "pass")[0] is None:
        while lines and lines[-1] == "":
            lines.pop()
        lines.append("pass: %s" % rule)
    write(out, lines)

elif what == "task-reach":
    # A task's drafted file with the agent it reaches, as the guide's "Let a
    # task or an agent call an agent" has a team add it, and a run's limit
    # when the draft has none.
    src, out, agent, within = args
    lines = lines_of(src)
    at, end = top(lines, "reach")
    if at is None:
        while lines and lines[-1] == "":
            lines.pop()
        lines += ["reach:", "  agents: [%s]" % agent]
    elif re.match(r"^reach:\s*\{\s*\}\s*$", lines[at]):
        lines[at:at + 1] = ["reach:", "  agents: [%s]" % agent]
    elif lines[at].strip() == "reach:":
        if add_to_list(lines, at + 1, end, "agents", agent, flow_quote=False) is None:
            indent = re.match(r"^(\s*)", lines[at + 1]).group(1) if end > at + 1 else "  "
            lines.insert(at + 1, "%sagents: [%s]" % (indent, agent))
    else:
        flow = re.match(r"^reach:\s*\{(.*)\}\s*$", lines[at])
        if not flow:
            die("the task's reach is %r, a form this test does not edit" % lines[at])
        if "agents:" in flow.group(1):
            die("the task's reach names agents already: %r" % lines[at])
        lines[at] = "reach: {%s, agents: [%s] }" % (flow.group(1).rstrip(), agent)
    at, end = top(lines, "run")
    if at is None:
        while lines and lines[-1] == "":
            lines.pop()
        lines += ["run:", "  finishWithin: %s" % within]
    elif not any(re.match(r"^\s+finishWithin:", l) for l in lines[at:end]) and "finishWithin" not in lines[at]:
        die("the task's run names no finishWithin, in a form this test does not edit")
    write(out, lines)

elif what == "drafted":
    # The file $2 that Tenir's card $1 drafted, as tenir accept reads it
    # (crates/tenir-githost/src/drafted.rs, Draft::read): after the card's
    # last mark, the marker that names the file, then a fenced block.
    lines = [l[:-1] if l.endswith("\r") else l for l in open(args[0]).read().split("\n")]
    marks = [i for i, l in enumerate(lines) if l.strip() == "<!-- tenir:declaration drafted -->"]
    if not marks:
        die("the card holds no draft")
    want = "<!-- tenir:drafted-file %s -->" % args[1]
    rest = lines[marks[-1] + 1:]
    for i, line in enumerate(rest):
        if line.strip() != want:
            continue
        fence = re.match(r"^(`{3,})", rest[i + 1] if i + 1 < len(rest) else "")
        if not fence:
            die("the card's file %s has no fenced block" % args[1])
        text = []
        for body in rest[i + 2:]:
            if body == fence.group(1):
                open(args[2], "w").write("".join(t + "\n" for t in text))
                sys.exit(0)
            text.append(body)
        die("the card's file %s is not closed" % args[1])
    die("the card drafts no %s" % args[1])

elif what == "whoami":
    # The starts and the host name of the notes sample's /whoami, which it
    # writes with Go's encoding/json (fixtures/agents/notes/main.go).
    try:
        found = json.loads(open(args[0]).read())
    except ValueError:
        sys.exit(1)
    print("%s\t%s" % (found.get("starts", ""), found.get("hostname", "")))

elif what == "resume-within":
    # The agent's serve.resumeWithin in seconds, or the drafted default of 8s
    # (crates/tenir-keeper/src/draft.rs, PROPOSED_RESUME).
    lines = lines_of(args[0])
    at, end = top(lines, "serve")
    found = None
    if at is not None:
        for line in lines[at + 1:end]:
            m = re.match(r"^\s+resumeWithin:\s*(\S+)", line)
            if m:
                found = seconds(m.group(1))
    print(found or 8)

elif what == "suspend-after":
    # The agent's serve.suspendAfter in seconds, or the default of 10m
    # (crates/tenir-record/src/agent.rs, SUSPEND_AFTER_DEFAULT).
    lines = lines_of(args[0])
    at, end = top(lines, "serve")
    found = None
    if at is not None:
        for line in lines[at + 1:end]:
            m = re.match(r"^\s+suspendAfter:\s*(\S+)", line)
            if m:
                found = seconds(m.group(1))
    print(found or 600)

elif what == "people":
    # Whether $3 is in the charter's ops and in the team $2.
    lines = lines_of(args[0])
    team, login = args[1], args[2].lower()
    text = "\n".join(lines)
    def named(pattern):
        m = re.search(pattern, text, re.M)
        return [unquote(x).lower() for x in m.group(1).split(",")] if m else []
    ops = named(r"^  ops:\s*\[(.*)\]")
    members = named(r"^    %s:\s*\[(.*)\]" % re.escape(team))
    print("ops %s, team %s %s" % (ops, team, members))
    sys.exit(0 if login in ops and login in members else 1)

elif what == "decode":
    # A file of GitHub's contents API, written out; prints its blob's sha.
    found = load(args[0])
    if not isinstance(found, dict) or "content" not in found:
        sys.exit(1)
    open(args[1], "wb").write(base64.b64decode(found["content"]))
    print(found.get("sha", ""))

elif what == "bot-pulls":
    # The open pull requests of Tenir's app: number, head, title.
    for p in load(args[0]) or []:
        if p.get("user", {}).get("login", "").lower() == args[1].lower():
            print("%s\t%s\t%s" % (p["number"], p["head"]["sha"], p.get("title", "")))

elif what == "pull":
    # The newest pull request of a list: number, state, merged, head sha.
    pulls = load(args[0]) or []
    if pulls:
        p = max(pulls, key=lambda p: p.get("created_at", ""))
        print("%s\t%s\t%s\t%s" % (p["number"], p["state"], "merged" if p.get("merged_at") else "-", p["head"]["sha"]))

elif what == "merged":
    # The newest of Tenir's merged pull requests opened at $3 or later
    # whose title matches $4 whole: number, when it merged, title.
    bot, since, pattern = args[1], int(args[2]), re.compile(args[3])
    found = [p for p in load(args[0]) or []
             if p.get("user", {}).get("login", "").lower() == bot.lower() and p.get("merged_at")
             and epoch(p.get("created_at")) >= since and pattern.fullmatch(p.get("title", ""))]
    if found:
        p = max(found, key=lambda p: p["merged_at"])
        print("%s\t%s\t%s" % (p["number"], epoch(p["merged_at"]), p["title"]))

elif what == "verdict":
    # The gate's verdict on a head, as `tenir onboard` reads it
    # (crates/tenir/src/cmd/onboard/pulls.rs, Verdict::of): pending,
    # passed, ops and what waits, or failed and the report's first line.
    runs = [r for r in (load(args[0]) or {}).get("check_runs", [])
            if str(r.get("app", {}).get("id")) == args[1] and r.get("name") == "tenir/verify"]
    if not runs:
        print("pending")
        sys.exit(0)
    run = runs[0]
    if run.get("status") != "completed":
        print("pending")
    elif run.get("conclusion") == "success":
        print("passed")
    else:
        output = run.get("output") or {}
        report = (output.get("summary") or "").strip()
        if report.startswith("```") and report.endswith("```"):
            report = report[3:-3]
        report = report.strip("\n") or output.get("title") or "tenir verify failed"
        lines = report.split("\n")
        refused = any(l.lstrip().startswith("refused ") or l.strip() == "errors:" for l in lines)
        waiting = [l.strip()[len("waiting "):].strip().rstrip(":") for l in lines if l.strip().startswith("waiting ")]
        if not refused and waiting and "approval from ops" in report:
            print("ops " + "; ".join(waiting))
        else:
            print("failed " + " | ".join(l.strip() for l in lines if l.strip())[:600])

elif what == "approved":
    # Whether $2 approved the head $3.
    ok = any(r.get("user", {}).get("login", "").lower() == args[1].lower()
             and r.get("commit_id") == args[2] and r.get("state") == "APPROVED"
             for r in load(args[0]) or [])
    sys.exit(0 if ok else 1)

elif what == "outside":
    # The files of a pull request outside platform/<cluster>/ and
    # changelog/<cluster>/, the only ones a change of the platform holds.
    cluster = args[1]
    print(" ".join(f["filename"] for f in load(args[0]) or []
                   if not f["filename"].startswith(("platform/%s/" % cluster, "changelog/%s/" % cluster))))

elif what == "card":
    # Tenir's latest card on a declaration, or its refusal: the last
    # comment of Tenir's app made at $3 or later that carries the mark of a
    # drafted declaration (crates/tenir-githost/src/drafted.rs, MARK) or of
    # a refused one (crates/tenir-keeper/src/declare.rs, REFUSED).
    bot, since = args[1], int(args[2])
    found = [c for c in load(args[0]) or []
             if c.get("user", {}).get("login", "").lower() == bot.lower() and epoch(c.get("created_at")) >= since]
    for c in reversed(found):
        body = c.get("body", "")
        if "<!-- tenir:declaration drafted -->" in body:
            print("drafted")
            print(body)
            sys.exit(0)
        if "<!-- tenir:declaration refused -->" in body:
            print("refused")
            print(body)
            sys.exit(0)
    sys.exit(1)

elif what == "saved-idle":
    # The newest time, as seconds since the epoch, of the session driver's
    # Saved Event for an idle suspend on the agent's ConfigMap, whose
    # message crates/tenir-sessions/src/driver.rs, saved_said, writes:
    # "saved session <actor> to storage, synchronously (Idle)".
    newest = 0
    for e in (load(args[0]) or {}).get("items", []):
        if "(Idle)" not in e.get("message", ""):
            continue
        times = [e.get("lastTimestamp"), e.get("eventTime"), e.get("firstTimestamp"),
                 (e.get("series") or {}).get("lastObservedTime"),
                 (e.get("metadata") or {}).get("creationTimestamp")]
        newest = max([newest] + [epoch(t) for t in times if t])
    print(newest)

elif what == "run-of":
    # The run $2 of `tenir runs --json`: its state, exit code and the last
    # lines it printed, as the keeper lists them (crates/tenir-keeper/src/runs.rs).
    found = load(args[0]) or {}
    for run in found.get("runs") or []:
        if run.get("job") == args[1]:
            result = run.get("result") or {}
            code = result.get("exitCode")
            print("%s\t%s" % (run.get("state", ""), "" if code is None else code))
            print(result.get("logTail", ""))
            sys.exit(0)
    sys.exit(1)

elif what == "door-seen":
    # When the door was seen to serve the agent, from its status, in the
    # keeper's words (crates/tenir-keeper/src/served.rs): "the door was seen
    # to serve it at <time>:".
    m = re.search(r"the door was seen to serve it at (\S+Z): every door pod", open(args[0]).read())
    print(epoch(m.group(1)) if m else 0)

elif what == "epoch":
    print(epoch(args[0]))

else:
    die("agent_py does not know %s" % what)
EOF
}

# --- What the part runs with ---------------------------------------------

# Where the part keeps its files, and the variables every step reads. Sets
# them from the run's state, the seed's facts and the layouts.
agent_init() {
  ad=${run}/agent
  agent_logs=${logs}/agent
  mkdir -p "${ad}" "${agent_logs}" "${ad}/crane-bin" "${ad}/crane-home" || return 1
  chmod 700 "${ad}"
  agent_out=${ad}/out
  agent_log=${agent_logs}/00-start.log
  state_file=${run}/home/onboard/${cluster}.json
  team=$(field "${state_file}" chosen.team)
  [[ -n ${team} ]] || team=growth
  verify_app=$(field "${state_file}" apps.verify.id)
  login=$(field "${run}/user.json" login)
  owner=${record%%/*}
  rid=$(basename "${run}" | tr '[:upper:]' '[:lower:]')
  agent_repo=${TENIR_ONBOARD_AGENT_REPOSITORY:-${registry}/team-${team}}
  agent_repo=${agent_repo%/}
  # The time the part first started, kept for a run again: a pull request
  # of Tenir's opened before it is not this run's.
  [[ -s ${ad}/since ]] || date -u +%s >"${ad}/since"
  since=$(cat "${ad}/since")
  agent_issuer=$(head -n 1 "${ad}/issuer" 2>/dev/null)
  digest_caller=$(sed -n '1s/.*@//p' "${agent_dir}/caller-1.0/REFERENCE")
  notes_v1=${agent_repo}/notes:1.0 notes_v2=${agent_repo}/notes:2.0 caller_image=${agent_repo}/caller:1.0
  kube=(kubectl --kubeconfig "${kubeconfig}" --context "${context}")
}

# Runs $3... within $1 seconds, as the person types it, shown as $2: printed
# first, and kept in the step's log with its output and the time it took.
# Its output is in ${agent_out} afterwards.
shown_run() {
  local limit=$1 shown=$2 began code
  shift 2
  say "the person types: ${shown}"
  began=$(date +%s)
  printf '%s $ %s\n' "$(date -u +%H:%M:%SZ)" "${shown}" >>"${agent_log}"
  bounded "${limit}" "$@" >"${agent_out}" 2>&1 </dev/null
  code=$?
  sed 's/^/  | /' "${agent_out}" | log_safe >>"${agent_log}"
  printf '  (ended with %s after %s)\n' "${code}" "$(took $(($(date +%s) - began)))" >>"${agent_log}"
  ((code != 124)) || echo "  (stopped after ${limit}s)" >>"${agent_log}"
  return "${code}"
}
p_tenir() {
  local limit=$1
  shift
  shown_run "${limit}" "tenir $*" "${person[@]}" "${run}/bin/tenir" "$@"
}
p_kubectl() {
  local limit=$1
  shift
  shown_run "${limit}" "kubectl --context ${context} $*" "${kube[@]}" "$@"
}
p_gh() {
  local limit=$1
  shift
  shown_run "${limit}" "gh $*" gh "$@"
}
# The test's own commands, not the person's: said as such.
t_run() {
  local limit=$1 shown=$2 began code
  shift 2
  say "the test runs: ${shown}"
  began=$(date +%s)
  printf '%s (the test) $ %s\n' "$(date -u +%H:%M:%SZ)" "${shown}" >>"${agent_log}"
  bounded "${limit}" "$@" >"${agent_out}" 2>&1 </dev/null
  code=$?
  sed 's/^/  | /' "${agent_out}" | log_safe >>"${agent_log}"
  printf '  (ended with %s after %s)\n' "${code}" "$(took $(($(date +%s) - began)))" >>"${agent_log}"
  return "${code}"
}
# What goes into a log, with an image named by its digest kept apart from a
# URL before it on the same line: the secret filter's rule for a password in
# a URL (crates/tenir-secrets/src/additional_rules.toml,
# url-embedded-passwords) reads "https://<host>/<path>:<tag>@sha256:…" with
# no space between as one. A space before the digest's @ breaks that, and
# changes nothing a person reads.
log_safe() { sed '/:\/\//s/@sha256:/ @sha256:/g'; }
# A note in the step's log.
note_log() { printf '%s %s\n' "$(date -u +%H:%M:%SZ)" "$*" | log_safe >>"${agent_log}"; }
# GitHub's answer to the path $1, read by the test into $2.
gh_read() { bounded 60 gh api "$1" >"$2" 2>"${ad}/gh.err"; }
# Why the step fails, said once.
no() {
  agent_why=$*
  note_log "FAIL ${agent_why}"
  return 1
}

# --- The record, as the person changes it --------------------------------

# The file $1 on main into $2. Prints its blob's sha; fails when it is not
# there.
main_file() {
  gh_read "repos/${record}/contents/$1?ref=${branch:-main}" "${ad}/contents.json" &&
    agent_py decode "${ad}/contents.json" "$2"
}

# A pull request in the person's name from the branch $1, titled $2, with
# the body $3, that sets each path $4, $6... to the file $5, $7...; once
# tenir/verify passes, merged by the person. A branch whose pull request
# merged already is done; one still open is taken up where it is.
person_change() {
  local head=$1 title=$2 body=$3 number state merged sha main_sha path file blob verdict end
  shift 3
  gh_read "repos/${record}/pulls?state=all&head=${owner}:${head}&per_page=10" "${ad}/pulls-head.json" ||
    { no "reading the pull requests of ${head}: $(tail -n 1 "${ad}/gh.err")"; return; }
  IFS=$'\t' read -r number state merged sha <<<"$(agent_py pull "${ad}/pulls-head.json")"
  if [[ ${merged} == merged ]]; then
    note_log "#${number} \"${title}\" merged already"
    agent_pr=${number}
    return 0
  fi
  if [[ ${state} != open ]]; then
    gh_read "repos/${record}/git/ref/heads/${branch:-main}" "${ad}/main.json" ||
      { no "reading main of ${record}: $(tail -n 1 "${ad}/gh.err")"; return; }
    main_sha=$(field "${ad}/main.json" object.sha)
    p_gh 60 api -X POST "repos/${record}/git/refs" -f "ref=refs/heads/${head}" -f "sha=${main_sha}" --silent ||
      note_log "the branch ${head} is there already: the change goes on it"
    while (($# >= 2)); do
      path=$1 file=$2
      shift 2
      blob=$(branch=${head} main_file "${path}" "${ad}/on-branch") || blob=""
      if [[ -n ${blob} ]] && cmp -s "${file}" "${ad}/on-branch"; then
        continue
      fi
      note_log "the person's ${path}, as it goes in:"
      sed 's/^/  > /' "${file}" | log_safe >>"${agent_log}"
      shown_run 60 "gh api -X PUT repos/${record}/contents/${path} (the file above, on ${head})" \
        gh api -X PUT "repos/${record}/contents/${path}" -f "message=${title}" -f "branch=${head}" \
        -f "content=$(base64 <"${file}" | tr -d '\n')" ${blob:+-f "sha=${blob}"} --silent ||
        { no "writing ${path} on ${head}: $(tail -n 1 "${agent_out}")"; return; }
    done
    # Of GitHub's answer, only what the test reads: no whole API answer goes
    # into a log.
    p_gh 60 api -X POST "repos/${record}/pulls" -f "title=${title}" -f "head=${head}" -f base=main -f "body=${body}" \
      --jq '"\(.number) \(.head.sha)"' ||
      { no "opening the pull request \"${title}\": $(tail -n 1 "${agent_out}")"; return; }
    read -r number sha <"${agent_out}"
    [[ ${number} =~ ^[0-9]+$ && ${sha} =~ ^[0-9a-f]{40}$ ]] ||
      { no "GitHub's answer to the pull request \"${title}\" names no number and head: $(head -c 200 "${agent_out}")"; return; }
  fi
  agent_pr=${number}
  # The gate judges it; the person is in ops and in the team, so it needs
  # nobody else (crates/tenir-charter/src/evaluate.rs, decide and met_by).
  end=$(($(date +%s) + 1200))
  while :; do
    gh_read "repos/${record}/pulls/${number}" "${ad}/pull.json" && sha=$(field "${ad}/pull.json" head.sha)
    if gh_read "repos/${record}/commits/${sha}/check-runs?check_name=tenir/verify&app_id=${verify_app}&per_page=100" "${ad}/checks.json"; then
      verdict=$(agent_py verdict "${ad}/checks.json" "${verify_app}")
    fi
    case "${verdict:-pending}" in
    passed) break ;;
    failed*) { no "the gate failed #${number} \"${title}\": ${verdict#failed }"; return; } ;;
    ops*) { no "the gate waits for ops on #${number} \"${title}\", which the person opened as ops: ${verdict#ops }"; return; } ;;
    esac
    (($(date +%s) < end)) ||
      { no "tenir/verify gave no verdict on #${number} \"${title}\" at ${sha:0:7} within 20m: it read ${verdict:-nothing}"; return; }
    sleep "${agent_every}"
  done
  note_log "tenir/verify passed #${number} at ${sha:0:7}"
  p_gh 120 pr merge "${number}" --repo "${record}" --merge --match-head-commit "${sha}" ||
    { no "merging #${number} \"${title}\": $(tail -n 1 "${agent_out}")"; return; }
}

# --- Tenir's pull requests that wait for ops -----------------------------

# Whether the title $1 is one of Tenir's that ops approve here: the agent
# platform's build and the placements of the team's agent and task, in the
# words the keeper gives them. Everything else that waits for ops stops the
# run. The components are named as platform.yaml names them: the worker
# pool is tenir-workers (crates/tenir-keeper/src/plan.rs, component_name).
approvable() {
  local t=$1 c=${cluster} w="${team}/notes" k="${team}/caller" parts="(agent-substrate|tenir-workers|door)"
  # The build of an empty platform: crates/tenir-keeper/src/build.rs, "{}: {steps} steps of {} components".
  [[ ${t} =~ ^Build\ the\ platform\ on\ ${c}:\ [0-9]+\ steps?\ of\ [0-9]+\ components?$ ]] && return 0
  # A component installed step by step, such as the door: crates/tenir-
  # keeper/src/changelog.rs ("{verb} {} {}") and lib.rs ("{}: the {} step").
  [[ ${t} =~ ^Install\ ${parts}\ [^\ ]+:\ the\ [a-z0-9-]+\ step$ ]] && return 0
  # A change of a component's settings, such as the pool's size and hook,
  # or Agent Substrate's router identities and teams: lib.rs ("Change {}'s
  # settings on {}"); and one that pauses the schedules first, then goes
  # step by step: changelog.rs ("Change {}'s settings"), lib.rs ("{}: the
  # {} step", its first step being plan::PAUSE_STEP, "pause").
  [[ ${t} =~ ^Change\ ${parts}\'s\ settings\ on\ ${c}$ ]] && return 0
  [[ ${t} =~ ^Change\ ${parts}\'s\ settings:\ the\ [a-z0-9-]+\ step$ ]] && return 0
  # Placements: crates/tenir-keeper/src/materialise.rs ("Place {workload}
  # on {cluster}", "Place {workload} again on {cluster}", beside_title).
  [[ ${t} == "Place ${w} on ${c}" || ${t} == "Place ${w} again on ${c}" ]] && return 0
  [[ ${t} == "Place ${w}'s new version beside it on ${c}" ]] && return 0
  [[ ${t} == "Place ${k} on ${c}" || ${t} == "Place ${k} again on ${c}" ]] && return 0
  return 1
}

# One look at Tenir's open pull requests: each that waits for ops and is
# approvable is approved in the person's name, once for its head; any other
# that waits for ops fails the wait, named.
approve_pass() {
  local number head title verdict outside
  gh_read "repos/${record}/pulls?state=open&per_page=100" "${ad}/open.json" || return 0
  while IFS=$'\t' read -r number head title; do
    [[ -n ${number} ]] || continue
    gh_read "repos/${record}/commits/${head}/check-runs?check_name=tenir/verify&app_id=${verify_app}&per_page=100" "${ad}/checks-${number}.json" || continue
    verdict=$(agent_py verdict "${ad}/checks-${number}.json" "${verify_app}")
    [[ ${verdict} == ops* ]] || continue
    if ! approvable "${title}"; then
      no "#${number} \"${title}\" waits for ops, and it is not one of the agent platform's build or the agent's or task's placement, which this test approves: ${verdict#ops }"
      return 1
    fi
    gh_read "repos/${record}/pulls/${number}/files?per_page=100" "${ad}/files.json" || continue
    outside=$(agent_py outside "${ad}/files.json" "${cluster}")
    if [[ -n ${outside} ]]; then
      no "#${number} \"${title}\" waits for ops, and changes files outside platform/${cluster}/ and changelog/${cluster}/: ${outside}"
      return 1
    fi
    gh_read "repos/${record}/pulls/${number}/reviews?per_page=100" "${ad}/reviews.json" || continue
    agent_py approved "${ad}/reviews.json" "${login}" "${head}" && continue
    note_log "#${number} \"${title}\" waits for ops: ${verdict#ops }"
    p_gh 60 pr review "${number}" --repo "${record}" --approve \
      --body "Approved by the onboarding test, in my name, as ops: Tenir's own change, all under platform/${cluster}/ and changelog/${cluster}/." ||
      note_log "the approval of #${number} did not go through: $(tail -n 1 "${agent_out}")"
    agent_approved="${agent_approved} #${number}"
  done < <(agent_py bot-pulls "${ad}/open.json" "${bot}")
  return 0
}

# Waits, $1 seconds at most, until the function $3 says yes, approving what
# is approvable each time it looks. $2 says what it waits for; $3 sets
# agent_last to what it read, and agent_stop to a reason to stop at once.
wait_until() {
  local limit=$1 what=$2 check=$3 end
  end=$(($(date +%s) + limit))
  agent_last="" agent_stop=""
  note_log "waiting, $(took "${limit}") at most, until ${what}"
  while :; do
    approve_pass || return 1
    "${check}" && return 0
    [[ -z ${agent_stop} ]] || { no "${agent_stop}"; return; }
    (($(date +%s) < end)) ||
      { no "after $(took "${limit}"), not yet ${what}; it last read: ${agent_last:-nothing}"; return; }
    sleep "${agent_every}"
  done
}

# The newest of Tenir's pull requests merged since the part started whose
# title matches the pattern $1 whole: number, when, title. Nothing when
# none is.
merged_pull() {
  gh_read "repos/${record}/pulls?state=closed&sort=created&direction=desc&per_page=100" "${ad}/closed.json" &&
    agent_py merged "${ad}/closed.json" "${bot}" "${2:-${since}}" "$1"
}

# `tenir status <workload>` into ${ad}/status-<name>.txt, read quietly, and
# kept as the person types it each time its first line changes. Sets
# agent_state and agent_because.
status_of() {
  local w=$1 file=${ad}/status-${1#*/}.txt first
  bounded 120 "${person[@]}" "${run}/bin/tenir" status "${w}" >"${file}.new" 2>&1 </dev/null
  first=$(head -n 1 "${file}.new")
  if [[ ${first} != "$(head -n 1 "${file}" 2>/dev/null)" ]]; then
    say "the person types: tenir status ${w}"
    say "  | $(log_safe <<<"${first}")"
    printf '%s $ tenir status %s\n' "$(date -u +%H:%M:%SZ)" "${w}" >>"${agent_log}"
    sed 's/^/  | /' "${file}.new" | log_safe >>"${agent_log}"
  fi
  mv -f "${file}.new" "${file}"
  status_split "${w}" "${file}"
}

# The state and the reason on the first line of `tenir status <workload>`,
# "<workload> is <state>: <because>" (crates/tenir/src/cmd/status.rs,
# workload), of the workload $1 in the file $2. Sets agent_state and
# agent_because, empty when the line is not that.
status_split() {
  local first
  first=$(head -n 1 "$2")
  agent_state="" agent_because=""
  [[ ${first} == "$1 is "*": "* ]] || return 0
  first=${first#"$1 is "}
  agent_state=${first%%: *}
  agent_because=${first#*: }
  [[ ${agent_state} =~ ^[a-z]+$ ]] || agent_state="" agent_because=""
}

# --- Calls through the door, from a pod ----------------------------------

# One request from the pod $1 of the callers' namespace, in the session $2:
# the method $3, the path $4 under the door and the body $5, if any, with
# the pod's projected token and the cluster's trust bundle, as
# docs/guides/first-agent.md, 5, has it. The token never leaves the pod.
# Sets call_rc, call_status, call_seconds, call_head and call_body.
door_call() {
  local pod=$1 session=$2 method=$3 path=$4 body=${5:-} script shown out
  [[ ${session} =~ ^[A-Za-z0-9._-]+$ && ${body} =~ ^[A-Za-z0-9\ ._-]*$ && ${path} =~ ^/[A-Za-z0-9/._-]+$ ]] ||
    { no "a call with a session, a body or a path this test does not send"; return; }
  script="d=\$(mktemp -d); set -- --silent --show-error --max-time 70 --cacert /run/door/ca.pem -o \"\$d/body\" -D \"\$d/head\" -w '%{http_code} %{time_total}' -X ${method} -H 'Tenir-Session: ${session}' -H \"Authorization: Bearer \$(cat /run/door/token)\""
  shown="kubectl -n ${agent_callers} exec ${pod} -- curl --cacert /run/door/ca.pem -H \"Authorization: Bearer \$(cat /run/door/token)\" -H 'Tenir-Session: ${session}' -X ${method}"
  if [[ -n ${body} ]]; then
    script="${script} -H 'Content-Type: text/plain' --data-binary '${body}'"
    shown="${shown} -H 'Content-Type: text/plain' --data-binary '${body}'"
  fi
  script="${script}; out=\$(curl \"\$@\" '${agent_door}${path}'); rc=\$?; echo \"CURL \$rc \$out\"; echo HEAD; cat \"\$d/head\" 2>/dev/null; echo BODY; cat \"\$d/body\" 2>/dev/null"
  shown="${shown} ${agent_door}${path}"
  shown_run 120 "${shown}" "${kube[@]}" -n "${agent_callers}" exec "${pod}" -c caller -- sh -c "${script}"
  out=$(head -n 1 "${agent_out}")
  if [[ ${out} != "CURL "* ]]; then
    call_rc=-1 call_status=0 call_seconds=0 call_head="" call_body=$(tail -n 3 "${agent_out}")
    return 0
  fi
  read -r _ call_rc call_status call_seconds <<<"${out}"
  call_head=$(sed -n '/^HEAD$/,/^BODY$/p' "${agent_out}" | sed '1d;$d' | tr -d '\r')
  call_body=$(sed -n '/^BODY$/,$p' "${agent_out}" | sed '1d')
  note_log "${method} ${path} from ${pod} in ${session}: ${call_status} in ${call_seconds} s"
  say "  ${method} ${path} from ${pod}: ${call_status} in ${call_seconds} s"
}

# door_call, sent again while the answer is a 503 the guide calls passing
# (a Retry-After, or Agent Substrate's "still resuming": docs/guides/
# first-agent.md, 6), or no answer at all, $1 tries at most and $2 seconds
# at most. With call_any_5xx set, any 5xx is sent again, as a session whose
# worker went may meet the router before another worker holds it. Sets
# call_tries and call_total, the sum of curl's times.
door_call_patiently() {
  local tries=$1 limit=$2 wait end
  shift 2
  call_tries=0 call_total=0
  end=$(($(date +%s) + limit))
  while :; do
    door_call "$@" || return 1
    call_tries=$((call_tries + 1))
    call_total=$(python3 -I -c 'import sys; print("%.3f" % (float(sys.argv[1]) + float(sys.argv[2])))' "${call_total}" "${call_seconds:-0}")
    if [[ ${call_status} == 503 || ${call_rc} != 0 || (-n ${call_any_5xx:-} && ${call_status} == 5??) ]]; then
      wait=$(printf '%s\n' "${call_head}" | grep -i '^retry-after:' | head -n 1 | tr -cd '0-9')
      if [[ -n ${wait} || ${call_body} == *"still resuming"* || ${call_rc} != 0 || -n ${call_any_5xx:-} ]] &&
        ((call_tries < tries && $(date +%s) < end)); then
        ((${wait:-0} >= 5)) || wait=5
        sleep "${wait}"
        continue
      fi
    fi
    return 0
  done
}

# --- The steps ------------------------------------------------------------

# 1. The test pushes each layout to the team's path with crane, with a
# Docker configuration of the run's own made from --registry-auth, which
# names no credential store, and a PATH that holds crane alone,
# and checks each digest.
agent_images() {
  local code
  agent_images_push
  code=$?
  rm -rf "${ad}/crane-docker"
  return "${code}"
}
agent_images_push() {
  local auth name ref want tagged target got
  # crane is one static binary: its PATH holds it alone, so no credential
  # helper is there to call, whatever this machine holds.
  rm -rf "${ad}/crane-bin" && mkdir -p "${ad}/crane-bin" && ln -s "$(command -v crane)" "${ad}/crane-bin/crane"
  mkdir -p "${ad}/crane-docker" && chmod 700 "${ad}/crane-docker"
  auth=$(docker_config "${registry_auth}" push)
  (umask 077 && cp "${auth}" "${ad}/crane-docker/config.json") || { no "writing crane's Docker configuration"; return; }
  local -a crane=(env -i "HOME=${ad}/crane-home" "PATH=${ad}/crane-bin" "DOCKER_CONFIG=${ad}/crane-docker" crane)
  for name in "${agent_layouts[@]}"; do
    ref=$(head -n 1 "${agent_dir}/${name}/REFERENCE")
    want=${ref#*@}
    tagged=${ref%@*}
    target=${agent_repo}/${tagged##*/}
    t_run 600 "crane push ${agent_dir}/${name} ${target}" "${crane[@]}" push "${agent_dir}/${name}" "${target}" ||
      { no "crane did not push ${name} to ${target}: $(tail -n 1 "${agent_out}")"; return; }
    t_run 60 "crane digest ${target}" "${crane[@]}" digest "${target}" ||
      { no "crane did not read ${target} back: $(tail -n 1 "${agent_out}")"; return; }
    got=$(tail -n 1 "${agent_out}")
    [[ ${got} == "${want}" ]] || { no "${target} arrived as ${got}, not ${want}"; return; }
    note_log "${target} is ${want}"
  done
  # The node architecture's own image of the second version, which step 10
  # names by its digest, as a staged image is.
  arch=$(bounded 60 "${kube[@]}" get nodes -o 'jsonpath={.items[0].status.nodeInfo.architecture}' 2>/dev/null)
  [[ ${arch} =~ ^(amd64|arm64)$ ]] || { no "the cluster's nodes say no architecture of amd64 or arm64: '${arch}'"; return; }
  t_run 60 "crane digest --platform linux/${arch} ${notes_v2}" "${crane[@]}" digest --platform "linux/${arch}" "${notes_v2}" ||
    { no "crane did not read linux/${arch} of ${notes_v2}"; return; }
  tail -n 1 "${agent_out}" >"${ad}/notes-2.0-${arch}"
  agent_note[0]="notes 1.0, notes 2.0 and caller 1.0 in ${agent_repo}, each under the digest of its layout"
}

# The pull Secret $2 in the namespace $1, made with kubectl from the
# registry's read credentials, or its push ones without them, as the person
# makes it: applied, so that a run again finds it as it left it. Nothing of
# the credentials is printed.
pull_secret_in() {
  local ns=$1 name=$2 file code
  if [[ -n "$(bounded 60 "${kube[@]}" -n "${ns}" get secret "${name}" --ignore-not-found -o name 2>/dev/null </dev/null)" ]]; then
    say "the Secret ${name} is in ${ns} already: the test leaves it as it is"
    note_log "the Secret ${name} is in ${ns} already: the test leaves it as it is"
    return 0
  fi
  file=$(docker_config "${registry_read_auth:-${registry_auth}}" read)
  say "the person types: kubectl --context ${context} create namespace ${ns}; kubectl -n ${ns} create secret generic ${name} --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<the registry's credentials>"
  note_log "\$ kubectl -n ${ns} create secret generic ${name} --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=<the registry's credentials>"
  # Written into files of the run's own, readable by this user alone, and
  # applied from there, so that no command's input is left to chance; the
  # Secret's file goes at once.
  (umask 077 && bounded 60 "${kube[@]}" create namespace "${ns}" --dry-run=client -o yaml >"${ad}/namespace.yaml" </dev/null) &&
    bounded 60 "${kube[@]}" apply -f "${ad}/namespace.yaml" >/dev/null </dev/null &&
    (umask 077 && bounded 60 "${kube[@]}" -n "${ns}" create secret generic "${name}" --type=kubernetes.io/dockerconfigjson \
      --from-file=.dockerconfigjson="${file}" --dry-run=client -o yaml >"${ad}/secret.yaml" </dev/null) &&
    bounded 60 "${kube[@]}" apply -f "${ad}/secret.yaml" >/dev/null </dev/null
  code=$?
  rm -f "${ad}/secret.yaml"
  ((code == 0)) || { no "making the Secret ${name} in ${ns} with kubectl"; return; }
  note_log "the Secret ${name} is in ${ns}"
}

# 2. Ops let the team run agents: the charter's mayRun entry, the team's
# callers and the registry's pullSecret, in a pull request in the person's
# name; and the pull Secret where the guide says, in tenir-door and the
# team's runs namespace.
agent_charter() {
  local path=charter/${cluster}.yaml
  # The issuer the cluster's service account tokens carry, kept for the
  # summary and for a failure of the door's install.
  bounded 60 "${kube[@]}" get --raw /.well-known/openid-configuration 2>/dev/null </dev/null |
    python3 -I -c 'import json, sys
try:
    print(json.load(sys.stdin).get("issuer", ""))
except ValueError:
    pass' >"${ad}/issuer"
  agent_issuer=$(head -n 1 "${ad}/issuer")
  note_log "the cluster's issuer of service account tokens: ${agent_issuer:-not said}"
  main_file "${path}" "${ad}/charter.yaml" >/dev/null || { no "reading ${path} on main"; return; }
  agent_py people "${ad}/charter.yaml" "${team}" "${login}" >"${agent_out}" ||
    { no "gh is signed in as ${login}, and the charter's people are: $(cat "${agent_out}"); the test acts as one person in ops and in ${team}"; return; }
  pull_secret=$(agent_py charter "${ad}/charter.yaml" "${ad}/charter.new" "${team}") ||
    { no "${path}: ${pull_secret}"; return; }
  echo "${pull_secret}" >"${ad}/pull-secret"
  pull_secret_in tenir-door "${pull_secret}" || return 1
  pull_secret_in "tenir-runs-${team}" "${pull_secret}" || return 1
  if cmp -s "${ad}/charter.yaml" "${ad}/charter.new"; then
    note_log "the charter on main lets ${team} run agents already"
    agent_note[1]="the charter let ${team} run agents already"
    return 0
  fi
  person_change "onboard-test/${rid}/agents" "Let ${team} run agents on ${cluster}" \
    "Ops let ${team} run agents, as the first-agent guide's section 2 says: the mayRun entry for agents, ${team}'s callers in the namespace ${agent_callers}, and the pull Secret ${pull_secret} that the door's key relay and the session driver pull Tenir's image with." \
    "${path}" "${ad}/charter.new" || return 1
  agent_note[1]="#${agent_pr}, merged"
}

# Tenir's card on the declaration #$1, made at $2 or later, into
# ${ad}/card-$3.md, waited for 20 minutes at most (the suite's CARD_WITHIN).
card_check() {
  local found
  gh_read "repos/${record}/issues/${card_pull}/comments?per_page=100" "${ad}/comments.json" || return 1
  found=$(agent_py card "${ad}/comments.json" "${bot}" "${card_since}") || {
    agent_last="no card on #${card_pull} yet"
    return 1
  }
  printf '%s\n' "${found}" | sed '1d' >"${ad}/card-${card_name}.md"
  if [[ ${found} == refused* ]]; then
    agent_stop="Tenir refused the declaration #${card_pull}: $(sed -n '2,4p' "${ad}/card-${card_name}.md" | tr '\n' ' ')"
    return 1
  fi
  return 0
}
wait_card() {
  card_pull=$1 card_since=$2 card_name=$3
  wait_until 1200 "Tenir posts its card on #${card_pull}" card_check || return 1
  note_log "Tenir's card on #${card_pull}:"
  keep_card "${card_name}"
  say "the card is on #${card_pull}: ${agent_logs}/card-${card_name}.md"
}

# Tenir's card ${ad}/card-$1.md, kept in the step's log and beside it.
keep_card() {
  sed 's/^/  > /' "${ad}/card-$1.md" | log_safe >>"${agent_log}"
  log_safe <"${ad}/card-$1.md" >"${agent_logs}/card-$1.md"
}

# The open declaration of the workload $1 (declare/<team>/<name>): its
# number, or nothing.
declaration() {
  gh_read "repos/${record}/pulls?state=open&head=${owner}:declare/${team}/$1&per_page=10" "${ad}/declared.json" &&
    agent_py pull "${ad}/declared.json" | cut -f1
}

# 3. The team declares notes, with caller-a as its caller, waits for the
# card, and accepts it.
agent_declare() {
  local number declared
  if main_file "workloads/${team}/notes/workload.yaml" "${ad}/notes.yaml" >/dev/null; then
    note_log "${team}/notes is on main: declared and accepted already"
    agent_note[2]="accepted already"
    return 0
  fi
  number=$(declaration notes)
  declared=$(date -u +%s)
  if [[ -z ${number} ]]; then
    p_tenir 300 declare "${notes_v1}" --team "${team}" --agent --caller "pod:${agent_callers}/caller-a" ||
      { no "tenir declare ended with $?: $(tail -n 1 "${agent_out}")"; return; }
    number=$(declaration notes)
    [[ -n ${number} ]] || { no "tenir declare opened no pull request from declare/${team}/notes"; return; }
  fi
  wait_card "${number}" "${since}" notes || return 1
  p_tenir 1500 accept "${team}/notes" || { no "tenir accept ${team}/notes ended with $?: $(tail -n 2 "${agent_out}" | tr '\n' ' ')"; return; }
  agent_note[2]="#${number}, its card in logs/agent/card-notes.md, accepted"
}

# 4. Ops approve Tenir's pull requests for the agent platform's build and
# the agent's placement, until the placement has merged.
placed_check() {
  local found
  found=$(merged_pull "Place ${team}/notes on ${cluster}")
  [[ -n ${found} ]] && return 0
  status_of "${team}/notes"
  agent_last="no merged \"Place ${team}/notes on ${cluster}\"; tenir status: ${agent_state} ${agent_because}"
  return 1
}
agent_approve() {
  agent_approved=""
  wait_until 10800 "Tenir's \"Place ${team}/notes on ${cluster}\" has merged" placed_check || return 1
  agent_note[3]="approved:${agent_approved:- nothing}"
}

# 5. Tenir tries the agent before it serves, lets its callers in by itself,
# and the door serves it.
served_check() {
  local let_in
  status_of "${team}/notes"
  # crates/tenir-keeper/src/serving_trial.rs, REFUSED.
  if [[ ${agent_because} == *"its trial before it serves refused the image"* ]]; then
    agent_stop="the trial refused notes: ${agent_because}"
    return 1
  fi
  # crates/tenir-keeper/src/serving_trial.rs, let_in_title.
  let_in=$(merged_pull "Let the callers of ${team}/notes in on ${cluster}")
  agent_last="${let_in:+the callers are let in; }tenir status: ${agent_state} ${agent_because}"
  # crates/tenir-keeper/src/served.rs: "the door was seen to serve it at".
  [[ -n ${let_in} && ${agent_because} == *"the door was seen to serve it at "* ]]
}
agent_served() {
  wait_until 2700 "the callers of ${team}/notes are let in and the door serves it" served_check || return 1
  agent_note[4]=$(grep -o 'the door was seen to serve it at [^ ]*' "${ad}/status-notes.txt" | head -n 1)
  agent_note[4]=${agent_note[4]%:}
}

# The scenario the guide gives (docs/guides/first-agent.md, "Prove it with
# scenarios"): a POST, a suspend, and a GET that reads what it wrote.
agent_scenario() {
  cat <<'EOF'
kind: Scenario
version: v1alpha1
goal: Keep a note, and read it back after a suspend
steps:
  - request: { method: POST, path: /notes, body: hello }
    check: { answer: { status: 201 } }
  - suspend: true
  - request: { method: GET, path: /notes }
    check: { answer: { status: 200, body: "hello" } }
EOF
}

# 6. The team gives notes a scenario and the rule 3 of 3, and Tenir proves
# it: its status says kept, with what the proof measured.
proven_check() {
  status_of "${team}/notes"
  agent_last="tenir status: ${agent_state} ${agent_because}"
  # crates/tenir-keeper/src/agent_proof.rs, FAILED.
  if [[ ${agent_because} == *"its scenarios failed at "* ]]; then
    agent_stop="notes' scenarios failed: ${agent_because}"
    return 1
  fi
  # crates/tenir-keeper/src/agent_proof.rs, PASSED, and state.rs: kept.
  [[ ${agent_state} == kept && ${agent_because} == *"its scenarios passed at "* ]]
}
agent_proven() {
  local scenario=workloads/${team}/notes/scenarios/keep-a-note/scenario.yaml proof
  if ! main_file "${scenario}" "${ad}/scenario-on-main.yaml" >/dev/null; then
    main_file "workloads/${team}/notes/workload.yaml" "${ad}/notes.yaml" >/dev/null || { no "reading notes' file on main"; return; }
    agent_py pass "${ad}/notes.yaml" "${ad}/notes.new" "3 of 3" >"${agent_out}" || { no "$(cat "${agent_out}")"; return; }
    agent_scenario >"${ad}/scenario.yaml"
    person_change "onboard-test/${rid}/notes-scenario" "${team}/notes: a scenario" \
      "${team} gives notes a scenario that keeps a note, suspends the session and reads the note back, and the rule that all three runs pass." \
      "workloads/${team}/notes/workload.yaml" "${ad}/notes.new" "${scenario}" "${ad}/scenario.yaml" || return 1
  fi
  wait_until 3600 "Tenir proves ${team}/notes and says it kept" proven_check || return 1
  proof=$(merged_pull "${team}/notes passes its scenarios on ${cluster}")
  agent_proof_line="notes' proof, #${proof%%$'\t'*}: ${agent_because#*its scenarios passed at }"
  agent_note[5]="kept, by #${proof%%$'\t'*}"
}

# 7. The callers' pods, as the guide's section 5 makes one, then calls: a
# write and a read from caller-a, which notes lists, and a refusal of
# stranger, which it does not.
agent_call() {
  local image=${caller_image}@${digest_caller} pull
  pull=$(cat "${ad}/pull-secret" 2>/dev/null)
  [[ -n ${pull} ]] || pull=tenir-registry-pull
  pull_secret_in "${agent_callers}" "${pull}" || return 1
  {
    local account
    for account in caller-a stranger; do
      cat <<EOF
---
apiVersion: v1
kind: ServiceAccount
metadata: { name: ${account}, namespace: ${agent_callers} }
---
apiVersion: v1
kind: Pod
metadata: { name: ${account}, namespace: ${agent_callers} }
spec:
  serviceAccountName: ${account}
  automountServiceAccountToken: false
  terminationGracePeriodSeconds: 1
  imagePullSecrets: [{ name: ${pull} }]
  securityContext: { runAsNonRoot: true, runAsUser: 10001, runAsGroup: 10001, seccompProfile: { type: RuntimeDefault } }
  containers:
  - name: caller
    image: ${image}
    command: [sleep, "86400"]
    securityContext: { allowPrivilegeEscalation: false, capabilities: { drop: [ALL] } }
    volumeMounts: [{ name: door, mountPath: /run/door, readOnly: true }]
  volumes:
  - name: door
    projected:
      sources:
      - serviceAccountToken: { audience: "${agent_door}", expirationSeconds: 3600, path: token }
      - clusterTrustBundle:
          signerName: servicedns.podcert.ate.dev/identity
          labelSelector: { matchLabels: { podcert.ate.dev/canarying: live } }
          path: ca.pem
EOF
    done
  } >"${ad}/callers.yaml"
  note_log "the callers' pods, as the person writes them:"
  sed 's/^/  > /' "${ad}/callers.yaml" | log_safe >>"${agent_log}"
  p_kubectl 120 apply -f "${ad}/callers.yaml" || { no "applying the callers' pods: $(tail -n 1 "${agent_out}")"; return; }
  p_kubectl 330 -n "${agent_callers}" wait --for=condition=Ready pod/caller-a pod/stranger --timeout=300s ||
    { no "the callers' pods are not ready within 5m: $(tail -n 1 "${agent_out}")"; return; }
  local base=/${team}/notes session=s1-${rid} note="a note of ${rid}"
  door_call_patiently 5 120 caller-a "${session}" POST "${base}/notes" "${note}" || return 1
  [[ ${call_status} == 201 ]] ||
    { no "caller-a's POST ${base}/notes: ${call_status}, not 201: ${call_body} (the cluster's tokens carry the issuer ${agent_issuer:-not said})"; return; }
  local wrote="POST ${call_status} in ${call_seconds} s"
  door_call_patiently 5 120 caller-a "${session}" GET "${base}/notes" || return 1
  [[ ${call_status} == 200 && ${call_body} == *"${note}"* ]] ||
    { no "caller-a's GET ${base}/notes: ${call_status}, without its note: ${call_body}"; return; }
  local read="GET ${call_status} in ${call_seconds} s"
  door_call stranger "${session}" GET "${base}/notes" || return 1
  # crates/tenir-sessions/src/ask.rs: "{caller} is not among the callers of {agent}".
  [[ ${call_status} == 403 && ${call_body} == *"is not among the callers of notes"* ]] ||
    { no "stranger's GET ${base}/notes: ${call_status}, not the 403 of a caller notes does not list: ${call_body}"; return; }
  agent_note[6]="caller-a: ${wrote}, ${read}; stranger: 403 in ${call_seconds} s"
}

# The starts that /whoami of the session $1 counts: how many times a
# process started against its directory (fixtures/agents/notes/README.md).
starts_of() {
  agent_starts="" agent_host=""
  door_call_patiently 5 120 caller-a "$1" GET "/${team}/notes/whoami" || return 1
  [[ ${call_status} == 200 ]] || { no "GET /whoami in $1: ${call_status}: ${call_body}"; return; }
  printf '%s' "${call_body}" >"${ad}/whoami.json"
  IFS=$'\t' read -r agent_starts agent_host <<<"$(agent_py whoami "${ad}/whoami.json")"
}

# 8. A session left idle for its suspendAfter is suspended by the session
# driver, without a change to the agent's file: the guide's other ways
# either change the file or are a scenario's alone. Then one GET resumes
# it, timed by curl in the pod.
idle_check() {
  local saved
  bounded 60 "${kube[@]}" -n "tenir-runs-${team}" get events --field-selector reason=Saved,involvedObject.name=notes -o json \
    >"${ad}/saved.json" 2>/dev/null || return 1
  saved=$(agent_py saved-idle "${ad}/saved.json")
  agent_last="the newest Saved event for an idle suspend of notes is at $(date -u -r "${saved:-0}" +%H:%M:%SZ 2>/dev/null || date -u -d "@${saved:-0}" +%H:%M:%SZ)"
  ((saved >= idle_from))
}
agent_resume() {
  local base=/${team}/notes session=r-${rid} note="kept across a suspend of ${rid}" before after suspend_after within
  local measured=yes kept=yes resumed=yes seen
  main_file "workloads/${team}/notes/workload.yaml" "${ad}/notes.yaml" >/dev/null || { no "reading notes' file on main"; return; }
  suspend_after=$(agent_py suspend-after "${ad}/notes.yaml")
  within=$(agent_py resume-within "${ad}/notes.yaml")
  door_call_patiently 5 120 caller-a "${session}" POST "${base}/notes" "${note}" || return 1
  [[ ${call_status} == 201 ]] || { no "caller-a's POST in ${session}: ${call_status}: ${call_body}"; return; }
  starts_of "${session}" || return 1
  before=${agent_starts}
  # The session's last request was just now; its idle suspend is due
  # suspendAfter later. An idle save of an earlier session, such as step 7's,
  # comes before that.
  idle_from=$(($(date -u +%s) + suspend_after - 5))
  note_log "notes' suspendAfter is ${suspend_after} s, its resumeWithin ${within} s; the session ${session} started ${before} times"
  if wait_until "$((suspend_after + 240))" "the session driver suspends the idle session ${session} (a Saved event for an idle suspend)" idle_check; then
    note_log "suspended: ${agent_last}"
  else
    note_log "no Saved event for an idle suspend after suspendAfter; the GET's /whoami below says whether it resumed"
    agent_why=""
  fi
  door_resume "${session}" "${base}/notes" || return 1
  seen=${resume_before# }
  # Timed as Tenir's own resume check times one (crates/tenir-keeper/src/
  # agent_proof.rs, resume_from): only on a clean line, nothing but Agent
  # Substrate's "still resuming" before the agent's answer; anything else
  # is the platform's wait, not measured.
  measured=$(resume_measured "${resume_rc}" "${resume_status}" "${seen}")
  [[ ${resume_body} == *"${note}"* ]] || kept=no
  starts_of "${session}" || return 1
  after=${agent_starts}
  [[ -n ${before} && -n ${after} && ${after} -gt ${before} ]] || resumed=no
  agent_resume_line="the resume of ${session}: ${resume_status} after ${resume_seconds} s from the first request sent to the answer, as the pod measured it, in ${resume_tries} request(s)${seen:+, after: ${seen}}; $([[ ${kept} == yes ]] && echo "with its note" || echo "without its note"); its process $([[ ${resumed} == yes ]] && echo "started again" || echo "did not start again"); $([[ ${measured} == yes ]] && echo "measured" || echo "not measured"); the agent's resumeWithin is ${within} s, and the longest Tenir drafts ${agent_promise} s"
  say "  ${agent_resume_line}"
  note_log "${agent_resume_line}"
  [[ ${resume_rc} == 0 ]] || { no "the GET that resumes ${session} gave no answer: curl ended with ${resume_rc}: ${resume_error}"; return; }
  [[ ${resume_status} == 200 ]] || { no "the GET that resumes ${session}: ${resume_status} after ${seen:-nothing else}: ${resume_body}"; return; }
  [[ ${kept} == yes ]] || { no "the note written before the suspend is not read back in ${session}: ${resume_body}"; return; }
  [[ ${resumed} == yes ]] ||
    { no "the GET did not resume a suspended session: its process started ${before:-?} times before and ${after:-?} after"; return; }
  [[ ${measured} == yes ]] ||
    { no "the resume was not measured: ${seen} came before the agent's answer, ${resume_seconds} s after the first request; the session resumed with its note"; return; }
  python3 -I -c 'import sys; sys.exit(0 if float(sys.argv[1]) <= float(sys.argv[2]) else 1)' "${resume_seconds}" "${within}" ||
    { no "the resume took ${resume_seconds} s, over the agent's resumeWithin of ${within} s"; return; }
  agent_note[7]="resumed with its note in ${resume_seconds} s, ${resume_tries} request(s), measured"
}

# Whether a resume is measured, as Tenir's own resume check says
# (crates/tenir-keeper/src/agent_proof.rs, resume_from): curl's exit $1 is
# 0, the answer $2 is the agent's 200, and what came before it, $3, is
# nothing but Agent Substrate's "still resuming". Prints yes or no.
resume_measured() {
  local kind
  [[ $1 == 0 && $2 == 200 ]] || { echo no; return 0; }
  for kind in $3; do
    [[ ${kind} == still-resuming ]] || { echo no; return 0; }
  done
  echo yes
}

# One GET of the session $1 at the path $2 that waits as a caller waits:
# sent again at once on a 503 of Agent Substrate's ("still resuming", "no
# worker has room") or any other 503 that is not the agent's, and after
# the Retry-After a 503 of the door's or the driver's asks, ten requests at
# most. It is timed inside the pod, from /proc/uptime (agent_clock names
# another file, for a test), from the first request sent to the last
# answer received, so that neither kubectl exec's start nor a wait between
# requests is left out. Sets resume_rc, resume_status, resume_seconds,
# resume_tries, resume_before (the kinds of 503 before the last answer:
# still-resuming, no-room, retry-after:<n>, other-503), resume_error
# (curl's own words) and resume_body.
door_resume() {
  local session=$1 path=$2 script first clock=${agent_clock:-/proc/uptime}
  [[ ${session} =~ ^[A-Za-z0-9._-]+$ && ${path} =~ ^/[A-Za-z0-9/._-]+$ && ${clock} =~ ^/[A-Za-z0-9/._-]+$ ]] ||
    { no "a resume this test does not send"; return; }
  # Every 503 here is not the agent's: notes answers a GET of its notes with
  # 200, or 503 only once its store broke, which /healthz would have shown.
  # The kinds are Tenir's trial's (crates/tenir-keeper/src/agent_trial/
  # table.rs, classify and next): "still resuming" and "no worker has room"
  # are sent again at once; a 503 with Retry-After after what it asks.
  script="d=\$(mktemp -d); t0=\$(cut -d' ' -f1 ${clock}); n=0; seen=''"
  script="${script}; while :; do n=\$((n+1)); code=\$(curl --silent --show-error --max-time 70 --cacert /run/door/ca.pem -o \"\$d/body\" -D \"\$d/head\" -w '%{http_code}' -H 'Tenir-Session: ${session}' -H \"Authorization: Bearer \$(cat /run/door/token)\" '${agent_door}${path}' 2>\"\$d/err\"); rc=\$?"
  script="${script}; if [ \$rc -eq 0 ] && [ \"\$code\" = 503 ] && [ \$n -lt 10 ]; then ra=\$(grep -i '^retry-after:' \"\$d/head\" | tr -cd 0-9)"
  script="${script}; if grep -qi 'still resuming' \"\$d/body\"; then seen=\"\$seen still-resuming\"; elif grep -qi 'no worker has room' \"\$d/body\"; then seen=\"\$seen no-room\"; elif [ -n \"\$ra\" ]; then seen=\"\$seen retry-after:\$ra\"; sleep \"\$ra\"; else seen=\"\$seen other-503\"; fi; continue; fi; break; done"
  script="${script}; t1=\$(cut -d' ' -f1 ${clock}); echo \"RESUME \$rc \$code \$n \$t0 \$t1\$seen\"; echo ERROR; cat \"\$d/err\" 2>/dev/null; echo BODY; cat \"\$d/body\" 2>/dev/null"
  shown_run 900 "kubectl -n ${agent_callers} exec caller-a -- sh -c '<GET ${agent_door}${path} in ${session}, sent again on 503 as a caller does, timed in the pod>'" \
    "${kube[@]}" -n "${agent_callers}" exec caller-a -c caller -- sh -c "${script}"
  first=$(head -n 1 "${agent_out}")
  [[ ${first} == "RESUME "* ]] || { no "the timed GET in ${session} gave no answer: $(tail -n 2 "${agent_out}" | tr '\n' ' ')"; return; }
  local _ t0 t1 rest
  read -r _ resume_rc resume_status resume_tries t0 t1 rest <<<"${first}"
  resume_before=${rest}
  resume_seconds=$(python3 -I -c 'import sys; print("%.2f" % (float(sys.argv[2]) - float(sys.argv[1])))' "${t0}" "${t1}")
  resume_error=$(sed -n '/^ERROR$/,/^BODY$/p' "${agent_out}" | sed '1d;$d' | tr '\n' ' ')
  resume_body=$(sed -n '/^BODY$/,$p' "${agent_out}" | sed '1d')
}

# 9. The sample task caller, named in notes' serve.callers and naming notes
# in its reach.agents (docs/guides/first-agent.md, "Let a task or an agent
# call an agent"), declared, accepted, placed and run.
again_check() {
  local placed seen
  placed=$(merged_pull "Place ${team}/notes again on ${cluster}" "${callers_merged}")
  status_of "${team}/notes"
  seen=$(agent_py door-seen "${ad}/status-notes.txt")
  agent_last="${placed:+placed again; }tenir status: ${agent_because}"
  [[ -n ${placed} ]] && ((seen >= $(cut -f2 <<<"${placed}")))
}
task_placed_check() {
  local found
  found=$(merged_pull "Place ${team}/caller on ${cluster}")
  status_of "${team}/caller"
  agent_last="${found:+placed; }tenir status: ${agent_state} ${agent_because}"
  [[ -n ${found} ]]
}
agent_task() {
  local caller=${team}/caller number declared job end run_state code lines
  agent_why=$(caller_team_wrong "${agent_dir}" "${team}") && { no "${agent_why}"; return; }
  main_file "workloads/${team}/notes/workload.yaml" "${ad}/notes.yaml" >/dev/null || { no "reading notes' file on main"; return; }
  agent_py callers "${ad}/notes.yaml" "${ad}/notes.new" "${caller}" >"${agent_out}" || { no "notes' file: $(cat "${agent_out}")"; return; }
  if ! cmp -s "${ad}/notes.yaml" "${ad}/notes.new"; then
    person_change "onboard-test/${rid}/notes-callers" "${team}/notes: let ${caller} call it" \
      "${team} lists its task caller among notes' callers, before the task names notes in its reach." \
      "workloads/${team}/notes/workload.yaml" "${ad}/notes.new" || return 1
    callers_merged=$(($(date -u +%s) - 60))
    wait_until 2700 "Tenir places ${team}/notes again and the door serves it" again_check || return 1
  fi
  if ! main_file "workloads/${team}/caller/workload.yaml" "${ad}/caller.yaml" >/dev/null; then
    number=$(declaration caller)
    declared=${since}
    if [[ -z ${number} ]]; then
      declared=$(date -u +%s)
      p_tenir 300 declare "${caller_image}" --team "${team}" || { no "tenir declare of the task ended with $?: $(tail -n 1 "${agent_out}")"; return; }
      number=$(declaration caller)
      [[ -n ${number} ]] || { no "tenir declare opened no pull request from declare/${team}/caller"; return; }
    fi
    # In the guide's order ("To change the draft, copy the drafted
    # workload.yaml from the card onto the pull request's branch, change it
    # there, and push"): the card first, then the drafted file with the
    # agent it reaches, pushed onto the declaration. tenir accept then leaves
    # that file as the person pushed it, since it is neither the draft nor
    # the file the draft was made on (crates/tenir-githost/src/drafted.rs,
    # lacks), and commits any other drafted file the head lacks.
    wait_card "${number}" "${declared}" caller || return 1
    local path=workloads/${team}/caller/workload.yaml blob
    agent_py drafted "${ad}/card-caller.md" "${path}" "${ad}/caller-drafted.yaml" >"${agent_out}" ||
      { no "Tenir's card on #${number}: $(cat "${agent_out}")"; return; }
    agent_py task-reach "${ad}/caller-drafted.yaml" "${ad}/caller-declared.new" "${team}/notes" 5m >"${agent_out}" ||
      { no "the task's drafted file: $(cat "${agent_out}")"; return; }
    blob=$(branch=declare/${team}/caller main_file "${path}" "${ad}/caller-on-branch.yaml") ||
      { no "reading the task's declaration on declare/${team}/caller"; return; }
    if cmp -s "${ad}/caller-declared.new" "${ad}/caller-on-branch.yaml"; then
      note_log "the declaration holds the drafted file with ${team}/notes in its reach already"
    else
      note_log "the person copies the drafted file from the card, names ${team}/notes in its reach.agents, and pushes it:"
      sed 's/^/  > /' "${ad}/caller-declared.new" | log_safe >>"${agent_log}"
      shown_run 60 "gh api -X PUT repos/${record}/contents/${path} (the file above, on declare/${team}/caller)" \
        gh api -X PUT "repos/${record}/contents/${path}" -f "message=${caller} reaches ${team}/notes" \
        -f "branch=declare/${team}/caller" -f "content=$(base64 <"${ad}/caller-declared.new" | tr -d '\n')" -f "sha=${blob}" --silent ||
        { no "pushing the task's reach onto its declaration: $(tail -n 1 "${agent_out}")"; return; }
    fi
    p_tenir 1500 accept "${caller}" || { no "tenir accept ${caller} ended with $?: $(tail -n 2 "${agent_out}" | tr '\n' ' ')"; return; }
  fi
  wait_until 3600 "Tenir places ${caller}" task_placed_check || return 1
  # A run of the task: tenir run, then tenir runs until it ends, its own 5
  # minutes and two more for the Job (the suite's RUN_WITHIN, JOB_MARGIN).
  end=$(($(date +%s) + 600))
  until p_tenir 120 run "${caller}"; do
    (($(date +%s) < end)) || { no "tenir run ${caller} was refused for 10m: $(tail -n 1 "${agent_out}")"; return; }
    sleep "${agent_every}"
  done
  job=$(job_of "${caller}" "${agent_out}")
  [[ -n ${job} ]] || { no "tenir run named no Job: $(tail -n 1 "${agent_out}")"; return; }
  end=$(($(date +%s) + 420))
  while :; do
    bounded 120 "${person[@]}" "${run}/bin/tenir" runs "${caller}" --json >"${ad}/runs.json" 2>/dev/null </dev/null
    if lines=$(agent_py run-of "${ad}/runs.json" "${job}"); then
      IFS=$'\t' read -r run_state code <<<"$(head -n 1 <<<"${lines}")"
      [[ ${run_state} == succeeded || ${run_state} == failed ]] && break
    fi
    (($(date +%s) < end)) || { no "the run ${job} did not end within 7m: ${run_state:-not listed}"; return; }
    sleep "${agent_every}"
  done
  p_tenir 120 runs "${caller}" || true
  note_log "the run ${job}: ${run_state}, exit ${code}; what it printed:"
  sed '1d; s/^/  > /' <<<"${lines}" >>"${agent_log}"
  # fixtures/agents/caller/agent prints "status <code>", then "body:
  # <answer>", and exits 0 only on an answer 2xx. The keeper keeps the last
  # 20 lines of the task's log, from the worker pool's log, which can lose
  # lines (crates/tenir-keeper/src/run.rs, tail): the run passes on its exit
  # code 0, and fails on a status line that is not 200.
  [[ ${run_state} == succeeded && ${code} == 0 ]] || { no "the run ${job} ${run_state}, exit ${code:-unknown}: $(sed '1d' <<<"${lines}" | tail -n 3 | tr '\n' ' ')"; return; }
  if grep -q '^status ' <<<"${lines}" && ! grep -qx 'status 200' <<<"${lines}"; then
    no "the run ${job} printed $(grep -m 1 '^status ' <<<"${lines}"), not status 200"
    return
  fi
  if grep -qx 'status 200' <<<"${lines}"; then
    agent_note[8]="the run ${job}: status 200, $(grep -m 1 '^body: ' <<<"${lines}" | cut -c1-120)"
  else
    agent_note[8]="the run ${job} exited 0, which the caller does only on an answer 2xx; its log as the keeper kept it holds no status line"
  fi
}

# The Job that `tenir run` of the workload $1 says, in the file $2:
# "{workload} runs as {job}; see it with tenir runs {workload}"
# (crates/tenir/src/cmd/run.rs).
job_of() {
  local line
  line=$(grep -m 1 -F "$1 runs as " "$2") || return 0
  line=${line#"$1 runs as "}
  printf '%s\n' "${line%%; see it with tenir runs *}"
}

# 10. A new version: the team names the second image by its digest; Tenir
# places it beside, tries and proves it, and gives it to new sessions. A
# session of the first version keeps its note, and a new session works.
version_check() {
  local switched
  # crates/tenir-keeper/src/serving_trial.rs, switch_title: "Give new
  # sessions of {workload} its new version {version} on {cluster}".
  switched=$(merged_pull "Give new sessions of ${team}/notes its new version v[0-9a-f]+ on ${cluster}" "${version_since}")
  status_of "${team}/notes"
  version_switched=${switched}
  agent_last="${switched:+switched: ${switched##*$'\t'}; }tenir status: ${agent_state} ${agent_because}"
  [[ ${agent_because} != *"its scenarios failed at "* ]] || {
    agent_stop="the new version's proof failed: ${agent_because}"
    return 1
  }
  # crates/tenir-keeper/src/serving_trial.rs, BESIDE_NOT_SERVING.
  [[ -n ${switched} && ${agent_state} == kept && ${agent_because} != *"placed beside it, serves no caller yet"* ]]
}
agent_version() {
  local base=/${team}/notes old=v-old-${rid} new=v-new-${rid} note="a note of ${rid} before the new version" image
  [[ ${agent_repo} == "${registry}/"* ]] ||
    { no "${agent_repo} is not under the charter's registry ${registry}, where the gate takes an agent's image from"; return; }
  image=${agent_repo}/notes@$(cat "${ad}/notes-2.0-"* 2>/dev/null | head -n 1)
  [[ ${image} == *@sha256:* ]] || { no "no digest of notes 2.0 for the nodes' architecture: run step images again"; return; }
  door_call_patiently 5 120 caller-a "${old}" POST "${base}/notes" "${note}" || return 1
  [[ ${call_status} == 201 ]] || { no "caller-a's POST in ${old}: ${call_status}: ${call_body}"; return; }
  main_file "workloads/${team}/notes/workload.yaml" "${ad}/notes.yaml" >/dev/null || { no "reading notes' file on main"; return; }
  [[ -s ${ad}/version-since ]] || date -u +%s >"${ad}/version-since"
  version_since=$(cat "${ad}/version-since")
  if [[ "$(agent_py image-of "${ad}/notes.yaml")" != "${image}" ]]; then
    agent_py image "${ad}/notes.yaml" "${ad}/notes.new" "${image}" >"${agent_out}" || { no "notes' file: $(cat "${agent_out}")"; return; }
    person_change "onboard-test/${rid}/notes-2.0" "${team}/notes: its version 2.0" \
      "${team} gives notes a new image, named by its digest, as the first-agent guide's section 8 says." \
      "workloads/${team}/notes/workload.yaml" "${ad}/notes.new" || return 1
  fi
  wait_until 5400 "Tenir gives new sessions of ${team}/notes its new version, and it is kept" version_check || return 1
  local beside proof
  beside=$(merged_pull "Place ${team}/notes's new version beside it on ${cluster}" "${version_since}")
  proof=$(merged_pull "${team}/notes passes its scenarios on ${cluster}" "${version_since}")
  note_log "placed beside: ${beside:-no pull request found}; proven: ${proof:-no pull request found}"
  door_call_patiently 5 120 caller-a "${old}" GET "${base}/notes" || return 1
  [[ ${call_status} == 200 && ${call_body} == *"${note}"* ]] ||
    { no "the session ${old}, of the first version, does not read its note after the switch: ${call_status} ${call_body}"; return; }
  door_call_patiently 5 120 caller-a "${new}" POST "${base}/notes" "a note of the new version" || return 1
  [[ ${call_status} == 201 ]] || { no "a new session's POST after the switch: ${call_status}: ${call_body}"; return; }
  door_call_patiently 5 120 caller-a "${new}" GET "${base}/notes" || return 1
  [[ ${call_status} == 200 && ${call_body} == *"a note of the new version"* ]] ||
    { no "a new session's GET after the switch: ${call_status}: ${call_body}"; return; }
  agent_note[9]="placed beside by #${beside%%$'\t'*}, proven by #${proof%%$'\t'*}, then: ${version_switched##*$'\t'}"
}

# 11. The worker pod that holds a session is deleted; the session is saved
# as its worker goes, and the next call of it answers with its note, from
# another worker (crates/tenir-sessions: a draining worker's sessions are
# suspended; docs/guides/first-agent.md, 7).
agent_worker() {
  local base=/${team}/notes session=w-${rid} note="a note of ${rid} before its worker goes" before after pod gone="" deleted=0 since_deleted
  local -a ready=() candidates=()
  door_call_patiently 5 120 caller-a "${session}" POST "${base}/notes" "${note}" || return 1
  [[ ${call_status} == 201 ]] || { no "caller-a's POST in ${session}: ${call_status}: ${call_body}"; return; }
  starts_of "${session}" || return 1
  before=${agent_starts}
  ready_workers || return 1
  ready=(${agent_workers[@]+"${agent_workers[@]}"})
  # As agent-fault-worker does: a second ready worker, for the session to
  # resume on.
  ((${#ready[@]} >= 2)) ||
    { no "the pool has ${#ready[@]} ready worker pod(s), ${ready[*]:-none}: deleting the session's worker leaves it nowhere to resume, so the step needs two or more"; return; }
  # The worker that holds the session is the one /whoami's host name names,
  # when it names one; the test reads no list of Agent Substrate's, whose
  # API is not one a script calls. Otherwise each ready worker goes in turn,
  # one at a time, until the session's process has started again.
  for pod in ${ready[@]+"${ready[@]}"}; do [[ ${pod} != "${agent_host}" ]] || candidates=("${pod}"); done
  if ((${#candidates[@]} == 0)); then
    candidates=(${ready[@]+"${ready[@]}"})
    note_log "/whoami's host name, ${agent_host:-none}, names no worker pod: the test cannot tell which worker holds ${session}, and deletes one ready worker at a time, calling after each, until its process has started again"
  fi
  for pod in ${candidates[@]+"${candidates[@]}"}; do
    ready_workers || return 1
    local others=0 w
    for w in ${agent_workers[@]+"${agent_workers[@]}"}; do [[ ${w} == "${pod}" ]] || others=$((others + 1)); done
    ((others >= 1)) || { no "no ready worker besides ${pod} to resume ${session} on"; return; }
    since_deleted=$(date +%s)
    p_kubectl 60 -n tenir-workers delete pod "${pod}" --wait=false || { no "deleting ${pod}: $(tail -n 1 "${agent_out}")"; return; }
    deleted=$((deleted + 1))
    call_any_5xx=1
    door_call_patiently 40 900 caller-a "${session}" GET "${base}/notes"
    local code=$?
    call_any_5xx=""
    ((code == 0)) || return 1
    [[ ${call_status} == 200 && ${call_body} == *"${note}"* ]] ||
      { no "after ${pod} went, ${session} answered ${call_status}, without its note: ${call_body}"; return; }
    local answered=$(($(date +%s) - since_deleted))
    starts_of "${session}" || return 1
    after=${agent_starts}
    if [[ -n ${before} && -n ${after} && ${after} -gt ${before} ]]; then
      gone=${pod}
      break
    fi
    note_log "${session} still runs in the process it ran in before ${pod} went: ${pod} did not hold it"
  done
  [[ -n ${gone} ]] ||
    { no "${deleted} worker pod(s) deleted, ${candidates[*]:-none}, and ${session}'s process never started again: its worker was not among them"; return; }
  agent_note[10]="${gone} held ${session} (${deleted} worker pod(s) deleted); the session answered with its note $(took "${answered}") after it went, from another worker"
}

# The worker pods that are ready and not marked for deletion. Sets
# agent_workers.
ready_workers() {
  agent_workers=()
  bounded 60 "${kube[@]}" -n tenir-workers get pods \
    -o 'jsonpath={range .items[*]}{.metadata.name}{" "}{.metadata.deletionTimestamp}{" "}{.status.conditions[?(@.type=="Ready")].status}{"\n"}{end}' \
    >"${ad}/workers.txt" 2>&1 </dev/null || { no "listing the worker pods: $(tail -n 1 "${ad}/workers.txt")"; return; }
  read -r -a agent_workers <<<"$(awk 'NF == 2 && $2 == "True" { print $1 }' "${ad}/workers.txt" | tr '\n' ' ')"
}

# 12. The agent and the task, as tenir status says them.
agent_end() {
  local bad="" task_ran=yes
  p_tenir 120 status "${team}/notes" || true
  head -n 1 "${agent_out}" | grep -q "^${team}/notes is kept: " || bad="${bad} $(head -n 1 "${agent_out}");"
  # The task is asked of only once its step passed: without it, the keeper
  # knows no such workload, and its refusal tells nothing.
  case "${agent_result[8]:-}" in
  PASS | EARLIER)
    p_tenir 120 status "${team}/caller" || true
    head -n 1 "${agent_out}" | grep -q "^${team}/caller is kept: " || bad="${bad} $(head -n 1 "${agent_out}");"
    ;;
  *) task_ran="" ;;
  esac
  if [[ -z ${task_ran} ]]; then
    { no "${bad:+not kept:${bad%;}; }the task's step, task, did not pass, so ${team}/caller is not there to be kept"; return; }
  fi
  [[ -z ${bad} ]] || { no "not kept:${bad%;}"; return; }
  agent_note[11]="${team}/notes and ${team}/caller are kept"
}

# What a person would look at once a step failed: the workloads' status,
# Tenir's open pull requests and the gate's verdict on each, the person's
# last pull request, and the last lines of the keeper's log.
agent_evidence() {
  local file=$1 number head title
  {
    echo "== tenir status ${team}/notes and ${team}/caller"
    bounded 120 "${person[@]}" "${run}/bin/tenir" status "${team}/notes" </dev/null 2>&1
    bounded 120 "${person[@]}" "${run}/bin/tenir" status "${team}/caller" </dev/null 2>&1
    echo "== the open pull requests of ${record}, and the gate's verdict"
    if gh_read "repos/${record}/pulls?state=open&per_page=100" "${ad}/open.json"; then
      python3 -I -c 'import json, sys
for p in json.load(open(sys.argv[1])):
    print("%s\t%s\t%s\t%s" % (p.get("number"), (p.get("head") or {}).get("sha", ""), (p.get("user") or {}).get("login", ""), p.get("title", "")))' "${ad}/open.json" |
        while IFS=$'\t' read -r number head user title; do
          gh_read "repos/${record}/commits/${head}/check-runs?check_name=tenir/verify&app_id=${verify_app}&per_page=100" "${ad}/ev.json"
          echo "#${number} by ${user}, \"${title}\": $(agent_py verdict "${ad}/ev.json" "${verify_app}")"
        done
    fi
    if [[ -n ${agent_pr:-} ]]; then
      echo "== #${agent_pr}"
      bounded 60 gh pr view "${agent_pr}" --repo "${record}" --json state,title,mergedAt,headRefOid,statusCheckRollup \
        --jq '"state: \(.state)", "title: \(.title)", "merged at: \(.mergedAt)", "head: \(.headRefOid)", (.statusCheckRollup[] | "check: \(.name // .context) \(.conclusion // .state)")' 2>&1
    fi
    echo "== the worker pool's pods that wait, and the nodes' room"
    bounded 60 "${kube[@]}" -n tenir-workers get pods --field-selector=status.phase=Pending -o wide 2>&1
    bounded 60 "${kube[@]}" describe nodes 2>&1 | sed -n '/^Name:/p;/^Allocatable:/,/^System Info:/p;/^Allocated resources:/,/^Events:/p'
    echo "== the keeper's last lines"
    bounded 60 "${kube[@]}" -n tenir-system logs deploy/tenir-keeper --tail=150 2>&1
  } </dev/null | log_safe >"${file}"
  say "  what a person would look at: ${file}"
}

# What a failed step adds about the platform: a pull request of Tenir's
# since the part started that says the door's install or the pool's change
# failed its checks (crates/tenir-keeper/src/lib.rs, "{}: the {} step
# failed its checks"), with the cluster's issuer for the door. Prints a
# clause, or nothing.
platform_failed() {
  local found=""
  gh_read "repos/${record}/pulls?state=all&sort=created&direction=desc&per_page=100" "${ad}/all.json" || return 0
  found=$(python3 -I - "${ad}/all.json" "${bot}" "${since}" <<'EOF'
import calendar, json, re, sys, time
pulls, bot, since = json.load(open(sys.argv[1])), sys.argv[2].lower(), int(sys.argv[3])
def epoch(t):
    try:
        return calendar.timegm(time.strptime((t or "")[:19], "%Y-%m-%dT%H:%M:%S"))
    except ValueError:
        return 0
for p in pulls:
    title = p.get("title", "")
    if (p.get("user") or {}).get("login", "").lower() != bot or epoch(p.get("created_at")) < since:
        continue
    if re.fullmatch(r"Install door \S+: the door step failed its checks", title):
        print("door\t#%s \"%s\"" % (p["number"], title))
    elif re.fullmatch(r"Change tenir-workers's settings: the pool step failed its checks", title):
        print("pool\t#%s \"%s\"" % (p["number"], title))
EOF
)
  if grep -q '^door' <<<"${found}"; then
    printf '; the door did not install, as %s says, and the cluster'"'"'s tokens carry the issuer %s' \
      "$(grep -m 1 '^door' <<<"${found}" | cut -f2)" "${agent_issuer:-it does not say}"
  fi
  if grep -q '^pool' <<<"${found}"; then
    printf '; the worker pool did not grow, as %s says: its Pending pods and the nodes'"'"' room are in the evidence' \
      "$(grep -m 1 '^pool' <<<"${found}" | cut -f2)"
  fi
}

# Whether every step that the step $1 (from 0) needs passed.
agent_needs_met() {
  local need j
  for need in ${agent_needs[$1]}; do
    for j in "${!agent_steps[@]}"; do
      if [[ ${agent_steps[j]} == "${need}" && ${agent_result[j]:-} != PASS && ${agent_result[j]:-} != EARLIER ]]; then
        echo "${need}"
        return 1
      fi
    done
  done
  return 0
}

# The agent part: each step in turn, from --agent-from's when it is given.
agent_part() {
  local i from=1 began name missing chain_broken=""
  agent_init || {
    fail "the agent part could not start: making ${run}/agent"
    return 1
  }
  [[ -z ${agent_from} ]] || from=$(agent_step_number "${agent_from}")
  say "the agent part, from step ${from}: team ${team}, the sample images in ${agent_repo}, as ${login} in ops and in ${team}"
  for i in "${!agent_steps[@]}"; do
    name=${agent_steps[i]}
    agent_time[i]=0
    if ((i + 1 < from)); then
      agent_result[i]=EARLIER
      continue
    fi
    if [[ -n ${chain_broken} && ${i} -le 5 ]]; then
      agent_result[i]="NOT RUN"
      agent_note[i]="steps 1 to 6 are a chain, and it stopped at ${chain_broken}"
      continue
    fi
    if ! missing=$(agent_needs_met "${i}"); then
      agent_result[i]="NOT RUN"
      agent_note[i]="it needs ${missing}, which did not pass"
      continue
    fi
    agent_log=${agent_logs}/$(printf '%02d' $((i + 1)))-${name}.log
    agent_why="" agent_pr=""
    say "agent step $((i + 1)), ${name}: ${agent_titles[i]}"
    began=$(date +%s)
    if "agent_${name}"; then
      agent_result[i]=PASS
      agent_time[i]=$(($(date +%s) - began))
      pass "agent step $((i + 1)), ${name}, in $(took "${agent_time[i]}"): ${agent_note[i]:-${agent_titles[i]}}"
    else
      agent_result[i]=FAIL
      agent_time[i]=$(($(date +%s) - began))
      agent_note[i]="${agent_why:-it failed}$(platform_failed)"
      fail "agent step $((i + 1)), ${name}, after $(took "${agent_time[i]}"): ${agent_note[i]}"
      [[ -n ${agent_first_failure} ]] || agent_first_failure="step $((i + 1)), ${name}: ${agent_note[i]}"
      ((i > 5)) || chain_broken=${name}
      agent_evidence "${agent_logs}/$(printf '%02d' $((i + 1)))-${name}.failed.txt"
    fi
  done
}

# The part's lines of the summary.
agent_summary() {
  local i
  echo "the agent part${agent_from:+, again from the step ${agent_from}}: the sample images in ${agent_repo:-none}"
  [[ -z ${agent_issuer:-} ]] || echo "the cluster's issuer of service account tokens: ${agent_issuer}"
  for i in "${!agent_steps[@]}"; do
    printf '  %2d %-8s %-8s %8s  %s\n' $((i + 1)) "${agent_steps[i]}" "${agent_result[i]:-NOT RUN}" \
      "$(took "${agent_time[i]:-0}")" "${agent_note[i]:-}"
  done
  [[ -z ${agent_proof_line} ]] || echo "  ${agent_proof_line}"
  [[ -z ${agent_resume_line} ]] || echo "  ${agent_resume_line}"
}
