# Link GitHub to Kanbrix issues

Kanbrix shows the branches, pull requests and builds of an issue, from GitHub and from Kanbrix's own repositories, in one window. Open the issue, open the **Development** panel and select **Show all**. Kanbrix learns about GitHub with an access token, through a webhook, or both. It only reads from GitHub and changes nothing there. The branches, pull requests and builds of an open issue update by themselves when Kanbrix learns of a change.

## Which way to choose

- **An access token** loads history. Kanbrix asks GitHub for changes every 5 minutes. It works when GitHub cannot reach Kanbrix, and nothing has to be set up in the repository. An organization may have to approve the token.
- **A webhook** tells Kanbrix of changes at once. It loads no history. It needs an address that GitHub can reach and an admin on GitHub.
- **Both together** give history and changes at once. While messages arrive, Kanbrix still asks once an hour, because GitHub does not send a lost message again by itself. A repository without a message for a day, or with a change that no message told of, is asked every 5 minutes again.

## Before you start

**An encryption key.** Kanbrix stores access tokens and webhook secrets encrypted with `SECRETS_ENCRYPTION_KEY`. Make one with this command:

```sh
openssl rand -base64 32
```

Set the result as `SECRETS_ENCRYPTION_KEY` in the environment of the API and restart it. The API does not start when the value is not 32 bytes in base64. Keep the key with your other secrets and backups. When it is lost or replaced, Kanbrix cannot read what it has encrypted: replace each access token, and make a new secret for each webhook and enter it on GitHub. Until then Kanbrix does not ask GitHub with that token and refuses the messages of that webhook. What Kanbrix has stored stays.

Where the key goes:

- `docker-compose.yml` reads it from `.env`. Run `docker compose up -d` afterwards.
- `docker-compose.production.yml` reads it from `.env.production`. Run your `docker compose` command with `up -d` afterwards (see [Deployment](DEPLOYMENT.md)).
- The Helm chart reads it only from the Secret that `existingSecret` names. Add `SECRETS_ENCRYPTION_KEY` to that Secret and restart the API pods.
- `render.yaml` declares it for `kanbrix-api` without a value. Enter the value in the environment of that service on Render.
- [Without Docker](https://github.com/toozuuu/kanbrix/blob/main/docs/MANUAL-INSTALL.md), add it to the environment file of the service.

**Who can do it.** In Kanbrix: an owner or admin of the workspace who may manage integrations. On GitHub: for a token, someone who can see the repositories; for a webhook, an admin of the repository, or an owner of the organization for one webhook that covers all its repositories.

**The projects.** Create or import the projects before you tick repositories. What GitHub tells is read for the keys of the projects that exist at that time.

## Connect with a token

The server has to reach `https://api.github.com`.

1. In Kanbrix, open **Settings → Integrations** and find **GitHub**. Enter a **Name** that says what the connection is for. **Access token** is ticked.
2. Select **Make a token on GitHub**. The page that opens has a name and the three permissions filled in.
3. Choose the **Resource owner**: your account, or the organization whose repositories you want. A token has one owner, so each organization needs its own connection.
4. Choose an **Expiration**.
5. Under **Repository access**, choose the repositories.
6. Under the repository permissions, check that **Contents**, **Pull requests** and **Actions** are all **Read-only**. Kanbrix needs nothing else that you have to choose. **Actions** is only for builds: without it, branches and pull requests work all the same.
7. Make the token, copy it and paste it into **Token** in Kanbrix.
8. Choose the **History** and select **Connect**.
9. Tick the repositories that you want under the connection. Kanbrix starts to load them.

**Approval by an organization.** An organization may have to approve a fine-grained token. Until then the token reads public repositories only. GitHub tells the owners in a daily email about tokens that wait. After the approval, select **Refresh list**. Kanbrix also reads the list once a day.

**A classic token** (`ghp_`) with the scope `repo` works too. It can also change code on GitHub; Kanbrix only reads, and warns you as long as the connection uses one. An organization can refuse classic tokens, or ask you to authorize the token for its single sign-on first.

**What Kanbrix asks GitHub.** It only reads: who owns the token and when it expires, the list of repositories that the token reads, and for each ticked repository its name, visibility, default branch and last push, its pull requests with their reviews, its branches with their last commit, and its GitHub Actions runs. Descriptions of pull requests are read for keys and not stored. (A message of a [webhook](#connect-with-a-webhook) is kept whole until Kanbrix has handled it, normally a few seconds.) Kanbrix leaves a fifth of GitHub's hourly limit free and waits when GitHub asks it to.

The token is stored encrypted and is not shown again.

## Connect with a webhook

**An address that GitHub can reach.** GitHub sends its messages over the internet. A Kanbrix that is only reachable on your computer or inside your network gets none. The address that Kanbrix shows for the webhook starts with the first entry of `CLIENT_ORIGIN` (the production stack sets it from `SITE_URL`). Use `https`.

**`TRUST_PROXY` behind a reverse proxy.** Without `TRUST_PROXY=true`, everyone behind the proxy shares the limits for wrong signatures and very large messages; ordinary messages with a right signature are never affected. Without Docker, set it in the environment file of the service; the Compose files, the Helm chart and `render.yaml` do not pass it to the API. Set it only when the API can be reached through your proxy alone and the proxy sets `X-Forwarded-For`.

1. In Kanbrix, open **Settings → Integrations** and find **GitHub**. Enter a **Name**, untick **Access token**, tick **Webhook** and select **Connect**. To use both ways, leave **Access token** ticked and fill it in as above. On a connection that already has a token, select **Add webhook** instead.
2. Kanbrix shows **Add the webhook on GitHub** with a **Payload URL** and a **Secret**. Copy both. The secret is not shown again.
3. On GitHub, open **Settings → Webhooks → Add webhook** of the repository or the organization.
4. Enter the address as **Payload URL** and the secret as **Secret**. Set **Content type** to **application/json**.
5. Choose **Let me select individual events** and tick **Pull requests**, **Pull request reviews**, **Pushes**, **Branch or tag creation**, **Branch or tag deletion**, **Repositories** and **Workflow runs**. **Workflow runs** is only for builds.
6. Leave **Active** ticked and select **Add webhook**. In Kanbrix, select **I have saved the secret**.
7. When a repository appears under the connection, tick it.

**Check that it works.** GitHub sends a first message when you add the webhook. On the webhook's **Recent Deliveries** tab it shows the response `202`. Kanbrix shows **Last message** with the time instead of **Waiting for the first message from GitHub**.

Without a token, **repositories** appear after their first message. The first message of an organization webhook names no repository: each repository then appears with its next change. While the list is empty, select **Refresh** if you do not see it yet.

## Repositories

**Repositories start unticked,** and Kanbrix stores nothing about their branches, pull requests and builds until you tick them. With a token, ticking loads the repository. With a webhook alone, only messages that arrive after that are used: a branch or pull request from before appears when something happens to it, for example a push or a new title.

**A repository belongs to one connection.** A second connection of the workspace whose token reads it names it under **Already connected elsewhere**. While it is ticked, or the token of its connection reads it, it stays there. Otherwise a message of another webhook moves it to that connection. To move it yourself:

- **Between webhooks**, for example from the webhook of one repository to the one of the organization, or after a transfer to another organization: untick it, remove the old webhook on GitHub, add the new one, and tick the repository under the new connection once a message has moved it there.
- **To a connection with a token:** untick it, then disconnect the old connection, or take the repository away from its token when it has no webhook and select **Refresh list** there. Then select **Refresh list** on the new connection.

## History

With a token, Kanbrix loads the pull requests of a ticked repository that changed in the last **3 months** or **12 months**, or **Everything**. An older pull request is left out, also an open one, until it changes. All branches that exist are loaded, whatever the period. Builds are loaded as far back as the period. A new connection starts with the period that you chose; 12 months when you add a token to an existing one.

Select **Load history again** to read all ticked repositories of the connection once more and to choose the period. You need it for a longer period, and for pull requests that name a project that you created or imported after they were loaded. Branches of such a project are found within about an hour by themselves. Nothing that is stored is lost, also with a shorter period. Loading history moves no issue and notifies nobody.

## What the settings show

Under a ticked repository that the token reads:

| Text | Meaning and what to do |
| --- | --- |
| **Waiting to be loaded** | The first pages are not there yet |
| **Loading history: … pull requests so far** | Wait. The page updates by itself |
| **Checked …, history back to …** or **Checked …, all history** | Loaded. The first part says when Kanbrix last asked |
| **The token may not read pull requests.** or **… contents.** | Give the token that permission on GitHub, then select **Refresh list**; else Kanbrix tries again within an hour. Without the permission for contents, no branches are read; while history loads, its progress is shown instead of this text |
| **The token needs the scope repo.** | A classic token without the scope `repo`. Add the scope to the token on GitHub, then select **Refresh list**; else Kanbrix tries again within an hour |
| **Not found on GitHub** | It was deleted, or the token may not read it any more. Give the token access to it and select **Refresh list**, or untick it. Else Kanbrix tries again in a day |
| **Asking GitHub failed. Kanbrix tries again.** | Three tries or more failed. The next ones are up to an hour apart. See the server's log if it stays |
| **The token does not read it. Only the webhook tells of changes.** | With a webhook. Give the token access to it on GitHub and select **Refresh list** to load it too |
| **The token does not read it any more.** | Without a webhook. Give the token access to it on GitHub and select **Refresh list**, or untick it |

What is stored of such a repository stays. Without a webhook, an unticked repository that the token no longer reads leaves the list.

For the connection:

| Text | Meaning and what to do |
| --- | --- |
| **connected as …, token valid until …** | The account of the token and, when GitHub tells it, its last day |
| **The token expires on …** | It ends within 14 days. Make a new one and select **Replace token** |
| **The token has expired.** | Replace it |
| **GitHub refuses the token** | It has expired, was revoked, or GitHub does not let it be used. Replace it. Kanbrix tries the old one once a day |
| **Kanbrix cannot read this connection's token** | `SECRETS_ENCRYPTION_KEY` is missing or has changed. Restore the key and restart the API, and Kanbrix goes on; or set a new key and replace the token |
| **GitHub asked Kanbrix to wait. It goes on at …** | GitHub's hourly limit for the account of the token is used up or nearly so. Nothing to do |
| A classic token warning | Replace it with a fine-grained token when you can |
| **Already connected elsewhere: …** | The token also reads these; see [Repositories](#repositories) |
| **The token reads no repositories.** | Check the resource owner, the repository access and the approval |
| **Last message …** or **Waiting for the first message from GitHub** | The webhook |

While a token cannot be used, what is stored stays and nothing is loaded.

## What is linked

A key is the project key, a dash and the issue number, such as `KEY-12`.

| Where the key is | At the issue |
| --- | --- |
| Name of a branch | The branch is listed |
| Name of the source branch of a pull request | The pull request is linked |
| Title of a pull request | The pull request is linked |
| Only the description of a pull request | Listed under **Mentioned in**, and not counted |
| Only a commit message or a comment | Nothing |

The window says why each branch and pull request is there, for example **Found in the title**. The default branch of a repository is never listed.

A branch names its pull request. A branch with commits after its merged pull request counts as having none, as no pull request covers them; so does a branch whose only pull request comes from a fork.

- Letter case does not matter: `feature/key-12-login` names `KEY-12`. No letter or digit may stand right before the key, and `KEY-123` does not name `KEY-12`.
- When an edit removes the key from a title or description, the link that came from it disappears.
- **Issues imported from Jira** are found by their Jira key, also when Kanbrix gave them another number. `KEY-340` then means the issue that was `KEY-340` in Jira. The workspace needs a project with the key `KEY`. An issue keeps its Jira key when it is moved out of that project. When you import the Jira project again, the import makes a new copy there, and both show the same pull requests. An issue that was never in project `KEY` but has the Jira key `KEY-340` is found only when no issue of project `KEY` has, had or was imported as `KEY-340`.
- **Moved and renumbered issues** keep their links. A key that changed hands counts for the issue that had it when the pull request was opened, when an edit added the key, or when Kanbrix first heard of the branch (for a branch that Kanbrix learns of from GitHub's list or has in its own repositories: when its last commit was made; in its own repositories, a pull request always counts from when it was opened). An edit counts as one only for a pull request that Kanbrix already had; else its keys count from when it was opened. While no issue has a key, it means the issue that gave it up last, so a branch stays with a moved issue when somebody pushes to it later.
- **Issues created later** find their branches and pull requests. The project has to exist when Kanbrix hears of them. After you create a project, a pull request that already named its key is found once something happens to it, or with a token when you [load the history again](#history).
- Deleted branches are not listed. Their pull requests stay.

## Builds

The **Builds** tab of the window lists the GitHub Actions runs and the Kanbrix Actions runs of the issue: the workflow, the run number, the pull request or branch, the result, how long it ran and when. Failed and running builds come first. Skipped builds are in a closed list below and are not counted on the tab. The overview says for each pull request and branch whether the builds of its newest commit failed, are running or passed; after a merge, this is the newest commit before the merge.

A build belongs to the issue when it belongs to a pull request or branch that is linked to it, in the same repository. One under **Mentioned in** or **Removed** brings no builds.

- A build of the newest commit of a pull request belongs to it.
- A build of its merge commit belongs to it when a push, another workflow (`workflow_run`) or a person (`workflow_dispatch`) started it. Others run at that commit by chance, such as a scheduled build, and are left out.
- A build of the branch belongs to it too, after a merge only one from before it. A shared branch is left out here: the default branch, and any branch that a pull request of the repository goes into, such as `develop`. Its builds are about other work as well. So a pull request from `develop` to `main` shows only the builds of its own commits.
- A branch of the same name in a fork is another branch.

For each workflow and what started it, such as a push, a pull request or a schedule, only the newest run is listed for a pull request or branch, and after a merge the newest one since. So a push build that passed does not hide a failed pull request build. Where two builds would look alike, each says what started it. A newer run that was skipped does not hide one that was not. A build never closes or moves an issue.

**How soon a build shows.** With a webhook, at once. With a token alone, a new build and the end of a running one show within about 5 minutes; when many builds run at once, some take a few turns longer. A re-run of a build from the last 7 days shows within about an hour. A re-run of an older one shows with a webhook, or after [Load history again](#history).

**What it needs.** A fine-grained token needs the repository permission **Actions**, **Read-only**; a classic token with the scope `repo` has it. A webhook needs the event **Workflow runs**. For a token or webhook that lacks this, add it on GitHub: the permissions of the token, or the events under **Settings → Webhooks** of the repository or organization. The **Builds** tab names each repository whose builds are missing and why.

## Correct a link

In the window, select **Not this issue** next to a pull request or branch that does not belong there. **Undo** in the notice takes it back. Later, open **Removed** at the bottom of the window and select **Show again**.

A removed link stays removed: after new pushes and edits, and also after you untick the repository or disconnect and connect again. It applies to this issue only. A pull request and its branch are removed one by one. Correcting needs the permission to edit issues; viewers cannot.

## Kanbrix's own repositories

Their branches and pull requests are in the same window without any setup. A branch is listed when its name has the key, and a pull request by the same rule as above.

`closes KEY-12` in a pull request's title or description works as before: merging moves the issue to Done. This also happens when you removed the pull request from the issue with **Not this issue**. A branch or title that only names the key shows the pull request but closes nothing.

A pull request on GitHub never moves an issue to another status.

## What others can see

Every admin of the workspace sees in the settings the names of all repositories that the token of a connection reads, private ones too, also before any is ticked. Give a token only the repositories whose names they may know.

Everyone who can read an issue sees the names of its repositories and branches, also of private GitHub repositories. They also see pull request titles, authors and reviewers, the first line and author of a branch's last commit, and of builds the workflow name, the title (often the first line of a commit message), the number and the result. Tick a repository only when that is acceptable.

Kanbrix's own repositories are different: a reader sees only those of projects they may see.

## Change a connection

| Action | What happens to the data |
| --- | --- |
| **Untick** a repository | Its stored branches, pull requests and builds are deleted. The repository stays in the list. Ticked again, it is loaded again with a token; with a webhook alone, nothing comes back until new messages arrive |
| **Add access token** | Ticked repositories that the token reads are loaded |
| **Replace token** | What is stored stays, and loading goes on where it was, but the builds are loaded from the start again. Repositories that the new token does not read are no longer asked for; without a webhook, the unticked ones leave the list |
| **Remove token** (with a webhook) | What is stored stays; only the webhook tells of changes. A new token loads the history again. Delete the old token on GitHub |
| **Add webhook** (with a token) | Changes arrive at once. Enter the address and secret on GitHub |
| **Remove webhook** (with a token) | What is stored stays. Messages are refused, and Kanbrix asks every 5 minutes. Remove the webhook on GitHub too |
| **New secret** | The old one stops working at once. Enter the new one in the webhook on GitHub. What is stored stays |
| **Disconnect** | The connection, its token and secret, its repositories and everything stored from them are deleted. Remove the webhook and delete the token on GitHub yourself; until then GitHub keeps sending and is refused |

Corrections stay in all cases.

## When something is missing

With a webhook, start with its **Recent Deliveries** on GitHub. With a token, start with the texts under the connection and its repositories.

| Symptom | Cause | What to do |
| --- | --- | --- |
| Nothing arrives, GitHub cannot connect or times out | GitHub cannot reach the address | Check the Payload URL, DNS, TLS and the firewall |
| Response `401` | The secret differs, or the connection or its webhook was removed | Compare the Payload URL with Kanbrix, or make a **New secret** and enter it on GitHub |
| Response `413` | A proxy refuses large messages | Let the proxy accept 25 MB for `/api/` |
| Response `415` | The content type is not JSON | Set **Content type** to **application/json** |
| Response `429` | More than 30 refused signatures from one address in a minute; messages that could not be read in time count too | Correct the secret, check `TRUST_PROXY`, wait a minute |
| Response `503` | Kanbrix cannot read the secret, or too many large messages arrived at once | Read the response. Check `SECRETS_ENCRYPTION_KEY`, or redeliver later |
| A repository is missing in the list, with a token | The organization has not approved the token, the token has no access to it, it has another owner, or another connection has it | See [Connect with a token](#connect-with-a-token), then select **Refresh list** |
| Only the first 10,000 repositories are listed | Kanbrix reads no more for one token | Choose fewer repositories for the token |
| A repository is missing in the list, with a webhook alone | No message about it yet, or another connection of the workspace already has it | Make a change in it, then reload the page. When another connection has it, see [Repositories](#repositories) |
| History stays at **Waiting to be loaded** or **Loading history** | A large history takes many requests, more than four connections are being asked for at once, GitHub asked to wait (the connection says until when), or the server restarted | Wait; after a restart loading goes on within 5 minutes. If the number does not move for more than an hour, see the server's log |
| **GitHub asks to wait; try again later** | GitHub's limit for the account of the token, which all its tokens share, is used up or nearly so | Wait until the time that the connection names, usually less than an hour. Loading goes on by itself |
| Connecting, replacing a token or **Refresh list** ends in a time-out | With thousands of repositories Kanbrix needs minutes for the list, longer than your proxy waits | Give your proxy a longer read time-out, such as 10 minutes. For ingress-nginx, set the annotation `nginx.ingress.kubernetes.io/proxy-read-timeout: "600"` (Helm: `ingress.annotations`). `deploy/nginx.conf` and the example in [Manual install](https://github.com/toozuuu/kanbrix/blob/main/docs/MANUAL-INSTALL.md) already wait 10 minutes |
| A branch or pull request is missing | The repository is not ticked. With a token: it is older than the history, or less than 5 minutes new. With a webhook alone: nothing happened to it since the tick, or an event is not ticked on GitHub | Tick them; **Load history again** with a longer period; push or edit the title |
| Builds are missing, or the **Builds** tab says why | The token lacks **Actions**, **Read-only**; the webhook lacks **Workflow runs**; the builds are still loading; or the build is of a shared branch | See [Builds](#builds). After you add the permission, Kanbrix asks again within an hour |
| It is not at the expected issue | The key is not in the branch name or title, or someone removed it | Look under **Mentioned in** and **Removed** |
| Kanbrix says it cannot read a connection's secret | `SECRETS_ENCRYPTION_KEY` is missing or has changed | Restore the old key, or set a new one, select **Make a new secret** and enter it on GitHub |
| **Could not read the branches of** a repository | Kanbrix's own repository could not be read, or not in time. Its branches are missing from the window; its pull requests are there | Open the issue again. If it stays, see the server's log, which names the repository once an hour |
| Old data after an outage | GitHub does not send failed messages again by itself | With a token, Kanbrix catches up by itself. Else select **Redeliver** for each failed delivery. GitHub offers this for the past 3 days |

A window that lists something from GitHub also says when Kanbrix last heard from GitHub, by a message or an answer: of the repositories it lists, the one that has been quiet the longest.

## The Git webhook

The Git webhook (`/api/v1/workspaces/{workspace}/integrations/git-webhook`, with a Bearer token) keeps working. It is a different thing: it adds a comment to the issues that a title or commit message names, and moves them to In Review when a pull request is opened and to Done when it is merged. GitHub's own webhooks cannot send that Bearer token, so it is called by scripts, CI jobs and other hosts. Do not send the same repository through both, unless you want the comments and status changes.
