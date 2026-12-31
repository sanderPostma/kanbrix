# Link GitHub to Kanbrix issues

Kanbrix shows the branches and pull requests of an issue, from GitHub and from Kanbrix's own repositories, in one window. Open the issue, open the **Development** panel and select **Show all**. GitHub tells Kanbrix about changes through a webhook; Kanbrix asks GitHub for nothing and changes nothing there. The branches and pull requests of an open issue update by themselves when GitHub sends something.

## Before you start

**An encryption key.** Kanbrix stores the webhook secrets encrypted with `SECRETS_ENCRYPTION_KEY`. Make one with this command:

```sh
openssl rand -base64 32
```

Set the result as `SECRETS_ENCRYPTION_KEY` in the environment of the API and restart it. The API does not start when the value is not 32 bytes in base64. Keep the key with your other secrets and backups. When it is lost or replaced, Kanbrix cannot read the stored webhook secrets and refuses the messages from GitHub until you make a new secret for each connection and enter it on GitHub. What Kanbrix has stored stays.

Where the key goes:

- `docker-compose.yml` reads it from `.env`. Run `docker compose up -d` afterwards.
- `docker-compose.production.yml` reads it from `.env.production`. Run your `docker compose` command with `up -d` afterwards (see [Deployment](DEPLOYMENT.md)).
- The Helm chart reads it only from the Secret that `existingSecret` names. Add `SECRETS_ENCRYPTION_KEY` to that Secret and restart the API pods.
- `render.yaml` declares it for `kanbrix-api` without a value. Enter the value in the environment of that service on Render.
- [Without Docker](https://github.com/toozuuu/kanbrix/blob/main/docs/MANUAL-INSTALL.md), add it to the environment file of the service.

**An address that GitHub can reach.** GitHub sends its messages over the internet. A Kanbrix that is only reachable on your computer or inside your network gets none. The address that Kanbrix shows for the webhook starts with the first entry of `CLIENT_ORIGIN` (the production stack sets it from `SITE_URL`). Use `https`.

**`TRUST_PROXY` behind a reverse proxy.** Without `TRUST_PROXY=true`, everyone behind the proxy shares the limits for wrong signatures and very large messages; ordinary messages with a right signature are never affected. Without Docker, set it in the environment file of the service; the Compose files, the Helm chart and `render.yaml` do not pass it to the API. Set it only when the API can be reached through your proxy alone and the proxy sets `X-Forwarded-For`.

**Who can do it.** In Kanbrix: an owner or admin of the workspace who may manage integrations. On GitHub: an admin of the repository, or an owner of the organization for one webhook that covers all its repositories.

**The projects.** Create or import the projects before you tick repositories. GitHub's messages are read for the keys of the projects that exist when they arrive.

## Connect

1. In Kanbrix, open **Settings → Integrations** and find **GitHub**. Enter a **Name** that says what the connection is for and select **Connect**.
2. Kanbrix shows **Add the webhook on GitHub** with a **Payload URL** and a **Secret**. Copy both. The secret is not shown again.
3. On GitHub, open **Settings → Webhooks → Add webhook** of the repository or the organization.
4. Enter the address as **Payload URL** and the secret as **Secret**. Set **Content type** to **application/json**.
5. Choose **Let me select individual events** and tick **Pull requests**, **Pull request reviews**, **Pushes**, **Branch or tag creation**, **Branch or tag deletion** and **Repositories**.
6. Leave **Active** ticked and select **Add webhook**. In Kanbrix, select **I have saved the secret**.
7. When a repository appears under the connection, tick it.

**Check that it works.** GitHub sends a first message when you add the webhook. On the webhook's **Recent Deliveries** tab it shows the response `202`. Kanbrix shows **Last message** with the time instead of **Waiting for the first message from GitHub**.

**Repositories** appear after their first message. The first message of an organization webhook names no repository: each repository then appears with its next change. While the list is empty, select **Refresh** if you do not see it yet; later ones show when you reload the page.

**A repository belongs to one connection.** While it is ticked, it stays there. While it is not ticked, it moves to the connection that hears from it last. To move it to another one, for example from a webhook of one repository to the webhook of the organization, or after a transfer to another organization: untick it, remove the old webhook on GitHub, add the new one, and tick the repository under the new connection once a message has moved it there.

**Repositories start unticked,** and Kanbrix stores nothing about their branches and pull requests until you tick them. Only messages that arrive after that are used. A branch or pull request from before appears when something happens to it, for example a push or a new title.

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
- **Moved and renumbered issues** keep their links. A key that changed hands counts for the issue that had it when the pull request was opened, when an edit added the key, or when Kanbrix first heard of the branch (in Kanbrix's own repositories: for a branch, when its last commit was made; for a pull request, always when it was opened). While no issue has a key, it means the issue that gave it up last, so a branch stays with a moved issue when somebody pushes to it later.
- **Issues created later** find their branches and pull requests. The project has to exist when GitHub's message arrives: after you create a project, a pull request that already named its key is found once something happens to it.
- Deleted branches are not listed. Their pull requests stay.

## Correct a link

In the window, select **Not this issue** next to a pull request or branch that does not belong there. **Undo** in the notice takes it back. Later, open **Removed** at the bottom of the window and select **Show again**.

A removed link stays removed: after new pushes and edits, and also after you untick the repository or disconnect and connect again. It applies to this issue only. A pull request and its branch are removed one by one. Correcting needs the permission to edit issues; viewers cannot.

## Kanbrix's own repositories

Their branches and pull requests are in the same window without any setup. A branch is listed when its name has the key, and a pull request by the same rule as above.

`closes KEY-12` in a pull request's title or description works as before: merging moves the issue to Done. This also happens when you removed the pull request from the issue with **Not this issue**. A branch or title that only names the key shows the pull request but closes nothing.

A pull request on GitHub never moves an issue to another status.

## What others can see

Everyone who can read an issue sees the names of its repositories and branches, also of private GitHub repositories. They also see pull request titles, authors and reviewers, and the first line and author of a branch's last commit. Tick a repository only when that is acceptable.

Kanbrix's own repositories are different: a reader sees only those of projects they may see.

## Untick, disconnect, new secret

- **Unticking a repository** deletes its stored branches and pull requests. The repository stays in the list. Ticking it again brings nothing back until new messages arrive.
- **Disconnect** deletes the connection, its secret, its repositories and everything stored from them. Remove the webhook on GitHub yourself; until then GitHub keeps sending and is refused.
- **New secret** makes the old one stop working at once. Enter the new one in the webhook on GitHub. Stored branches and pull requests stay.

Corrections stay in all three cases.

## When something is missing

Start with the webhook's **Recent Deliveries** on GitHub.

| Symptom | Cause | What to do |
| --- | --- | --- |
| Nothing arrives, GitHub cannot connect or times out | GitHub cannot reach the address | Check the Payload URL, DNS, TLS and the firewall |
| Response `401` | The secret differs, or the connection was removed | Compare the Payload URL with Kanbrix, or make a **New secret** and enter it on GitHub |
| Response `413` | A proxy refuses large messages | Let the proxy accept 25 MB for `/api/` |
| Response `415` | The content type is not JSON | Set **Content type** to **application/json** |
| Response `429` | More than 30 refused signatures from one address in a minute; messages that could not be read in time count too | Correct the secret, check `TRUST_PROXY`, wait a minute |
| Response `503` | Kanbrix cannot read the secret, or too many large messages arrived at once | Read the response. Check `SECRETS_ENCRYPTION_KEY`, or redeliver later |
| A repository is missing | No message about it yet, or another connection of the workspace already has it | Make a change in it, then reload the page. When another connection has it, move it as described under [Connect](#connect) |
| A branch or pull request is missing | The repository is not ticked, nothing happened to it since, or an event is not ticked on GitHub | Tick them, then push or edit the title |
| It is not at the expected issue | The key is not in the branch name or title, or someone removed it | Look under **Mentioned in** and **Removed** |
| Kanbrix says it cannot read a connection's secret | `SECRETS_ENCRYPTION_KEY` is missing or has changed | Restore the old key, or set a new one, select **Make a new secret** and enter it on GitHub |
| **Could not read the branches of** a repository | Kanbrix's own repository could not be read, or not in time. Its branches are missing from the window; its pull requests are there | Open the issue again. If it stays, see the server's log, which names the repository once an hour |
| Old data after an outage | GitHub does not send failed messages again by itself | Select **Redeliver** for each failed delivery. GitHub offers this for the past 3 days |

A window that lists something from GitHub also says when Kanbrix last heard from GitHub: of the connections whose repositories it lists, the one that has been quiet the longest.

## The Git webhook

The Git webhook (`/api/v1/workspaces/{workspace}/integrations/git-webhook`, with a Bearer token) keeps working. It is a different thing: it adds a comment to the issues that a title or commit message names, and moves them to In Review when a pull request is opened and to Done when it is merged. GitHub's own webhooks cannot send that token, so it is called by scripts, CI jobs and other hosts. Do not send the same repository through both, unless you want the comments and status changes.
