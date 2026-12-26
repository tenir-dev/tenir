# Tenir's console

The console is a set of pages where everyone who can read your record repository sees what Tenir keeps on the cluster: first what waits for them, then every workload, the platform, the decisions and the changelog. They can ask Tenir a question in their own words, start a run of an accepted workload, and have Tenir prepare a change as a pull request. Where the charter allows it, they also answer, accept and approve there, in their own name on GitHub.

Nothing of it is hosted. The console is a mode of the Tenir binary that runs in your cluster next to the keeper, and only when the charter asks for it. It reads the keeper when a page is opened and keeps no copy of what it shows. You decide how people reach it: through your own ingress, or through a port-forward.

## What it takes

- Tenir running on the cluster, with its record repository, as the [quickstart](../quickstart.md) sets it up.
- Your team's own `tenir` GitHub App, which [`tenir login`](../reference/cli.md#tenir-login) already uses, installed on the record repository, and the right to change its settings.
- For questions, a model key in the Secret `tenir-agent-model`, as [Tenir in Slack](slack.md#2-put-the-tokens-and-the-model-key-into-the-cluster) describes. Without it, the pages work and the ask box says that no model is set up.

> **What has run.** The console reads the keeper inside the cluster, and that keeper, as `tenir install` deploys it, has built a platform and kept a task, which is where the [quickstart](../quickstart.md) leaves you. Tenir's own suite runs the console, its sign-in and its questions against a keeper in the suite's own process, with stand-ins of GitHub and of the model.

## 1. Choose the address

People open the console at one address, and GitHub sends them back there once they have signed in. It is either:

- **HTTPS through your ingress,** such as `https://tenir.example.com`, with a certificate of yours. The `tenir` pack renders the Service `tenir-console` on port 8070 in `tenir-system`, and no Ingress: point yours at that Service.
- **This machine's own address, for a port-forward,** such as `http://127.0.0.1:8070`. Whoever may port-forward into `tenir-system` opens it on their own machine:

  ```bash
  kubectl --context <context> -n tenir-system port-forward svc/tenir-console 8070
  ```

The address is an origin alone, with no path.

## 2. Add the callback address and a client secret to the `tenir` app

In the app's settings on GitHub, under **General**:

1. In **Callback URL**, add the address followed by `/github/callback`, such as `https://tenir.example.com/github/callback`. Keep **Enable Device Flow** as it is: the CLI and Slack use it.
2. Turn off wildcard matching for that callback address, unless you need it. An app that had a single callback address before August 2026 has it on.
3. Under **Client secrets**, generate a new client secret, and copy it.

Put the client secret into the cluster, from a file of its own so that it stays out of your shell's history, and the app's client ID into the app's Secret if it is not there yet:

```bash
kubectl --context <context> -n tenir-system create secret generic tenir-console \
  --from-file=client-secret=./client-secret
kubectl --context <context> -n tenir-system patch secret tenir-github-app \
  --type merge -p '{"stringData":{"client-id":"<the app client ID>"}}'
```

Delete the file afterwards. Only the console mounts the client secret.

## 3. Name the console in the charter

Ops add a `console` entry to the charter:

```yaml
console:
  address: https://tenir.example.com
```

Once the change is merged, Tenir renders the console's Deployment, its Service and its network rule, and the Job `tenir-chat-tokens` makes the tokens by which the console, the keeper and the agent know each other. The console's account has no rights on the cluster and mounts no token.

## What people do there

- **Sign in with GitHub,** through your `tenir` app. Only a person who can read the record repository gets a session; anyone else is told so, with the repository's name. A session lasts eight hours, or until the console restarts.
- **Look.** Home starts with what waits for the reader, in the words Slack uses for the same matter, then every workload by team, the reader's teams first. Each workload has a page with its card, its runs as a chart and a table, its proof and what Tenir is changing about it; a run's log is read from the cluster when someone opens it. A model never runs, so its page has what its callers got in the last hour, where and how it is called, and its versions with their share of the calls, their copies and their GPUs. Home and the Platform page say what Tenir does now, and count what is open beside it: decisions, approvals, unmet workloads and changes that someone closed. The Platform page, the decisions, the changelog and a search cover the rest. The header says when the keeper last looked at the cluster, and when the keeper does not answer, the page says since when.
- **Ask.** The ask box is on every page. The same agent as in Slack answers, with tools that only read, and says where its facts come from.
- **Ask for things.** Anyone signed in may start a run of an accepted workload and have Tenir prepare a new version or a retirement, as its own pull request that the gate judges and a person the charter names approves on GitHub. The page follows the pull request.

What needs a person's own name, such as declaring a workload, answering a decision, approving a change or holding Tenir, the console does not do by default. It names the command or the place on GitHub instead.

## Acting in a person's own name

Ops can let people act in the console in their own name:

```yaml
console:
  address: https://tenir.example.com
  actForPeople: true
```

Then the console keeps a person's GitHub sign-in in its memory for as long as their session lasts, and what they ask for is done as them, as the CLI would do it: their own pull request at their private address, their own review. The charter is asked first, so an action it does not name them for opens nothing. Answering a decision, holding Tenir and retiring a workload ask once more before they open anything.

What they ask for counts once its pull request is merged, and the page says first what is so until then, such as "Tenir is not held on lab until #42 is merged." An answer, a hold, a release and a pin the console merges in their name, if the gate passes them within three minutes; after that, and for a new version or a retirement, they merge it on GitHub themselves. A declaration they accept once Tenir has drafted it.

Without `actForPeople`, the console forgets a person's GitHub token as soon as it has checked who they are. Turning the switch off makes the console forget every sign-in it holds within twenty seconds.

## What it guards, and what it does not

The console is the one part of Tenir that people reach from outside the cluster, so its sign-in is its only door:

- Every page but the sign-in needs a session, and every form carries its session's token. The session's cookie is sent only with the console's own requests.
- The pages load nothing from another host, no other site can frame them, and search engines are told to stay away. Text from the cluster, the record or a model is shown as text.
- Failed sign-ins are limited.

It does not make everyone see less: whoever can read the record sees every team's workloads, as the record itself shows them. With `actForPeople` on, whoever takes a person's session acts as them on GitHub until the session ends. The [security model](../security-model.md#the-console) says what the console holds and what a break-in there would give.

## Turning it off

Remove the `console` entry from the charter. Once the change merges, Tenir renders its own objects without the console, and Argo CD removes the console's Deployment, Service and network rule. Runs, Slack and the CLI go on without it.

The Secrets stay until you delete them, and while `tenir-console-keeper` is there the keeper still knows the console's token:

```bash
kubectl --context <context> -n tenir-system delete secret tenir-console tenir-console-keeper tenir-console-agent
```

Remove the callback address and the client secret from the `tenir` app's settings too.
