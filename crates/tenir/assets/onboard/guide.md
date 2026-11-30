# Onboarding with a coding agent

This guide is for a coding agent, such as Claude Code, that runs on someone's computer. It takes that computer to a task that Tenir keeps. At the end:

- a kind cluster runs on the computer, with Tenir and the platform that Tenir builds there;
- a private repository on GitHub, the record, holds every change Tenir made, behind a gate that checks each one;
- a sample agent, `echo`, runs on the cluster, and Tenir keeps it.

The person decides. You run the commands, show them what Tenir prints, and tell them when a step is theirs. The whole run takes over an hour, most of it the platform's build.

## Rules

- Never read, print or copy a key, a token or a client secret. Onboarding keeps them in files that only the person can read, and its state names their paths. You never need what is inside them.
- Pass `--yes` only when the person has agreed, in this conversation, to what it allows: Tenir creates a kind cluster and a registry on this computer, and a private repository with its gate on GitHub.
- Pass `--approve build,placement` only when the person has agreed, in this conversation, that Tenir approves two pull requests in their name: the platform's first build, and the sample task's placement. They may agree to one of the two, as `--approve build`.
- Approve nothing else for them. When a step of the build fails, Tenir asks whether to undo it, and that answer is the person's alone. Show them what Tenir printed.
- Do not work around a command that fails. Show the person what Tenir printed.

## Exit status

Every `tenir onboard` command exits with one of these:

| Status | Meaning | What you do |
| --- | --- | --- |
| 0 | Done. | Go on. |
| 1 | Something failed. | Show the person the error, and stop. |
| 2 | It waits on the person: a click, an answer, an approval or a fix of theirs. | Tell them what Tenir says. Once they say it is done, run the same command again. |
| 64 | The command line is wrong. | Fix your command. |

## 1. Read what is there

```bash
tenir onboard discover
```

It changes nothing. Show the person what it found. Each finding is one of these:

- `found`: there, and right.
- `missing`: not there. Its line says how to fix it, and who does. A fix of the person's, such as starting Docker or adding a scope with `gh auth refresh`, is theirs to run. Tell them, and run `discover` again once they have.
- `choose`: a default that the person may change, with the flag that changes it.
- `unknown`: it could not tell.

Then show the plan: the steps to the task kept. Each step is done by `tenir`, is a `click` of the person's on a GitHub page, or is a `choose`.

## 2. Ask once, before any change

Ask the person for:

- the choices, each with its default: the repository's owner (`--owner`), its name (`--repository`), the cluster's name (`--cluster`) and the first team (`--team`);
- their agreement to `--yes`, saying what it creates, as the rules say;
- their agreement to `--approve build,placement`, to one of the two, or to neither. Without it, Tenir stops at each of those pull requests, and the person approves it on GitHub.

Pass the same flags on every command below.

## 3. Take the steps

```bash
tenir onboard next --json
```

It gives the next step: what it is, who does it, the command or the address, and why.

- `tenir`: run the command it gives, with the person's flags.
- `click`: give the person the address, and say what they will click. Wait until they say it is done.
- `choose`: ask the person, and pass their answer as the flag it names.

Then run `tenir onboard next --json` again. Stop when it says that onboarding is done. Onboarding keeps each step it finishes, so after a command that was stopped, `next` goes on from there.

The four clicks make two GitHub apps and install them on the record: create the first app, install it, create the second, install it. Tenir prints the address of the first page, on this computer. When you run it, it does not open a browser itself: give the person the address to open in theirs.

A step can run for a long time. To tell the person where it stands, run:

```bash
tenir onboard status --json
```

## 4. When the task is kept

Tell the person what they have, as listed at the top. In a new shell, `tenir status` shows what Tenir keeps. Later, `tenir onboard down` takes the cluster down; it asks first.
