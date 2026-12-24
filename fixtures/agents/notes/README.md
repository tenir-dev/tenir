# The notes agent

A sample agent for Tenir's tests of agents that run as services. It is a plain image that serves HTTP on port 80 and keeps notes in a directory. It has nothing of Tenir's or Agent Substrate's inside it.

A scenario uses it to check that a session keeps what it wrote: call it twice with one session, and the second call reads what the first wrote; call it from a second caller with the same session name, and that caller has a copy of its own; suspend it, and the notes are still there.

## The paths

| Request | Answer |
| --- | --- |
| `GET /healthz` | 200 once it takes requests. The ready path. 503 once the store is broken (see below). |
| `POST /notes`, the body is the note | Appends it and answers 201 with `{"n":<number>}`. The first note is 1. A note is text (UTF-8) of at most 1 MiB. At most 10,000 notes are kept: a further `POST` answers 507. A broken store answers 503. |
| `GET /notes` | Every note, in order, as a JSON list of strings. |
| `GET /notes/<n>` | `{"n":<n>,"note":"…"}`, or 404 when there is no such note. |
| `GET /whoami` | `{"id","starts","uptime_seconds","hostname"}`: `id` is made once and kept in the data directory, so it is the same across suspends and differs between two sessions; `starts` counts how many times a process has started against this directory; `uptime_seconds` is this process's; `hostname` is where it runs. |
| `GET /process` | `{"process","uid","gid","dir"}`: `process` is chosen at this process's start and kept nowhere, so two answers with the same one came from one process; `uid` and `gid` are what the process runs as; `dir` is the kept directory's `path`, its owner's `uid` and `gid`, its `mode`, and `writable`, whether the process could make a file there just now (with `error` when not). |
| `GET /slow?seconds=<n>` | Answers after `n` seconds (at most 300), with one line a second: `second 1 of 3`. For long answers and requests in flight. |
| `GET`, `POST` or `DELETE <CALL_PATH><team>/<agent>/<path>?session=<name>`, in a build with `CALL_PATH` (below) | Asks the agent `<team>/<agent>` for `<path>`, with the same method and body (a `DELETE` of `_tenir/session` ends that session), through Tenir's door at `https://agents.tenir-door.svc` (`NOTES_DOOR` replaces it, for a test), in the session `<name>`. It sends `Authorization: Bearer placeholder`, which the platform's egress gateway replaces with a token for this agent's session, and holds no credential itself: only an agent that names `reach.agents` has that rule. It follows no redirect. It answers 200 with `{"status":<the other's status>,"body":"<its answer>"}`, and 502 with `{"error"}` when the call fails before an answer. |
| anything else | 404. A method other than GET and POST, or POST on a path that only reads, is 405. |

A build with the argument `EXIT_PATH` (`docker build --build-arg EXIT_PATH=/test/exit-now …`) has one more path: a request to it ends the process at once, with exit code 3 and no answer, so that a test can make an agent's process die inside a sandbox that runs (the suite's `agent-fault-worker`). The image built without it, as above, has no such path. A build with the argument `ANSWER_503_PATH` (`--build-arg ANSWER_503_PATH=/test/answer-503`) has another: the agent answers a request to it 503 itself, with the very words Agent Substrate's router writes when an actor's process closes the connection without an answer (`upstream connect error or disconnect/reset before headers. reset reason: connection termination`), so that a test can show that an agent's own 503 of the router's shape counts for nothing (the suite's `agent-fault-worker`). The image built without it has no such path either. A build with the argument `CALL_PATH` (`--build-arg CALL_PATH=/call/`) has the path that calls another agent through the door (the suite's `agent-calls-agent`). Every caller of an agent built so acts as that agent towards each agent it may reach: the door sees that agent's session, not who asked it. The image built without it has no such path.

It needs no token and trusts no header: the door in front of it has already checked the caller. It never logs a request, and so never a request's headers.

## What it keeps, and what it loses

It keeps everything in one directory, `/data`, or the one in `NOTES_DIR`: `notes.jsonl` (one JSON string a line), `id` and `starts`. Every write is synced before the answer goes out.

- **It keeps the files in the directories it names.** They survive a suspend, a new version, a replaced worker and a Substrate upgrade.
- **It keeps nothing else.** Memory, processes and files outside those directories start fresh at every resume.
- **Files are safe as of the last save.** A save is a suspend that waits until the files are in storage. A session that is never idle is saved at least once in the period its workload names. What it wrote after its last save is lost if its worker dies without warning.

So a resume starts the binary again against the kept directory: the notes and the `id` are there, `starts` has gone up by one, and `uptime_seconds` starts from zero. It reads every note into memory at its start, so what is on disk is the whole truth.

A process killed mid-write may leave a torn last line. At its start the process drops it and cuts the file back to the last whole note. An empty directory, or one that does not exist yet, is fine.

A write or a sync that fails while it runs (a full disk) is undone: the file is cut back to the length it had before the note, the `POST` answers 500, and the next note is numbered as if it had not happened. If the file cannot be cut back, the store is broken: every `POST` answers 503 and `/healthz` stops answering 200, so that nothing is acknowledged that a restart would not read. Reads still answer.

Every start reads every note, so a resume's time grows with them: the store takes at most 10,000.

Two processes must not share one directory, and nothing locks it. Each reads the notes once, at its start, so each numbers its next note from what it saw: two processes that saw two notes both answer `3` to their next note. Their lines do not overwrite each other, because the file is opened for append, and a later start reads both.

## Why Go

An image's start counts at every resume, and under gVisor at a small CPU limit it costs more than on a laptop: a Python sample took 8.4 s to start at a quarter of a CPU on a real cluster, because its imports cost about two CPU-seconds, and the router answers 503 at 9 seconds while the resume goes on. This agent is one static Go binary built from the standard library alone, which has no imports to load.

It does nothing for `SIGTERM`: Go's default ends the process, as in most plain images. The platform's own drain hook keeps a plain image's session safe, and a sample must not hide a need for it.

The image is `scratch` and the binary, runs as user 10001, declares `EXPOSE 80`, `VOLUME /data` and a `HEALTHCHECK` (`/notes healthcheck http://localhost/healthz`, because there is no shell or curl; the command carries the ready path as an HTTP address on this machine, and asks it on `$PORT`). An inspection of the image reads the port from `EXPOSE`, the kept directory from `VOLUME` and the ready path from that address, the one form of health check whose meaning it knows, and drafts the agent's settings from them. Its root file system can be read-only.

## Running it as an agent

The workload that runs this image must list `/data` in `keep.files`. Without it the notes are written to a directory that a suspend does not keep. A kept directory must be writable by the image's user, 10001. On Agent Substrate it is: in suite run 48793786085 the actor answered on `/process` that it runs as 10001:10001 and that `/data` is owned by root (0:0) with mode 0777, writable by it, whatever owner the image gave the directory.

## Build and run

```sh
docker build -t notes-agent fixtures/agents/notes
docker run --rm --read-only -p 8080:80 -v notes-data:/data notes-agent

curl -X POST --data 'hello' localhost:8080/notes     # {"n":1}
curl localhost:8080/notes                             # ["hello"]
curl localhost:8080/whoami
```

Stop it and run it again with the same volume: the note and the `id` are still there, and `starts` is 2.

Without Docker, from this folder: `go test ./...`, then `PORT=8080 NOTES_DIR=/tmp/notes go run .`.

`/notes --port 8080` listens on 8080 whatever `PORT` says. The suite's `agent-refused` builds an image from the sample with that command to show that Tenir's trial refuses an agent that does not listen on the port Agent Substrate sends requests to.

`fixtures/agents/plain.sh` builds the image and runs it this way, and CI runs that script and `go test` (job `samples`). Nothing pushes the image.

## Start time

From the process's start to the first 200 on `/healthz`, measured on a laptop with a native build (`CGO_ENABLED=0 go build -trimpath -ldflags="-s -w"`, 6.2 MB), 20 starts on empty directories, polling every half millisecond: median 22 ms, fastest 17.5 ms, slowest 220 ms (the first, cold start). Under gVisor at a quarter of a CPU it will take longer; the cluster scenario measures that.
