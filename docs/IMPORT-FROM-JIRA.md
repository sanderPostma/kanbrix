# Import issues into Kanbrix (Jira, Forgejo/Gitea, GitHub, Linear & CSV/JSON)

Try the migration with one project first. Kanbrix previews the issues and lets you map source statuses to the columns on your destination board. Since **v1.3.0**, **Settings → Integrations** supports direct imports from **Jira**, **Forgejo / Gitea** (including Codeberg), **GitHub**, **Linear**, and **CSV / JSON** exports — plus a one-click **Load sample project** option that seeds a full Kanbrix + Forge+ showcase (issues, sprints, docs, live Git repo, PR, CI runs, and registry packages).

## Preview and import

1. [Install Kanbrix](DEPLOYMENT.md) and sign in as a workspace owner or admin.
2. Choose **Import from Jira** from the first dashboard or open **Settings → Integrations** and select **Jira**, **Forgejo / Gitea** (enter your instance URL such as `https://codeberg.org`, API token, and `owner/repo`), **GitHub**, **Linear**, or **CSV / JSON File**.
3. For a direct connection, enter your Jira site URL and credentials for an account that can read the source issues. Preview the project before importing.
4. For a direct Jira connection, choose a destination project. Kanbrix shows its actual workflow columns next to each Jira status. Resolve any unmapped statuses before importing, and match completed statuses to a Done column. Create a destination project first if you want to set up a new workflow.
5. Run the import, review the created, updated, and skipped counts, then open the board and check a few representative issues. Download the import report if you need to review the outcome with your team.

## Check what transferred

Jira rich-text descriptions transfer as plain text. Jira preview fetches up to 10,000 issues, subject to the request size limit. For an import you plan to repeat, use the same destination project and keep the original issue keys. Kanbrix uses source IDs to update previous imports in that project.

### Sprints

A Jira import brings over every sprint its issues were in, including completed ones, with their name, goal, dates and state. Issues are placed as Jira places them:

- An issue in an active or future sprint goes to that sprint.
- A finished issue without one stays in the last completed sprint it was in. An issue counts as finished when you map its status to a Done column.
- An unfinished issue that was only in completed sprints goes to the backlog.

The first import that brings sprints sets the **Active sprint** filter on the default board, if one of them is running and the board has no filters yet. The filter follows whichever sprint is running; choose **All sprints** or a single sprint on the board to see more.

Untick **Import sprints** before importing to leave sprints out. Sprints already in the project then stay as they are.

Import again into the same project to update sprints, or to add them to a project imported before Kanbrix read sprints. Jira's sprint names, goals, dates and states then replace those of the imported sprints. When a sprint turns out to be completed in Jira, its unfinished issues go to the backlog, including any you added in Kanbrix. Sprints you created in Kanbrix stay as they are, and an issue only leaves one when Jira has a sprint for it.

Kanbrix keeps one sprint per issue, so earlier sprints of an issue are not recorded, and reports on completed sprints only count the issues that stayed in them. Sprints without any issue are not imported, nor are any for projects that have sprints turned off or by users who may not manage sprints.

![Example Kanbrix destination board with Backlog, To Do, In Progress, In Review, and Done columns](screenshots/kanban-board.png)

[Kanbrix integration documentation](https://github.com/toozuuu/kanbrix#syncing-from-jira-github-linear--git-webhooks)
