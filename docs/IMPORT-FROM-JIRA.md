# Import issues into Kanbrix (Jira, Forgejo/Gitea, GitHub, Linear & CSV/JSON)

Try the migration with one project first. Kanbrix previews the issues and lets you map source statuses to the columns on your destination board. Since **v1.3.0**, **Settings → Integrations** supports direct imports from **Jira**, **Forgejo / Gitea** (including Codeberg), **GitHub**, **Linear**, and **CSV / JSON** exports — plus a one-click **Load sample project** option that seeds a full Kanbrix + Forge+ showcase (issues, sprints, docs, live Git repo, PR, CI runs, and registry packages).

## Preview and import

1. [Install Kanbrix](DEPLOYMENT.md) and sign in as a workspace owner or admin.
2. Choose **Import from Jira** from the first dashboard or open **Settings → Integrations** and select **Jira**, **Forgejo / Gitea** (enter your instance URL such as `https://codeberg.org`, API token, and `owner/repo`), **GitHub**, **Linear**, or **CSV / JSON File**.
3. For a direct connection, enter your Jira site URL and credentials for an account that can read the source issues. Preview the project before importing.
4. For a direct Jira connection, choose a destination project. Kanbrix shows its actual workflow columns next to each Jira status. Resolve any unmapped statuses before importing, and match completed statuses to a Done column. Create a destination project first if you want to set up a new workflow.
5. Run the import, review the created, updated, and skipped counts, then open the board and check a few representative issues. Download the import report if you need to review the outcome with your team.

## Keep Jira IDs

A Jira import shows a **Keep Jira IDs** checkbox, which is ticked by default.

- **Ticked.** A new issue gets the number of its Jira key when the destination project uses the same key and the number is free: Jira `KEY-340` becomes Kanbrix `KEY-340`, whatever order Jira returns the issues in. Issues whose key belongs to another project, or whose number is above 1,000,000,000, are numbered after the highest number that the destination has used so far or that the import asks for.
- **Unticked.** New issues are numbered in import order, after the highest number the destination has used so far.

API clients set this with `keep_source_ids`; leaving it out is the same as sending `true`.

**When a number is taken**, for example by an issue created in Kanbrix, the new issue gets the next free number after the highest one that the destination has used so far or that the import asks for. The number of an issue that was moved to another project counts as taken too, because links and commits may still name its old key. The import status says how many issues this happened to (*1 issue got another number because its own was already in use.*), and the downloaded import report lists them under `number_collisions`:

```json
{
  "source_key": "KEY-340",
  "issue_key": "KEY-341",
  "row": 1,
  "external_id": "KEY-340",
  "issue_id": "6f1c2a9e-4b7d-4f0a-9c3e-2d8b5a1e7c40",
  "requested_number": 340,
  "assigned_number": 341
}
```

`source_key` is the key in Jira, `issue_key` the key the issue has in Kanbrix, and `row` its position among the previewed issues, starting at 1. The response of the import API has the same list without `source_key` and `issue_key`. Unticking the option produces no collisions.

**Numbers never move.** Existing issues keep theirs during an import, because links, commits and pull requests refer to them. This includes issues imported before: they keep the number they have, also when it differs from their Jira key and that number is free. After a collision, a Git event for `KEY-340` goes to the issue that has `KEY-340` in Kanbrix, which is not the imported one, so refer to the imported issue by its new key. If the issue that had `KEY-340` was moved to another project, the event updates no issue.

## Check what transferred

Jira Cloud descriptions keep their formatting: headings, lists, bold, italic, underline, strikethrough, highlight, subscript and superscript, inline code, links, code blocks, tables (including merged cells; a table wider than 1,000 columns or covering more than 20,000 cells keeps its text but not its merged cells), quotes, panels and expand sections. Action items become checklists that you can tick in the editor. Image captions are kept as italic text under the image. Mentions and emoji become text, and status lozenges become inline code. Text colours and panel colours are not kept. Images and files embedded in a description are copied when **Import attachments** is on (see [Attachments](#attachments)). An image that Jira only links to by URL becomes a link to that URL instead of an embedded image. Jira Server and Data Center descriptions (wiki markup) are imported as their source text.

Jira preview fetches up to 10,000 issues. The import sends the previewed issues in one request of at most 32 MiB. By default, imported issues keep their Jira number when it is free; see [Keep Jira IDs](#keep-jira-ids). For an import you plan to repeat, use the same destination project and keep the original issue keys. Kanbrix uses source IDs to update previous imports in that project.

## People

Kanbrix imports each Jira issue's reporter and assignee and matches them to members of your workspace:

1. **By email.** When Jira shares a person's email, it must equal a member's email (ignoring case). A person with an email but no matching member is not matched; Kanbrix does not guess by name. Jira Cloud only shares an email address when the person allows it.
2. **By name.** When Jira hides the email, a display name that matches exactly one member (ignoring case) is used. If two members have the same name, the person counts as no match. The preview lists these under *Matched by name* so you can check them.
3. **No match.** The reporter falls back to the person running the import, and the issue description starts with an *Originally reported by Jane Doe in Jira* note. Comment authors fall back the same way (see [Comments](#comments)). The assignee is left unassigned. A description that is plain text (Jira Server and Data Center wiki markup) stays plain text: the note is added as a line of Markdown in front of it and the text itself is not changed.

Before you import, the preview shows a warning such as *2 people from Jira could not be matched to a workspace member*. It groups them under *No matching member* (with their email), *Email hidden by Jira* (Jira did not share an email, and either no member or more than one member has that name) and *Matched by name*. Use **Invite people** (it opens the Members page in a new tab) to add the missing people. Once they have joined, meaning they accepted the invitation, run **Fetch & Preview Tickets** and the import again: because Kanbrix uses source IDs to update previous imports, a re-import replaces the fallbacks with the right reporter and assignee. People who have not accepted yet still count as not matched. Jira shortens long comment lists in search results, so the warning can miss someone who only commented on a heavily commented issue.

## Comments

After the issues are imported, Kanbrix copies the Jira comments of every issue that was created or updated. Skipped issues are not touched. Comments are copied from Jira Cloud only. For Jira Server and Data Center, the issues are imported without their comments, and the import page and report say that comments are excluded. The copy runs from the same page, a few issues at a time, and shows progress such as *Copying comments: 12 / 40 issues*, or *Copying comments and attachments: 12 / 40 issues* when attachments are being copied too. Kanbrix only copies comments onto an issue that was imported from that same Jira issue; a manually created issue, or one imported from another Jira site, is refused. **Keep this tab open until copying finishes**: closing it stops the copy. If Jira rate limits the requests, Kanbrix waits for the time Jira asks for (at most 60 seconds) and tries again, up to five times per request. Kanbrix reads a thread whole or not at all: if it cannot read every comment of an issue (more than 10,000 comments, more than 64 MiB of comment text, a single comment too large to read, or Jira returning fewer or repeated comments), none of that issue's comments are written or removed, and it shows up under the failures below. Large threads are read in smaller pages automatically. If Jira rate limits a page after the first one, Kanbrix waits for it (at most 10 seconds each, 3 times for one page and 20 seconds in all) and asks for the same page again instead of starting the thread over; a longer wait is reported to the page as before.

- **Authors.** A comment is attributed to the workspace member who matches its Jira author, using the same rules as [People](#people). When nobody matches, or Jira does not name an author, the comment is attributed to the person running the import and starts with an *Originally by Jane Doe in Jira* note.
- **Dates.** Each comment keeps its Jira created and updated times.
- **Restricted comments.** A comment that is restricted to a role or group in Jira, or marked internal in a service desk (`jsdPublic: false`), is not copied, because everyone who can see the issue in Kanbrix could read it. If an earlier import already copied a comment that has since become restricted in Jira, Kanbrix deletes that copy, and also removes copies of its files (see [Attachments](#attachments)). The import status says how many restricted comments were left out, and the downloaded import report lists them per issue under `restricted_comments`, for example `{"issue_key": "KEY-12", "count": 2}`.
- **Deleted or no longer visible comments.** After a complete read, Kanbrix removes the copies of comments that Jira no longer returns, whether they were deleted in Jira or are no longer visible to the account whose token you use. This applies only to comments that were copied from Jira; comments you wrote in Kanbrix are never touched. If Jira has no comments left on an issue, all its copied comments are removed. If the read is incomplete, nothing is removed: a read counts as complete only when the number of distinct comments reaches the highest total Jira reported, so a later page that reports a lower total, none or no comments cannot end it early. The import status says how many comments were removed (*2 comments that Jira no longer returns were removed.*), and the downloaded report lists them per issue under `removed_comments`, for example `{"issue_key": "KEY-12", "count": 2}`. A comment that Jira returns without any content, for example after its text was deleted, is not copied and an earlier copy of it is removed; these are listed under `empty_comments` in the same form.
- **No side effects.** Copied comments do not send notifications, mentions or webhook events.
- **Re-runs.** Kanbrix identifies each comment by its Jira ID, so running the import again updates the comments it copied before instead of adding duplicates. Changes you made to those comments in Kanbrix are overwritten by the Jira text, and a copied comment you deleted in Kanbrix comes back.
- **Failures.** If an issue's comments cannot be copied, the import status says how many issues are affected, and the downloaded import report lists them under `content_failures` with the issue key and the reason, for example `{"issue_key": "KEY-12", "error": "..."}`. Run the import again to retry them.

## Attachments

For Jira Cloud, when the preview contains attachments, the import panel shows an **Import attachments (N files, X MB)** checkbox. It is ticked by default; untick it to import without attachments. In the same pass that copies comments, Kanbrix downloads each issue's files from Jira, one request per file, and stores them on the matching Kanbrix issue. As with comments, files are only copied onto an issue that was imported from that same Jira site; a manually created issue, or one imported from another site, is refused. If Jira rate limits a request, only that request is retried (see [Comments](#comments)); a failed file never stops the issue's other files. For every request Kanbrix reads the issue's own attachment list from Jira and copies only files on it, with the name, size and type from that list: a file that is not attached to the issue in Jira is listed as a failure (*Not attached to this issue in Jira*), and an issue that was moved or renamed in Jira since the import is refused. Archived issues and projects are never changed.

- **Embedded media.** Images and videos embedded in a description or comment are linked by filename: the `[Attachment in Jira: filename]` placeholder is replaced by the copied file. Other embedded files become links, and so do SVG files and other types that Kanbrix never shows inline. Media without a filename keep the plain `[Attachment in Jira]` placeholder.
- **Files of restricted comments.** A file that is embedded in a restricted comment is not copied, because everyone who can see the issue in Kanbrix could download it. This applies to files whose name occurs in a restricted comment and in no public comment and not in the description. If several files of the issue share such a name, all of them are left out, even when one is also used in a public comment, because the name cannot tell them apart. The status line says how many files were left out, and the report lists them under `restricted_files`, for example `{"issue_key": "KEY-12", "files": ["plan.pdf"]}`. Kanbrix recognises such a file only by being embedded in the comment: a file that is attached next to a restricted comment without being embedded cannot be recognised and is copied like any other file of the issue. If a restricted comment embeds a file that has no name, or a name that matches none of the issue's files (people can change that text in Jira), Kanbrix cannot tell which file it is; then no file of that issue is copied unless its name is used in the description or in a public comment and no other file of the issue has the same name, and the others are listed as left out. If that text was changed to the exact name of another file of the same issue, Kanbrix takes it for that other file and copies the one that is really embedded: the text is all Jira gives. Images that are only linked from another site (external media) are not files of the issue and count neither way. If reading the comments of an issue does not finish, none of its files are copied in that run and a failure says so (*Files were not copied because the comments or the attachment list could not be read.*); run the import again.
- **Copies of files that became restricted.** After Kanbrix has read all comments of an issue, it removes copies made earlier of files that it would now leave out because of a restricted comment. They disappear from the issue and their links stop working, also when **Import attachments** is unticked. Files uploaded in Kanbrix are never removed. A file that is also used in the description or a public comment stays, under the same rule as for copying: several files with one name cannot be told apart, so then all of them go. A file that Jira no longer lists still counts, under the name it is stored under. The status line says how many files were removed (*2 files copied earlier were removed because they are now in restricted comments.*), and the report lists them under `removed_files`, for example `{"issue_key": "KEY-12", "files": ["plan.pdf"]}`. A removed file is copied again only when Jira still lists it, **Import attachments** is ticked and the rule for copying allows it.
- **How copies are checked, and what is missed.** When a restricted comment embeds a file and the issue has copied files, Kanbrix also reads the issue's attachment list from Jira. If that fails, the comments and files of the issue stay as they are and a failure says so; run the import again. If the issue had no copied files at that moment, but another import copies files to it while its comments are being written, and a restricted comment embeds a file, all copies on that issue are removed. Jira does not return a comment that the account of your token cannot see. Its files are not recognised, neither for copying nor for removing. Use an account that can see all comments. Deleting the file in Kanbrix is not enough: the next import with **Import attachments** ticked copies it again. Only issues that the run created or updated are checked. An issue that was skipped, or that has another key in Jira now, keeps its files.
- **Same filename.** When an issue has several files with the same name, the first placeholder of that name (the description first, then the comments by creation time) belongs to the first listed file, the second to the second, and so on. If a file cannot be copied, its placeholder stays as text and a later run fills it; the other files keep their places. A placeholder without a file of its own stays as text. Kanbrix cannot count placeholders in comments it did not copy (restricted comments, for example), so an issue with several files of the same name and such comments can end up with a link at the wrong position; the placeholders of a name used by one file are never affected.
- **Renamed by Jira.** When a name is already taken, Jira stores the new file as `name (long ID).ext`, while the text keeps `name.ext`. Kanbrix treats such a file as one with the original name. A placeholder with the full name belongs to that file alone and never takes the place of a file with the original name, whatever order the files are copied in.
- **Comments.** Files added in comments are covered too, and their placeholders in the imported comments are linked the same way.
- **Stored name and type.** A file is stored under the last part of its Jira filename (any folder path is dropped) and keeps the content type Jira served, else the type it listed, else the one its extension suggests.
- **Re-runs.** Files that were already copied are skipped, so running the import again does not add duplicates.
- **Unticking on a re-run.** Importing again with the box unticked re-imports the descriptions and comments with their placeholders; the files already copied stay on the issue, except those removed because they became restricted. Tick the box again and import once more to link them.
- **Size limit.** Files larger than 100 MiB are not copied and are listed as failures.
- **Failures.** A file that cannot be copied is listed in the downloaded import report under `content_failures`, for example `{"issue_key": "KEY-12", "error": "diagram.png: ..."}`, and counted in the import status. Run the import again to retry it. A file that Jira lists without a usable id, or lists twice with different data (then none of its entries is copied), is listed there too (*Jira gave no id for this file*, *Jira listed this file twice with different data*), and so is a file that Jira delivers incomplete, with fewer bytes than it lists or marked as a part (*Jira delivered only part of this file*): nothing of it is stored.
- **Jira Cloud only.** Like comments, attachments are copied from Jira Cloud only. For Jira Server and Data Center the preview does not list attachments and the checkbox is not shown. When the box is unticked, the report lists `attachments` under `excluded_fields`.

Copying stops when you leave the page: nothing new is requested, no message is shown and the token is dropped. Run the import again to finish; files and comments that were copied are not duplicated.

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
