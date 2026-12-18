# Import issues into Kanbrix (Jira, Forgejo/Gitea, GitHub, Linear & CSV/JSON)

Try the migration with one project first. Kanbrix previews the issues and lets you map source statuses to the columns on your destination board. Since **v1.3.0**, **Settings → Integrations** supports direct imports from **Jira**, **Forgejo / Gitea** (including Codeberg), **GitHub**, **Linear**, and **CSV / JSON** exports — plus a one-click **Load sample project** option that seeds a full Kanbrix + Forge+ showcase (issues, sprints, docs, live Git repo, PR, CI runs, and registry packages).

## Preview and import

1. [Install Kanbrix](DEPLOYMENT.md) and sign in as a workspace owner or admin.
2. Choose **Import from Jira** from the first dashboard or open **Settings → Integrations** and select **Jira**, **Forgejo / Gitea** (enter your instance URL such as `https://codeberg.org`, API token, and `owner/repo`), **GitHub**, **Linear**, or **CSV / JSON File**.
3. For a direct connection, enter your Jira site URL and credentials for an account that can read the source issues. Preview the project before importing.
4. For a direct Jira connection, choose a destination project. Kanbrix shows its actual workflow columns next to each Jira status. Resolve any unmapped statuses before importing, and match completed statuses to a Done column. Create a destination project first if you want to set up a new workflow.
5. Run the import, review the created, updated, and skipped counts, then open the board and check a few representative issues. Download the import report if you need to review the outcome with your team.

## Keep Jira IDs

For a direct Jira connection, the import panel has a **Keep Jira IDs** checkbox. It is on by default.

- **On:** an issue keeps its Jira number, so Jira `KEY-340` becomes Kanbrix `KEY-340` when the destination project uses the same key. The Jira ID wins: if a Kanbrix issue already uses that number, the Kanbrix issue is moved to a number after the highest one in use and the imported issue takes `340`.
- **Earlier imports:** issues you imported before are renumbered to match their Jira numbers, so you can re-import an existing project to fix its numbering. Renumbering existing issues only happens for Jira imports; imports from other sources never move existing issues. Only issues imported from the same Jira source take their Jira number; issues from other sources, or with an unknown source, keep their numbers and move aside when a Jira issue needs theirs.
- **Off:** new issues get the number after the highest one in use in the destination project, and existing issues keep the numbers they have now.

When issues are renumbered, the result message shows how many (for example, "2 issues renumbered"; the count includes Kanbrix issues that were moved out of the way). The import report lists each one under `renumbered`, with its old number, new number and the reason: `jira_id` for an issue that took its Jira number, or `moved_for_jira_id` for an issue that was moved out of the way.

## Check what transferred

Jira Cloud descriptions keep their formatting: headings, lists, task lists, bold, italic, inline code, links, code blocks, tables, quotes, panels and expand sections. Mentions, emoji and status lozenges become text. Images and files embedded in a description are not copied; they show as *[Attachment in Jira]*. Jira Server and Data Center descriptions (wiki markup) are imported as their source text. Jira preview fetches up to 10,000 issues, subject to the request size limit. With **Keep Jira IDs** on (the default), imported issues keep their number when the destination project uses the same key as the source: Jira `KEY-340` becomes Kanbrix `KEY-340`, whatever order Jira returns the issues in. If a different Kanbrix issue already has that number, the Jira ID wins and the existing issue moves. Issues whose key belongs to another project, or whose number is above 1,000,000,000, get the next number after the highest in use. For an import you plan to repeat, use the same destination project and keep the original issue keys. Kanbrix uses source IDs to update previous imports in that project.

![Example Kanbrix destination board with Backlog, To Do, In Progress, In Review, and Done columns](screenshots/kanban-board.png)

[Kanbrix integration documentation](https://github.com/toozuuu/kanbrix#syncing-from-jira-github-linear--git-webhooks)
