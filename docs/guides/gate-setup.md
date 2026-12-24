# Setting up the gate on GitHub

This guide sets up the gate on a record repository of your own on GitHub: the two GitHub apps, where each key and variable goes, the protected environment, the ruleset, and naming Tenir's bot in the charter. It is for ops, before Tenir is installed on a cluster. The examples use `acme/record` as the record repository; replace it with yours.

On a cluster of yours, [`tenir onboard`](../quickstart.md) does every step of this guide but the four pages that make and install the two apps, which you click. This guide does them by hand.

You need no paid GitHub plan and no runner of your own. The gate runs on GitHub's runners, and the keeper enforces it on every account. A ruleset, which some plans allow on a private repository, adds GitHub's own enforcement.

## What the gate promises

A change reaches the cluster only when the check `tenir/verify` has passed on it, and only the `tenir-verify` GitHub app can post that check. Where a ruleset is on, GitHub also refuses a merge without it. Where it is not, the keeper judges each commit on the default branch itself and applies only the commits that passed. The check runs [`tenir verify`](../reference/cli.md#tenir-verify), which judges the change against the charter of the base revision and names who still has to approve it.

A workflow that someone adds to the repository can report a check of its own called `tenir/verify`, but that report comes from GitHub Actions, not from the app. The ruleset accepts the check from the app alone, and so does the keeper, so such a report moves nothing.

## Two apps, two identities

| App | What it is | Who holds its key |
| --- | --- | --- |
| `tenir-verify` | The gate's identity. It posts `tenir/verify`, and does nothing else. | The record repository's protected environment `tenir-verify`, which only the default branch may use. |
| `tenir` | Tenir's identity. Tenir's pull requests, comments and merges come from it, Argo CD reads the record through it, and people sign in to the CLI through its device flow. | The cluster: two Secrets that you create when you install Tenir. Never a repository. |

The keeper never holds the `tenir-verify` key, so a keeper that is wrong or taken over cannot pass its own changes. Tenir's own key stays out of the record repository: there, anyone who can push a branch could read an ordinary repository secret from a workflow in a pull request, and then act as Tenir.

## What you need

- The [`gh` CLI](https://cli.github.com/), signed in as an owner of the organisation (or the account) that owns the record repository, and `jq`.
- A browser. GitHub has no API for two steps: registering an app, and installing it.
- Any GitHub plan. Where the plan allows environments and rulesets on a private repository, follow every step. Where it does not, skip the environment and step 7: put the `tenir-verify` key in a repository secret, and the keeper enforces the gate, as `tenir onboard` sets it and as the [security model](../security-model.md#the-gate-without-a-ruleset) says.
- `tenir`, for the record's starting files: the [quickstart](../quickstart.md#1-install-tenir)'s line installs it.

## What goes where

| Name | Kind | Where | Read by |
| --- | --- | --- | --- |
| `TENIR_VERIFY_APP_ID` | Repository variable | `acme/record` | You, when you create the ruleset; and `tenir accept`, unless `--verify-app` or the environment variable `TENIR_VERIFY_APP_ID` gives the ID |
| `TENIR_VERIFY_CLIENT_ID` | Repository variable | `acme/record` | The gate's workflow, to sign in as the `tenir-verify` app |
| `TENIR_IMAGE_REPOSITORY` | Repository variable, optional | `acme/record` | The gate's workflow, which pulls Tenir's image from it instead of `ghcr.io/tenir-dev/tenir`: see [Actions](#6-actions) |
| `TENIR_VERIFY_PRIVATE_KEY` | Secret of the environment `tenir-verify` | `acme/record` | The gate's workflow, which runs only from the default branch |
| `TENIR_REGISTRY_AUTH` | Secret of the environment `tenir-verify`, optional | `acme/record` | The gate's workflow, to pull Tenir's own image and nothing else: see [What GitHub reads](#what-github-reads) |
| `tenir-github-app`: `app-id`, `installation-id`, `private-key.pem`, `verify-app-id` | Kubernetes Secret | Namespace `tenir-system` on the cluster | The keeper. `verify-app-id` is the `tenir-verify` app's ID: the keeper counts a `tenir/verify` check only when that app posted it. |
| `tenir-record-repository`: `githubAppID`, `githubAppInstallationID`, `githubAppPrivateKey` | Kubernetes Secret | Namespace `argocd` on the cluster | Argo CD, to read the record |
| The `tenir` app's Client ID | Environment variable `TENIR_GITHUB_CLIENT_ID` | The machine of each person who uses the CLI | `tenir login`. It is not secret. |

The two Kubernetes Secrets are created when you [install Tenir](onboarding-by-hand.md#7-install-tenir-on-the-cluster). This guide gets you the values.

## 0. Before you start

```bash
gh auth status        # signed in as an owner of acme
REPO=acme/record      # the record repository
```

## 1. The record repository

Skip this step if the record repository exists and holds the starting files. Otherwise create it and write them. `--ops` names someone in the ops crew; repeat it for each. [Onboarding by hand](onboarding-by-hand.md#4-write-the-record) does the same with what `tenir preflight` found on the cluster.

```bash
gh repo create "$REPO" --private
gh repo clone "$REPO" record && cd record
tenir init --cluster lab --ops "$(gh api user --jq .login)"
git add -A && git commit -m "The charter of lab" && git push origin HEAD:main
cd ..
```

## 2. The `tenir-verify` app: the gate's check

1. Register it in the browser, with the form filled in: checks read and write, pull requests and contents read-only, no webhook. For a record repository that belongs to an organisation, open:

   ```text
   https://github.com/organizations/acme/settings/apps/new?name=tenir-verify&description=Posts+the+tenir%2Fverify+check&url=https%3A%2F%2Fgithub.com%2Ftenir-dev%2Ftenir&public=false&webhook_active=false&checks=write&pull_requests=read&contents=read&metadata=read
   ```

   For one that belongs to a personal account, open the same query string on `https://github.com/settings/apps/new`. Check that the form asks for nothing else, keep **Only on this account**, and choose **Create GitHub App**. If the name is taken, choose another: everything below uses the slug that GitHub shows for the app.

2. On the app's page, choose **Generate a private key**. The browser downloads a `.pem` file.

3. Record the app's IDs, from the top of the app's page, as variables of the record repository:

   ```bash
   VERIFY_SLUG=tenir-verify              # the slug GitHub shows for the app
   gh variable set TENIR_VERIFY_APP_ID    --repo "$REPO" --body "<App ID>"
   gh variable set TENIR_VERIFY_CLIENT_ID --repo "$REPO" --body "<Client ID>"
   ```

   Keep the App ID at hand: it is also `verify-app-id` in the keeper's Secret.

## 3. The environment that holds the check's key

Where your plan allows no environment on a private repository, set the key as a repository secret instead, with `gh secret set TENIR_VERIFY_PRIVATE_KEY --repo "$REPO"`, and everyone with write access is trusted with it, as [the security model](../security-model.md#the-gate-without-a-ruleset) says.

The key goes into an environment that only a workflow run from the default branch may use. The gate's workflow runs on `pull_request_target`, which always runs the default branch's copy of the workflow, never the pull request's, so a pull request cannot change what runs with the key.

```bash
gh api -X PUT "repos/$REPO/environments/tenir-verify" --input - <<'EOF'
{ "deployment_branch_policy": { "protected_branches": false, "custom_branch_policies": true } }
EOF
gh api -X POST "repos/$REPO/environments/tenir-verify/deployment-branch-policies" -f name=main -f type=branch

gh secret set TENIR_VERIFY_PRIVATE_KEY --repo "$REPO" --env tenir-verify < ~/Downloads/"$VERIFY_SLUG".*.private-key.pem
rm ~/Downloads/"$VERIFY_SLUG".*.private-key.pem
```

Then install the app on the record repository only. In the browser, choose **Only select repositories** and the record repository:

```text
https://github.com/apps/tenir-verify/installations/new
```

Use your app's slug in place of `tenir-verify` if GitHub gave it another.

## 4. The `tenir` app: Tenir's identity

Tenir's pull requests, comments and merges come from this app. It must never be able to change a workflow file, so the form leaves the workflows permission at **No access**.

1. Register it, with contents and pull requests read and write, checks read-only, and actions read and write, so that it can ask the gate to run again. For an organisation, open:

   ```text
   https://github.com/organizations/acme/settings/apps/new?name=tenir&description=Tenir%27s+identity&url=https%3A%2F%2Fgithub.com%2Ftenir-dev%2Ftenir&public=false&webhook_active=false&contents=write&pull_requests=write&checks=read&actions=write&metadata=read
   ```

   For a personal account, use the same query string on `https://github.com/settings/apps/new`. The name `tenir` is taken on GitHub, so it is likely to be refused: choose another, such as `tenir-acme`. Keep **Only on this account**.

2. On the app's page, under **Identifying and authorizing users**, select **Enable Device Flow** and save. `tenir login` signs people in through it.

3. Generate its private key on the app's page, as for the first app. Keep the `.pem` file somewhere only you can read: it goes into the cluster when you install Tenir, and into no repository.

4. Install it on the record repository only:

   ```text
   https://github.com/apps/tenir-acme/installations/new
   ```

   After the installation, the page's address ends in `/installations/<number>`: that number is the installation ID.

5. Write down what the install step needs: the App ID, the Client ID, the installation ID and the path of the `.pem` file. The app's bot, the login its pull requests come from, is the slug followed by `[bot]`: `tenir-acme[bot]` for the slug `tenir-acme`.

## 5. Name Tenir's bot in the charter

The charter's `bot` says which login Tenir's changes come from. The gate treats pull requests from that login as Tenir's, and the keeper merges only pull requests that it opened. `tenir init` writes `tenir[bot]`; if your app's slug is not `tenir`, change it. Do this before step 7, while you can still push to the default branch:

```bash
BOT='tenir-acme[bot]'                 # your app's slug, followed by [bot]
gh repo clone "$REPO" record-bot && cd record-bot
sed -i.bak "s/^bot: .*/bot: ${BOT}/" charter/*.yaml && rm charter/*.yaml.bak
git commit -am "Name Tenir's bot in the charter" && git push origin HEAD:main
cd .. && rm -rf record-bot
```

A new record can take the bot from the start instead: `tenir init --bot 'tenir-acme[bot]'`.

## 6. Actions

Give workflows a read-only token, and do not let them approve pull requests:

```bash
gh api -X PUT "repos/$REPO/actions/permissions/workflow" \
  -f default_workflow_permissions=read -F can_approve_pull_request_reviews=false
```

The gate's workflow pulls Tenir's image, `ghcr.io/tenir-dev/tenir`, at the release that `tenir init` wrote into it.

To judge with a copy instead, set the repository variable `TENIR_IMAGE_REPOSITORY` to the copy's repository on `ghcr.io`, for instance when the record cannot pull tenir-dev's image. The workflow then pulls every release it judges with from there, under the same tags, so the copy needs each release the record follows:

```bash
gh variable set TENIR_IMAGE_REPOSITORY --repo "$REPO" --body "ghcr.io/acme/tenir"
```

Whoever may set the repository's variables chooses the image that judges every pull request, as whoever administers the repository chooses its ruleset.

If the image is in a private package, give the record repository read access to it: in the package's settings, choose **Add Repository** under **Manage Actions access**, pick the record repository and give it the role **Read**.

### What GitHub reads

The workflow reads the record, and pulls one image: Tenir's own. It runs `tenir verify --images-by-keeper`, which reads no registry. The keeper checks the workloads' images in the cluster, on every commit of the default branch, before Argo CD may apply it: see [Who checks the images](../security-model.md#who-checks-the-images).

Set the secret `TENIR_REGISTRY_AUTH` only if Tenir's image, or the registry of wrapped images, asks for a sign-in that the workflow's own token cannot give. Tenir never sets it: `tenir onboard` waits until you do. It is a Docker configuration whose `auths` hold read-only credentials. Never put credentials that can push in it. The workflow uses it for `docker pull` alone, and never gives it to the container that judges the pull request.

## 7. The ruleset

Skip this step where your plan allows no ruleset on the repository; the keeper then enforces the gate alone.

A pull request is required, with no approvals, because the check decides who has to approve, from the charter. `tenir/verify` is required from the `tenir-verify` app only. Nobody may bypass it, force-push to the default branch or delete it.

```bash
app_id=$(gh variable get TENIR_VERIFY_APP_ID --repo "$REPO")
jq -n --argjson app "$app_id" '{
  name: "tenir-gate", target: "branch", enforcement: "active",
  conditions: { ref_name: { include: ["~DEFAULT_BRANCH"], exclude: [] } },
  bypass_actors: [],
  rules: [
    { type: "deletion" },
    { type: "non_fast_forward" },
    { type: "pull_request", parameters: {
        required_approving_review_count: 0, dismiss_stale_reviews_on_push: false,
        require_code_owner_review: false, require_last_push_approval: false,
        required_review_thread_resolution: false } },
    { type: "required_status_checks", parameters: {
        strict_required_status_checks_policy: false,
        required_status_checks: [ { context: "tenir/verify", integration_id: $app } ] } }
  ] }' | gh api -X POST "repos/$REPO/rulesets" --input - --jq '"ruleset " + .name + ": " + .enforcement'
```

From now on, every change to the default branch, the charter included, goes through a pull request and the gate.

## 8. Check that it works

List what is set, then open a pull request that changes only the README:

```bash
gh variable list --repo "$REPO"
gh secret list --repo "$REPO" --env tenir-verify
gh api "repos/$REPO/rulesets" --jq '.[] | .name'

gh repo clone "$REPO" record-check && cd record-check
git switch -c try-the-gate && echo "A first change." >> README.md
git commit -am "Try the gate" && git push -u origin try-the-gate
gh pr create --repo "$REPO" --fill
sleep 60
gh pr checks --repo "$REPO"          # tenir/verify passes: the README is free text
gh api "repos/$REPO/commits/$(git rev-parse HEAD)/check-runs" \
  --jq '.check_runs[] | select(.name == "tenir/verify") | {app: .app.slug, conclusion}'
```

The last command must name your `tenir-verify` app, not `github-actions`. Close the pull request afterwards:

```bash
gh pr close --repo "$REPO" try-the-gate --delete-branch
cd .. && rm -rf record-check
```

## Running the gate again after an approval

An approval starts no workflow run. When one of Tenir's own pull requests gains an approval, the keeper asks the gate to judge it again, once for each head and set of approvals, through the `tenir` app's right on Actions from step 4. Any other pull request is judged again when it moves, when the default branch moves, and every six hours. To have one judged at once, run the workflow `tenir-verify` from the repository's Actions tab with the pull request's number; without a number, it judges every open pull request. A merge into the default branch also runs it for every open pull request, so a hold that ops merge reaches them all.

## Workflow minutes, and a gate that says nothing

On a private record, every job of the gate on GitHub's runners spends the owner's workflow minutes. A job takes about half a minute, and GitHub counts it as a whole one. This is what one onboarding and one agent took on 19 December 2026, counted from the runs of the record they used:

| What was done | Jobs | Minutes of the jobs that ended |
| --- | --- | --- |
| Onboarding, from the empty record to the sample task kept | 16 | 14 |
| A first agent, from the charter's change to the agent kept | 38 | 34 |
| The same day: a task that calls the agent, and the agent's second version | 26 | 24 |
| **All of it** | **80** | **72** |

Eight of the jobs were cancelled, by a newer run on the same pull request, and are not in the minutes: GitHub may count what they ran before that. Each pull request costs two or three jobs: one when it opens, one more when an approval has it judged again, and one after its merge, which judges the commit on the default branch and every pull request still open. A push to a pull request adds one. The schedule adds up to four jobs a day whether anything changes or not, so up to about 120 a month. GitHub's [billing page](https://docs.github.com/en/billing/concepts/product-billing/github-actions) says how many minutes a plan includes; a public record spends none.

When the minutes run out, or anything else keeps the gate from judging, `tenir status` says so under its first line, in GitHub's own words where it gave some:

```text
#197 is not judged yet: the gate's run never started. GitHub says: "The job was not started because … your spending limit needs to be increased". That is to be put right on GitHub, not in Tenir. Tenir asks for another run by itself, next at 21:40 UTC.
```

The console, Slack and `tenir onboard` say the same. Each of these leaves something else to do:

| What `tenir status` says of the gate's run | What to do | What the keeper does by itself |
| --- | --- | --- |
| It never started | Put right what GitHub names, such as the spending limit | Asks for one run for every open pull request after 5, 10 and 20 minutes, then every 30. A run that never starts spends no minutes. |
| It broke off at a step, or ran out of time | Read its log, at the address given | Asks again after 10 and 30 minutes, then after 1, 2, 4 and every 6 hours, in one run where several are due at once |
| It was cancelled, or ended with no verdict | Nothing | The same |
| GitHub started no run | Nothing | Asks for one at once, then as for a run that never started |
| It skipped its job, since the variable `TENIR_VERIFY_CLIENT_ID` is not set | Set it, as in [step 2](#2-the-tenir-verify-app-the-gates-check) | The same as for a run that never started |
| It waits for an approval of the environment `tenir-verify` | Approve it on GitHub, at the address given | Waits for you |
| It is still queued, said after 5 minutes | On runners of your own, check that one is up | Waits: the run is on its way |
| The workflow is switched off | Run the command it names, `gh workflow enable tenir-verify.yml --repo <owner>/<record>` | Asks for a run once it is on again |
| The workflow is not on `main` | Put the file back | Asks for a run once it is there |

To have every open pull request judged at once, for instance after raising the limit, do not wait for the keeper:

```bash
gh workflow run tenir-verify.yml --repo "$REPO"
```

GitHub does not say which pull requests a run started by hand is for, so `tenir status` says what it said until that run gives its verdicts.

## Keeping the gate's workflow current

The workflow is ops' file, and Tenir never changes it. It judges each pull request with the newest Tenir release among the one it names and the ones the record's platform files name, so it follows Tenir's own upgrades without an edit. When a release changes the workflow itself, ops replace their copy through a pull request: [Upgrading](upgrading.md#the-gates-workflow) says how.

## For Tenir's own end-to-end tests

Tenir's GitHub host has a contract test that runs against real GitHub: it opens a pull request on a throwaway record repository set up as above, reads it, comments on it, checks that it cannot merge before the gate has passed, closes it, and deletes its branch. Each run has a branch of its own, `tenir/contract-<first 12 characters of main>-<8 random hex digits>`, so the test can run again on the same repository while its `main` stays where it is. A run deletes its branch also when a case fails, and never another `tenir/contract-` branch; a run that is killed leaves its branch, which you can delete when you like. It is ignored unless asked for, and reads these variables:

| Variable | Value |
| --- | --- |
| `TENIR_CONTRACT_REPOSITORY` | The throwaway record repository, as `owner/name` |
| `TENIR_CONTRACT_APP_ID` | The `tenir` app's App ID |
| `TENIR_CONTRACT_INSTALLATION` | The `tenir` app's installation ID on that repository |
| `TENIR_CONTRACT_KEY_FILE` | The path of the `tenir` app's private key |
| `TENIR_CONTRACT_VERIFY_APP_ID` | The `tenir-verify` app's App ID |

From a checkout of `tenir-dev/tenir`:

```bash
cargo test -p tenir-githost --test contract -- --ignored
```

`suite/gate/run.sh` proves the gate itself on such a repository, kept for this alone: each case of `fixtures/gate/` becomes a pull request that the gate's workflow judges, and then it tries to get around the gate. It replaces the repository's default branch once per case, lifting the ruleset only for that push, so never point it at a record in use. Its opening comment names its variables.

`suite/gate/build.sh` builds a cluster through such a repository, with the keeper that `tenir install` prints. It changes the charter of a record that `tenir init` just wrote, so use one kept for this alone, too. Its opening comment names its variables.
