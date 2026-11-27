# Tenir in Slack

Tenir can live in your team's Slack channels. Everyone there can mention it and talk with it: it looks around the cluster and answers, starts a run when asked, and prepares a change as a pull request. It also speaks first when a workload breaks its promise or a decision needs someone, keeps that message true, and says in its thread when the matter ends.

Nothing of it is hosted. Your team creates its own Slack app from a manifest that Tenir ships, and the app's tokens stay in your cluster. Tenir opens a socket to Slack from inside the cluster, so nothing in the cluster becomes reachable from outside.

## What it takes

- Tenir running on the cluster, with its record repository, as the [quickstart](../quickstart.md) sets it up.
- A Slack workspace where you may create apps.
- A model key. Tenir answers with Claude Haiku 5.5 through Anthropic's API by default; any endpoint that speaks OpenAI's chat completions also works.

## 1. Create the Slack app

Print the manifest:

```bash
tenir slack manifest > tenir-slack-manifest.yaml
```

At [api.slack.com/apps](https://api.slack.com/apps), choose **Create New App**, then **From a manifest**, pick your workspace, paste the file, and create the app. Then:

1. Under **Basic Information**, in **App-Level Tokens**, generate a token with the scope `connections:write`. It starts with `xapp-`.
2. Under **Install App**, install the app to your workspace. Under **OAuth & Permissions**, copy the **Bot User OAuth Token**. It starts with `xoxb-`.
3. Under **Basic Information**, in **Display Information**, set the app's icon. The logo in Tenir's brand files is meant for it.

The app asks for four permissions: to be told when someone mentions it, to post and change its own messages where it was added, and to read the thread it was mentioned in, in a public or a private channel. It is sent only the messages that mention it.

## 2. Put the tokens and the model key into the cluster

Keep each token in a file of its own, so that it stays out of your shell's history, then:

```bash
kubectl --context <context> -n tenir-system create secret generic tenir-slack \
  --from-file=bot-token=./bot-token --from-file=app-token=./app-token
kubectl --context <context> -n tenir-system create secret generic tenir-agent-model \
  --from-file=key=./model-key --from-literal=model=claude-haiku-5-5 --from-literal=provider=anthropic
```

Delete the files afterwards. For another endpoint, set `provider` to `openai`, and add its address as `url`.

## 3. Name the channels in the charter

Ops add a `slack` entry to the charter, with the channels Tenir lives in. A channel's id is at the bottom of its details in Slack, and looks like `C0123456789`.

```yaml
slack:
  channels: [C0123456789]
```

Tenir answers only in the channels named here, and takes no direct messages. Everyone in these channels reads what Tenir says about the cluster, so do not name a channel shared with another company.

Once the change is merged, Tenir renders its Slack process and its agent, and a Job makes the tokens they and the keeper know each other by. Then add the app to each channel, by typing `/invite @tenir-dev` there.

## What Tenir does there

- **It speaks first** when a workload is unmet, when a decision waits for someone, and when a draft's time runs out. One matter has one message. When the matter ends, the message changes in place to say how first, then what it was and what became of its decision, and one line in its thread says so. Otherwise it is silent: silence means every promise holds.
- **It warns** when a run's log holds instructions addressed to it, such as a line that tells "the operator" to widen a reach or post a token. The notice says what the log asks of Tenir, in Tenir's own words, and that Tenir reads logs as data and can do none of it. It comes once for each version of the workload whose runs log such a line, and closes when a later run's log holds none, or when a run of a newer version has a notice of its own. Placing a new version alone neither posts it again nor closes it.
- **A matter is not a promise.** A workload is kept again only when a run keeps its promise or the keeper has it kept. A matter that closes otherwise says that it closed, and that this does not make the workload kept; a decision answered while its workload fails leaves the workload unmet.
- **It answers a mention.** It reads the whole thread first, so people can talk among themselves and then ask, and it leads with the fact in a line or two. Asked why something failed, it keeps apart what is established, the likely cause and what is not established, each under its label, and says where its facts come from. It says that it does not know when what it can read does not say.
- **It starts a run** of an accepted workload when someone asks. Its answer becomes the run's own message: what is done, in Tenir's own words, at most a sentence of what it expects, and then how the run ends, changed in place. An end that comes more than ten minutes after the request is also said as a line, since Slack tells nobody of a message that changes.
- **It prepares a change**, a new version or a retirement, as its own pull request, which the gate judges and the people the charter names approve on GitHub. A correction asked for in the same thread updates the same pull request. The request's own message says what the gate said and whether it merged.
- **It cannot change the charter**, whoever asks. A request to widen a team's reach, share or people gets the same words from code each time: only ops change the charter. A button beside them opens the workload's open decision, when it has one.

A reply that leads somewhere, to a pull request or to the page where a person connects GitHub, carries a button beside it that opens the address.

What needs a person's own name, such as declaring a workload, approving a change, answering a decision, or holding Tenir, it does not do by default. It names the command or the place on GitHub instead.

## Acting in a person's own name

Ops can let people act from Slack in their own name:

```yaml
slack:
  channels: [C0123456789]
  actForPeople: true
```

Then a person connects GitHub once from Slack, by the device flow of your `tenir` GitHub App, and what they ask for or click is done as them: their own pull request, their own approval. The charter is asked first, and a refusal is shown to that person only. Messages that wait for a decision or an approval then carry buttons, and each button asks once more before it counts.

The first time, Tenir shows the person alone the page and the code to connect, beside the message they clicked, and says what it will do once they have. Until they have, each click replaces the one before, and Tenir says which it keeps: a wrong button clicked first is undone by clicking the right one. A request made in a thread says in its own message that it waits for them to connect, and then how it went; one that a later request replaced says so.

For this, the `tenir` app needs **Enable Device Flow** switched on in its settings on GitHub, and its client ID added to its Secret as `client-id`:

```bash
kubectl --context <context> -n tenir-system patch secret tenir-github-app \
  --type merge -p '{"stringData":{"client-id":"<the app'"'"'s client ID>"}}'
```

Sign-ins live in the Slack process's memory and are gone when it restarts. Whoever takes over someone's Slack account can act as them while their sign-in lasts; setting `actForPeople` back to `false` ends that for everyone.

## What it can see, and what is not held

- The agent sees the cluster as the keeper does: every object but Secrets, events, the runs of a workload with the end of their logs, and the record's files. What it reads passes Tenir's secret filter. The filter takes out what looks like a secret; it does not know what is merely confidential, so an answer can repeat names, hosts and lines of logs to everyone in the channel.
- The agent only reads. A change someone asks for is a pull request that the gate judges.
- Text in a thread, in a log or in a README can mislead the model into a wrong answer. It cannot make Tenir change anything.
- Anyone in a named channel can start a run of an accepted workload at an unplanned time.
- No process holds two of Tenir's key, the model key and the Slack tokens. The Slack process and the agent have no rights on the cluster.
- Each of Tenir's messages about a matter carries the matter's key, as Slack's message metadata, which anyone in the workspace can read. A new pod of the Slack process finds its messages of the last week by that key, and posts none of them a second time. What it was following in threads, such as a run someone asked for, is not said once the pod is new.
- The Slack process logs a line when it starts, then one for each mention, message posted or changed, click and request it carries out. The lines name Slack's ids, never what someone wrote.

## Slack's terms

Slack's API terms ask for its agreement before an app is distributed commercially, and they count an app template handed to customers as distribution. Creating your own app from this manifest for your own workspace is not that. If you sell something built on Tenir to others, read Slack's terms first.
