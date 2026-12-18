# Import issues into Kanbrix (Jira, Forgejo/Gitea, GitHub, Linear & CSV/JSON)

Try the migration with one project first. Kanbrix previews the issues and lets you map source statuses to the columns on your destination board. Since **v1.3.0**, **Settings → Integrations** supports direct imports from **Jira**, **Forgejo / Gitea** (including Codeberg), **GitHub**, **Linear**, and **CSV / JSON** exports — plus a one-click **Load sample project** option that seeds a full Kanbrix + Forge+ showcase (issues, sprints, docs, live Git repo, PR, CI runs, and registry packages).

## Preview and import

1. [Install Kanbrix](DEPLOYMENT.md) and sign in as a workspace owner or admin.
2. Choose **Import from Jira** from the first dashboard or open **Settings → Integrations** and select **Jira**, **Forgejo / Gitea** (enter your instance URL such as `https://codeberg.org`, API token, and `owner/repo`), **GitHub**, **Linear**, or **CSV / JSON File**.
3. For a direct connection, enter your Jira site URL and credentials for an account that can read the source issues. Preview the project before importing.
4. For a direct Jira connection, choose a destination project. Kanbrix shows its actual workflow columns next to each Jira status. Resolve any unmapped statuses before importing, and match completed statuses to a Done column. Create a destination project first if you want to set up a new workflow.
5. Run the import, review the created, updated, and skipped counts, then open the board and check a few representative issues. Download the import report if you need to review the outcome with your team.

## Check what transferred

Jira Cloud descriptions keep their formatting: headings, lists, bold, italic, underline, strikethrough, highlight, subscript and superscript, inline code, links, code blocks, tables (including merged cells; a table wider than 1,000 columns or covering more than 20,000 cells keeps its text but not its merged cells), quotes, panels and expand sections. Action items become checklists that you can tick in the editor. Image captions are kept as italic text under the image. Mentions and emoji become text, and status lozenges become inline code. Text colours and panel colours are not kept. Images and files attached to Jira are not copied; they show as *[Attachment in Jira]*. An image that Jira only links to by URL becomes a link to that URL instead of an embedded image. Jira Server and Data Center descriptions (wiki markup) are imported as their source text.

Jira preview fetches up to 10,000 issues. The import sends the previewed issues in one request of at most 32 MiB. Imported issues keep their number when the destination project uses the same key as the source: Jira `KEY-340` becomes Kanbrix `KEY-340`, whatever order Jira returns the issues in. Issues whose key belongs to another project, or whose number is already taken in the destination, get the next number after the highest imported one. For an import you plan to repeat, use the same destination project and keep the original issue keys. Kanbrix uses source IDs to update previous imports in that project.

## People

Kanbrix imports each Jira issue's reporter and assignee and matches them to members of your workspace:

1. **By email.** When Jira shares a person's email, it must equal a member's email (ignoring case). A person with an email but no matching member is not matched; Kanbrix does not guess by name. Jira Cloud only shares an email address when the person allows it.
2. **By name.** When Jira hides the email, a display name that matches exactly one member (ignoring case) is used. If two members have the same name, the person counts as no match. The preview lists these under *Matched by name* so you can check them.
3. **No match.** The reporter falls back to the person running the import, and the issue description starts with an *Originally reported by Jane Doe in Jira* note. Comment authors fall back the same way (see [Comments](#comments)). The assignee is left unassigned. A description that is plain text (Jira Server and Data Center wiki markup) stays plain text: the note is added as a line of Markdown in front of it and the text itself is not changed.

Before you import, the preview shows a warning such as *2 people from Jira could not be matched to a workspace member*. It groups them under *No matching member* (with their email), *Email hidden by Jira* (Jira did not share an email, and either no member or more than one member has that name) and *Matched by name*. Use **Invite people** (it opens the Members page in a new tab) to add the missing people. Once they have joined, meaning they accepted the invitation, run **Fetch & Preview Tickets** and the import again: because Kanbrix uses source IDs to update previous imports, a re-import replaces the fallbacks with the right reporter and assignee. People who have not accepted yet still count as not matched. Jira shortens long comment lists in search results, so the warning can miss someone who only commented on a heavily commented issue.

## Comments

After the issues are imported, Kanbrix copies the Jira comments of every issue that was created or updated. Skipped issues are not touched. Comments are copied from Jira Cloud only. For Jira Server and Data Center, the issues are imported without their comments, and the import page and report say that comments are excluded. The copy runs from the same page, a few issues at a time, and shows progress such as *Copying comments: 12 / 40 issues*. Kanbrix only copies comments onto an issue that was imported from that same Jira issue; a manually created issue, or one imported from another Jira site, is refused. **Keep this tab open until copying finishes**: closing it stops the copy. If Jira rate limits the requests, Kanbrix waits for the time Jira asks for (at most 60 seconds) and tries again, up to five times per request. Kanbrix reads a thread whole or not at all: if it cannot read every comment of an issue (more than 10,000 comments, more than 64 MiB of comment text, a single comment too large to read, or Jira returning fewer or repeated comments), none of that issue's comments are written or removed, and it shows up under the failures below. Large threads are read in smaller pages automatically. If Jira rate limits a page after the first one, Kanbrix waits for it (at most 10 seconds each, 3 times for one page and 20 seconds in all) and asks for the same page again instead of starting the thread over; a longer wait is reported to the page as before.

- **Authors.** A comment is attributed to the workspace member who matches its Jira author, using the same rules as [People](#people). When nobody matches, or Jira does not name an author, the comment is attributed to the person running the import and starts with an *Originally by Jane Doe in Jira* note.
- **Dates.** Each comment keeps its Jira created and updated times.
- **Restricted comments.** A comment that is restricted to a role or group in Jira, or marked internal in a service desk (`jsdPublic: false`), is not copied, because everyone who can see the issue in Kanbrix could read it. If an earlier import already copied a comment that has since become restricted in Jira, Kanbrix deletes that copy. The import status says how many restricted comments were left out, and the downloaded import report lists them per issue under `restricted_comments`, for example `{"issue_key": "KEY-12", "count": 2}`.
- **Deleted or no longer visible comments.** After a complete read, Kanbrix removes the copies of comments that Jira no longer returns, whether they were deleted in Jira or are no longer visible to the account whose token you use. This applies only to comments that were copied from Jira; comments you wrote in Kanbrix are never touched. If Jira has no comments left on an issue, all its copied comments are removed. If the read is incomplete, nothing is removed: a read counts as complete only when the number of distinct comments reaches the highest total Jira reported, so a later page that reports a lower total, none or no comments cannot end it early. The import status says how many comments were removed (*2 comments that Jira no longer returns were removed.*), and the downloaded report lists them per issue under `removed_comments`, for example `{"issue_key": "KEY-12", "count": 2}`. A comment that Jira returns without any content, for example after its text was deleted, is not copied and an earlier copy of it is removed; these are listed under `empty_comments` in the same form.
- **No side effects.** Copied comments do not send notifications, mentions or webhook events.
- **Re-runs.** Kanbrix identifies each comment by its Jira ID, so running the import again updates the comments it copied before instead of adding duplicates. Changes you made to those comments in Kanbrix are overwritten by the Jira text, and a copied comment you deleted in Kanbrix comes back.
- **Failures.** If an issue's comments cannot be copied, the import status says how many issues are affected, and the downloaded import report lists them under `content_failures` with the issue key and the reason, for example `{"issue_key": "KEY-12", "error": "..."}`. Run the import again to retry them.

Copying stops when you leave the page: nothing new is requested, no message is shown and the token is dropped. Run the import again to finish; comments that were copied are not duplicated.

Your Jira API token is only kept in the page while you work with the preview. Fetch & Preview Tickets again if you reload the page.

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
