# Onboarding with a coding agent

This guide is for a coding agent, such as Claude Code, running on someone's computer. It takes the person's own Kubernetes cluster, reached through a context of their kubeconfig, and a registry of theirs, to a task that Tenir keeps: a task placed on the cluster whose latest proof has passed. Tenir creates no cluster and no registry: a cloud's cluster, k3s, or kind, k3d or minikube on a laptop is a context like any other.

At the end, the person has:

- Tenir on their cluster, and the platform Tenir built there;
- a private GitHub repository, the record, holding every change Tenir made, behind a gate that checks each one;
- a sample agent, `echo`, running on the cluster and kept by Tenir.

The person decides. You run the commands, show them what Tenir prints, and tell them when a step is theirs. Tenir's own steps took under 20 minutes on a Mac in testing. The rest of the time is the person's: four clicks on GitHub and two approvals.

## Rules

- Never read, print or copy a key, a token or a client secret. Onboarding keeps them in files that only the person can read, and its state names only their paths. You never need what is inside.
- Never make a registry Secret, or set the record's secret `TENIR_REGISTRY_AUTH`, yourself. Tenir reads no registry credential and writes none: when a step waits for one, it prints the `kubectl` or `gh` command that makes it from a file of the person's. Give them the command, and they run it with the credentials and the rights they choose.
- Pass `--yes` only after the person agrees, in this conversation, to what it allows: Tenir installs itself on their cluster through the context they name, and creates a private repository with its gate on GitHub.
- Pass `--approve build,placement` only after the person agrees, in this conversation, that Tenir approves two pull requests in their name: the platform's first build and the sample task's placement. They may agree to one of the two, such as `--approve build`.
- Approve nothing else for them. If a step of the build fails, Tenir asks whether to undo it, and that answer is the person's alone.
- When a command fails, do not work around it. Show the person what Tenir printed.

## Exit status

Every `tenir onboard` command ends with one of these:

| Status | Meaning | What you do |
| --- | --- | --- |
| 0 | Done. | Go on. |
| 1 | Something failed. | Show the person the error, and stop. |
| 2 | Tenir waits on the person: a click, an answer, an approval or a fix. | Tell them what Tenir says. When they say it is done, run the same command again. |
| 64 | Your command line is wrong. | Fix the command. |

## 1. See what is there

```bash
tenir onboard discover
```

`tenir whoami` lists the clusters that this computer knows. To onboard another one, name it here already, as in `tenir onboard discover --cluster prod --context <its context>`: without `--cluster`, this can read one that was onboarded before.

It changes nothing. Show the person what it found. Each finding is in one of four states:

- `found`: there, and right.
- `missing`: not there. Its line says how to fix it and who does. If the fix is the person's, such as adding a scope with `gh auth refresh`, tell them, and run `discover` again once they have.
- `choose`: a default the person may change, with the flag that changes it.
- `unknown`: Tenir could not tell.

Then show the plan: every step until the task is kept. Tenir does a step itself (`tenir`), or the person clicks through a GitHub page (`click`), or the person picks a value (`choose`).

## 2. Ask everything once, before any change

Ask the person, in one message:

- the context of the cluster Tenir is installed on (`--context`, and `--kubeconfig` when it is not in their usual kubeconfig);
- the registry path Tenir pushes the images it builds to (`--registry`), such as `registry.example.com/acme/agents`, and the Secrets of type `kubernetes.io/dockerconfigjson` they made, or will make, for it in `tenir-system`: the one that pushes there (`--push-secret`, `tenir-registry-push` unless they name another), and, if they want others, the one the keeper reads the registry with (`--read-secret`) and a pull secret for Tenir's own images (`--pull-secret`). When one is not there yet, the step `preflight` prints the commands that make it, and waits;
- whether every pack image should come from a mirror of theirs (`--mirror`). They copy the images in themselves, such as with `tenir copy-images --to <mirror>`, and the step `images` checks that each one is there. Without a mirror, each image comes from where the release pins it;
- the bucket where Agent Substrate keeps snapshots, as Agent Substrate's own settings: `--snapshot-setting storage.snapshotLocation=<location>`, such as `s3://<bucket>/`, and the other settings their store needs, `--snapshot-plugin-env` for the object-store plugin's variables, and `--snapshot-secret` for the Secret of its keys. The person makes that Secret in `ate-system` themselves, with the commands that the step `preflight` prints: never handle its keys;
- each choice, with its default: the repository's owner (`--owner`), its name (`--record`), the cluster's name in the record (`--cluster`) and the first team (`--team`);
- whether they agree to `--yes`, after you say what it creates, as the rules say;
- whether they agree to `--approve build,placement`, to one of the two, or to neither. Without it, Tenir stops at each of those pull requests, and the person approves it on GitHub.

Pass the same flags to every command below. When this computer has onboarded another cluster before, `--cluster` is one of them, always: it says which onboarding you mean.

## 3. Take the steps

```bash
tenir onboard next --json
```

It returns the next step, as `step`: what it is (`what`), who does it (`by`), the command (`command`), and why (`why`). What you do depends on who does it:

- `tenir`: run the command it gives, with the person's flags.
- `click`: run the command it gives. It prints the page's address: give it to the person, and say what they will click. It waits until they have clicked.
- `choose`: pass the person's answer with the flag the step names. Without one, the run takes the default.

When the step has `waits`, something is the person's, and `next` exits with 2. When a registry asks for a sign-in, the step `gate` waits until the person sets the record's secret `TENIR_REGISTRY_AUTH` from a read-only Docker configuration, with the `gh secret set` command it prints. For a `click`, run the command as above. Otherwise `waits.what` says what comes first: their word, their approval, or a fix listed in `waits.fixes`. Tell them, and once they have done it, run `waits.then`. If they approved on GitHub, leave `--approve` out of it.

After each step, run `tenir onboard next --json` again. Stop when `done` is true. Tenir records each step it finishes, so after a command that was stopped, `next` goes on from where it was.

The four clicks create two GitHub apps and install each one on the record: create the first app, install it, create the second, install it. The first page's address is on this computer. Tenir opens it in a browser only when it runs in a terminal, and your commands have none, so give the person the address to open in their browser.

A step can take several minutes. To tell the person where it stands, run:

```bash
tenir onboard status --json
```

## 4. When the task is kept

Tell the person what they now have, as listed at the top. In a new shell, `tenir status` shows what Tenir keeps. On a computer that knew another cluster already, a command that names none still goes to that one: the last lines of `tenir onboard` say so. Give the person those lines, and do not run `tenir use` for them unasked. Later, `tenir onboard down` takes Tenir off the cluster, after asking, and says what stays: the platform, the registry and the record. Read what it says first to the person before you pass `--yes`: it names what only Tenir can finish.
