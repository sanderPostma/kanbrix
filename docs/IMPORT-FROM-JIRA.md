# Import issues into Kanbrix (Jira, Forgejo/Gitea, GitHub, Linear & CSV/JSON)

Try the migration with one project first. Kanbrix previews the issues and lets you map source statuses to the columns on your destination board. Since **v1.3.0**, **Settings → Integrations** supports direct imports from **Jira**, **Forgejo / Gitea** (including Codeberg), **GitHub**, **Linear**, and **CSV / JSON** exports — plus a one-click **Load sample project** option that seeds a full Kanbrix + Forge+ showcase (issues, sprints, docs, live Git repo, PR, CI runs, and registry packages).

## Preview and import

1. [Install Kanbrix](DEPLOYMENT.md) and sign in as a workspace owner or admin.
2. Choose **Import from Jira** from the first dashboard or open **Settings → Integrations** and select **Jira**, **Forgejo / Gitea** (enter your instance URL such as `https://codeberg.org`, API token, and `owner/repo`), **GitHub**, **Linear**, or **CSV / JSON File**.
3. For a direct connection, enter your Jira site URL and credentials for an account that can read the source issues. Preview the project before importing.
4. For a direct Jira connection, choose a destination project. Kanbrix shows its actual workflow columns next to each Jira status. Resolve any unmapped statuses before importing, and match completed statuses to a Done column. Create a destination project first if you want to set up a new workflow.
5. Run the import, review the created, updated, and skipped counts, then open the board and check a few representative issues. Download the import report if you need to review the outcome with your team.

## Check what transferred

Jira Cloud descriptions keep their formatting: headings, lists, task lists, bold, italic, inline code, links, code blocks, tables, quotes, panels and expand sections. Mentions, emoji and status lozenges become text. Images and files embedded in a description are not copied; they show as *[Attachment in Jira]*. Jira Server and Data Center descriptions (wiki markup) are imported as their source text. Jira preview fetches up to 10,000 issues, subject to the request size limit. Imported issues keep their number when the destination project uses the same key as the source: Jira `KEY-340` becomes Kanbrix `KEY-340`, whatever order Jira returns the issues in. Issues whose key belongs to another project, or whose number is already taken in the destination, get the next number after the highest imported one. For an import you plan to repeat, use the same destination project and keep the original issue keys. Kanbrix uses source IDs to update previous imports in that project.

## People

Kanbrix imports each Jira issue's reporter and assignee and matches them to members of your workspace:

1. **By email.** When Jira shares a person's email, it must equal a member's email (ignoring case). A person with an email but no matching member is not matched; Kanbrix does not guess by name. Jira Cloud only shares an email address when the person allows it.
2. **By name.** When Jira hides the email, a display name that matches exactly one member (ignoring case) is used. If two members have the same name, the person counts as no match. The preview lists these under *Matched by name* so you can check them.
3. **No match.** The reporter falls back to the person running the import, and the issue description starts with an *Originally reported by Jane Doe in Jira* note. The assignee is left unassigned. A description that is plain text (Jira Server and Data Center wiki markup) stays plain text: the note is added as a line of Markdown in front of it and the text itself is not changed.

Before you import, the preview shows a warning such as *2 people from Jira could not be matched to a workspace member*. It groups them under *No matching member* (with their email), *Email hidden by Jira* (Jira did not share an email, and either no member or more than one member has that name) and *Matched by name*. Use **Invite people** (it opens the Members page in a new tab) to add the missing people. Once they have joined, meaning they accepted the invitation, run **Fetch & Preview Tickets** and the import again: because Kanbrix uses source IDs to update previous imports, a re-import replaces the fallbacks with the right reporter and assignee. People who have not accepted yet still count as not matched. Jira shortens long comment lists in search results, so the warning can miss someone who only commented on a heavily commented issue.

![Example Kanbrix destination board with Backlog, To Do, In Progress, In Review, and Done columns](screenshots/kanban-board.png)

[Kanbrix integration documentation](https://github.com/toozuuu/kanbrix#syncing-from-jira-github-linear--git-webhooks)
