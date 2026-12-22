# Import issues into Kanbrix (Jira, Forgejo/Gitea, GitHub, Linear & CSV/JSON)

Try the migration with one project first. Kanbrix previews the issues and lets you map source statuses to the columns on your destination board. Since **v1.3.0**, **Settings → Integrations** supports direct imports from **Jira**, **Forgejo / Gitea** (including Codeberg), **GitHub**, **Linear**, and **CSV / JSON** exports — plus a one-click **Load sample project** option that seeds a full Kanbrix + Forge+ showcase (issues, sprints, docs, live Git repo, PR, CI runs, and registry packages).

## Preview and import

1. [Install Kanbrix](DEPLOYMENT.md) and sign in as a workspace owner or admin.
2. Choose **Import from Jira** from the first dashboard, or open **Settings → Integrations** and select **Jira**, **Forgejo / Gitea**, **GitHub**, **Linear**, or **CSV / JSON File**.
3. For Jira, follow [Import a Jira project](#import-a-jira-project).
4. For the other sources, enter the connection details (for Forgejo / Gitea your instance URL such as `https://codeberg.org`, an API token and `owner/repo`) and press **Fetch & Preview Tickets**, or choose a file. Choose a destination, check the status mapping, and press **Sync N Tickets to Kanbrix**. Then check the counts and download the import report if you need it.

## Import a Jira project

The import goes in steps. Kanbrix saves how far it is after each step, so you can close the page and continue later. A project with 80,000 issues is imported the same way as one with 80.

1. **Connect.** Enter your Jira site URL, your email, an API token and the project key (such as `KEY`). The account must be able to read the issues. The site must be approved for the workspace. Press **Fetch & Preview Tickets**.
2. **Read.** Kanbrix reads the project and shows how far it is (*Reading Jira: 12,300 of about 80,000 issues*). Nothing is imported yet.
3. **Review.** You see the number of issues, each status with its number of issues, the people who could not be matched (see [People](#people)), the attachments and sprints, and a sample of the issues. Choose a destination project; create one first if you want a new workflow. Choose a column for each Jira status, and map finished statuses to a Done column. Set [Keep Jira IDs](#keep-jira-ids), **Import attachments** (see [Attachments](#attachments)) and **Import sprints** (see [Sprints](#sprints)).
4. **Import.** Press **Sync N Tickets to Kanbrix**. Kanbrix numbers the issues (*Preparing: numbering the issues*) and then imports them. They appear on the board while the import goes on. Keep the page open until it is done. If you close it, you can continue later.
5. **Check.** The page shows how many issues were created, updated, skipped and failed, and what could not be copied. **Download import report** gives the details. Open the board and check a few issues.

### While the import runs

- **Closing the page.** What is imported stays in Kanbrix. The browser warns you before the tab is closed during the import. Work that the server has already begun may still finish; when it was the last of it, you find the import under **Recent imports**.
- **The token.** Your Jira API token is never saved. The open page holds it and drops it when you leave the page, when the import finishes, when you stop it, and when Jira refuses it. If Jira stops accepting it during an import, the page asks for a new one.
- **Waiting.** When Jira asks Kanbrix to slow down, the page counts down the time (*Jira asks us to slow down. Continuing in 45 seconds.*). When Jira or Kanbrix does not answer, the page waits 2, 4, 8, 16 and 30 seconds and tries again. After the sixth failure in a row it stops, and **Continue** tries again.
- **What Jira cannot deliver.** When reading a long comment thread or downloading a file fails, Kanbrix tries up to three times, at least a minute apart, while the rest goes on. Then it counts as failed. A failure that another try would not change counts at once, for example a file that Jira no longer has, that is larger than 100 MiB or that arrives only in part, and a thread that is gone from Jira or over a size limit. When only work to try again is left, the page says *Trying again what Jira could not deliver. This can take a few minutes.*
- **A column that is gone.** If a mapped column is deleted during the import, the page stops and lets you choose another column for each status that had it. Then it goes on.
- **An archived destination.** If the destination project is archived during the import, the page stops. Restore the project and press **Continue**, or press **Stop import**.
- **The destination project.** During a large import, creating an issue in it can take some seconds. API clients get 409 from `POST /sync/import` into it while an import is putting issues into it, also when its page is closed.

### Continue, stop or retry

- **Continue.** **Unfinished imports**, below the form, lists every open import of the workspace, such as *KEY (example.atlassian.net) into "Example project": 12,300 of 80,000 imported. Opened about 3 hours ago, started by Jane Doe.* Press **Continue** and enter your email and token. The page says which site the token is sent to; check it when the workspace has more than one approved site. Any workspace admin who may manage integrations can continue with their own token. Before you use another account, read about [comments it cannot see](#comments). Issues that are already imported are not imported again.
- **Stop.** **Stop import** asks first. Imported issues stay in Kanbrix. The other issues, and the long comment threads, files and sprints that are still to come, are not imported. Numbers reserved for them stay unused. A stopped import cannot be continued; to pause, close the page instead.
- **Recent imports.** The page lists up to ten imports of the last 30 days that finished or were stopped. **Show result** opens one again, with its report.
- **Retry what failed.** When issues, long comment threads, files or sprints failed, this button on the result tries them again. Enter your token again, check the review and press **Import N tickets**, or **Try again** when no issue is left to import. The destination, **Keep Jira IDs** and **Import sprints** stay as they were. You can change **Import attachments**. Sprints that were imported stay as they are.
- **A new import.** **Fetch & Preview Tickets** reads all of Jira again and updates every issue. Use it to pick up what changed in Jira. An issue that is created or changed in Jira after the reading began may be missing from an import, or be in it as it was.

### Good to know

- **Archived issues.** The import does not change an issue that is archived in Kanbrix. It counts as skipped, and the report gives the reason.
- **Quiet imports.** An import on this page does not fire webhooks, run automations or send notifications, also not for comments and mentions. Issue history and open boards are still updated. This does not hold for the single import of the API (`POST /sync/import`).
- **What is kept.** So that you can continue an import and download its report, Kanbrix saves:
  - the Jira site and project, who read and started the import, and your choices;
  - for each issue: its Jira ID, key, title, issue type, status and sprint IDs, the number and size of its files, the planned number and the number of its key when that one was taken, the result, the reason and error texts, numbers of comments, and the names of removed files;
  - for each file: its Jira ID, name, size, type and result, also when it was left out or removed;
  - for each sprint: its name, goal, dates and state;
  - until the import ends: the names, emails and account IDs of Jira people, a hash of the email you log in to Jira with, the names of the files that comments embed, and for some issues the IDs and names of all their files.

  Descriptions, comment texts and your token are not saved there. Kanbrix deletes imports that ended more than 30 days ago when the next one is created, so download a report you need in time. Only workspace admins who may manage integrations see the imports of their workspace.

## Keep Jira IDs

The review shows a **Keep Jira IDs** checkbox, which is ticked by default.

- **Ticked.** A new issue gets the number of its Jira key when the destination project uses the same key and the number is free: Jira `KEY-340` becomes Kanbrix `KEY-340`, whatever order Jira returns the issues in. Issues whose key belongs to another project, or whose number is above 1,000,000,000, are numbered after the highest number that the destination has used so far or that the import asks for.
- **Unticked.** New issues are numbered in import order, after the highest number the destination has used so far.

API clients set this with `keep_source_ids`; leaving it out is the same as sending `true`. The single import of the API takes at most 10,000 issues in a Jira preview and 32 MiB in a request, and its `number_collisions` have no `source_key` and `issue_key`.

**When a number is taken**, for example by an issue created in Kanbrix, the new issue gets the next free number after the highest one that the destination has used so far or that the import asks for. The number of an issue that was moved to another project counts as taken too, because links and commits may still name its old key. The result says how many issues this happened to (*1 issue got another number because its own was already in use.*), and the import report lists them under `number_collisions`:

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

`source_key` is the key in Jira, `issue_key` the key the import gave the issue (a later renumbering does not change the report), and `row` its position among the issues that were read, starting at 1. Unticking the option produces no collisions.

**Numbers never move.** Existing issues keep theirs during an import, because links, commits and pull requests refer to them. This includes issues imported before: they keep the number they have, also when it differs from their Jira key and that number is free. After a collision, a Git event for `KEY-340` goes to the issue that has `KEY-340` in Kanbrix, which is not the imported one, so refer to the imported issue by its new key. If the issue that had `KEY-340` was moved to another project, the event updates no issue. To put imported issues on their Jira numbers afterwards, see [Renumber to Jira IDs](#renumber-to-jira-ids).

## Renumber to Jira IDs

Run this once, after the last import and before your team switches to Kanbrix. It puts the issues imported from Jira on the number they have in Jira.

While a team still works in Jira, Kanbrix mirrors it through repeated imports. An issue created in Kanbrix in that time takes a number that Jira hands out later. The Jira issue then gets another number, and the later Jira issues shift. An import never moves existing issues, so this repair is a separate step.

The import page shows it. When issues of the destination project are off their Jira number, a line says how many:

- in the review, below the button that starts the import, as soon as you choose the destination;
- below the result, when the import has finished.

When all numbers are right, there is nothing to see. To come back to it later, press **Show result** on a finished import while **Recent imports** still lists it (no token needed), or read the project again and choose the destination. Renumbering needs the Owner or Admin role and the manage integrations permission.

Kanbrix does not renumber a project while an import is putting issues into it, also when its page is closed. Finish or stop that import first. Renumbering through the API below needs no fetched preview and no Jira token.

**Before you start,** choose a quiet moment. Creating issues in the project, and editing the issues that move, waits until the renumbering is done. Afterwards, ask everyone to reload Kanbrix: an open issue window keeps showing the old key.

1. Select **Show** next to the line. Kanbrix lists every issue that would get another number. Nothing is changed yet.
2. Read the list. **Download list** saves all of it as `KEY-renumbering.json`, also after the renumbering. The screen shows the first 100 issues.
3. Select **Renumber N issues** to carry out exactly that list, or **Cancel** to change nothing.

**Which issues move:**

- Only an issue whose Jira key has this project's key claims a number. `KEY-523` in project `KEY` claims 523, but `OLD-12` in project `KEY` claims nothing.
- An issue that claims a number moves to it when it has another number now. The list says *Matches Jira*.
- An issue that stands on such a number without claiming it makes room. It gets a number that the project has never used, and the list says *Makes room*.
- When two issues claim the same number, for example because they were imported from two Jira sites, the one already on that number keeps it. Otherwise the one with the lower current number keeps it. The other one stays where it is, unless it stands on a number that another Jira issue needs; then it makes room like any other. The opened list says how many issues are in this situation, and the download names them under `conflicts`. When nothing has to move, only the API shows them.
- Every other issue stays, including issues that have no recorded Jira source.

A number that an issue gives up is free again, so the next import gives it to the Jira issue it belongs to. The counter for new issues never goes down: they are numbered after the highest number handed out so far.

**Older commits, pull requests and emails.** When a key has changed hands, a reference to it updates the issue that has the key now only if the reference was written after the change:

- A commit is dated by its own timestamp. A pull request is dated by when it was created. In a pull request in Kanbrix, a key that an edit adds is dated by that edit.
- An event without a date, such as a script that sends only a title and `merged`, updates no issue whose number changed hands.
- An email has no date, and a reply can carry an old subject. An email whose subject names such a key becomes a new issue, also later on.

The answer of the Git webhook lists the keys it did not trust under `ambiguous_issues`, next to `linked_issues`.

A pull request in Kanbrix that was linked to an issue before the renumbering stays linked to that issue, and still closes it.

Known limits:

- A merge or squash commit of an older pull request gets a new date, and it often repeats the old title. A rebase gives an old commit message a new date too. The push that carries such a commit can then add a comment to the issue that has the key now. A push event never changes a status.
- A pull request on GitHub or another Git host does not say when its title was edited. A key added to its title after the renumbering is therefore not trusted when the pull request was opened before it.
- A pull request opened after the renumbering counts as new, also when its branch or commits are older. If its title still names an old key, merging it can close the wrong issue. Merge open work first, or correct the key before you open the pull request. A pull request in Kanbrix keeps the links it got when it was opened, also after you edit its title or description.

**No undo.** Renumbering cannot be undone. Keep the downloaded list if you need a record of what changed.

The API has two calls for the same address, `/api/v1/workspaces/{workspace}/projects/{project}/renumber`:

- `GET` returns the list as a preview: `project_key`, `plan_id`, `moves` (each with `issue_id`, `title`, `external_id`, `from`, `to` and `reason`) and `conflicts`. It writes nothing.
- `POST` with `{"plan_id": "..."}` carries out the moves of that preview and returns them. While an import run into the project is importing, `POST` returns 400 (`An import into this project has not finished. Finish or stop it, then renumber.`) and writes nothing. If the list of moves would be different by now, `POST` returns 409 and writes nothing. Check the numbers again.

A large project takes time. 80,000 issues took under two minutes in a test. If you run your own proxy in front of Kanbrix, let the renumber call take that long. When a status of 500 or higher comes back, or the connection breaks, the renumbering may still have been carried out. Check the numbers before you try again.

## Check what transferred

Jira Cloud descriptions keep their formatting: headings, lists, bold, italic, underline, strikethrough, highlight, subscript and superscript, inline code, links, code blocks, tables (including merged cells; a table wider than 1,000 columns or covering more than 20,000 cells keeps its text but not its merged cells), quotes, panels and expand sections. Action items become checklists that you can tick in the editor. Image captions are kept as italic text under the image. Mentions and emoji become text, and status lozenges become inline code. Text colours and panel colours are not kept. Images and files embedded in a description are copied when **Import attachments** is on (see [Attachments](#attachments)). An image that Jira only links to by URL becomes a link to that URL instead of an embedded image. Jira Server and Data Center descriptions (wiki markup) are imported as their source text.

For an import you plan to repeat, use the same destination project and keep the original issue keys. Kanbrix uses source IDs to update previous imports in that project.

## People

Kanbrix imports each Jira issue's reporter and assignee and matches them to members of your workspace:

1. **By email.** When Jira shares a person's email, it must equal a member's email (ignoring case). A person with an email but no matching member is not matched; Kanbrix does not guess by name. Jira Cloud only shares an email address when the person allows it.
2. **By name.** When Jira hides the email, a display name that matches exactly one member (ignoring case) is used. If two members have the same name, the person counts as no match. The review lists these under *Matched by name* so you can check them.
3. **No match.** The reporter falls back to the person running the import, and the issue description starts with an *Originally reported by Jane Doe in Jira* note. Comment authors fall back the same way (see [Comments](#comments)). The assignee is left unassigned. A description that is plain text (Jira Server and Data Center wiki markup) stays plain text: the note is added as a line of Markdown in front of it and the text itself is not changed.

Before you import, the review shows a warning such as *2 people from Jira could not be matched to a workspace member*. The number counts everyone, also when the list is long: it shows the first people and **Show more people** loads the next page. It groups them under *No matching member* (with their email), *Email hidden by Jira* (Jira did not share an email, and either no member or more than one member has that name) and *Matched by name*. Use **Invite people** (it opens the Members page in a new tab) to add the missing people. People who have joined, meaning they accepted the invitation, before you press the **Sync** button are matched; **Check again** loads the list again. If the check fails, the page says so; you can try it again or start without it. A later import replaces the fallbacks with the right reporter and assignee. People who have not accepted yet still count as not matched. Jira shortens long comment lists in search results, so the warning can miss someone who only commented on a heavily commented issue.

## Comments

Kanbrix copies the Jira comments of every issue that the import creates or updates. Skipped issues are not touched. Comments are copied from Jira Cloud only; for Jira Server and Data Center the page and the report say that they are left out. An issue with fewer than 20 comments gets them together with the issue. Longer threads are read after the issues, and the page shows a bar for them (*Long comment threads: 8 of 20*). Comments and files are only copied onto an issue that was imported from that same Jira issue.

Kanbrix reads a thread whole or not at all. If it cannot read every comment of an issue (more than 10,000 comments, more than 64 MiB of comment text, a single comment too large to read, or Jira returning fewer or repeated comments), none of that issue's comments are written or removed. The issue stays created or updated and counts as one that could not get all its comments (see **Failures** below). If Jira rate limits the reading of a long thread, Kanbrix waits and asks for the same page again.

- **Authors.** A comment is attributed to the workspace member who matches its Jira author, using the same rules as [People](#people). When nobody matches, or Jira does not name an author, the comment is attributed to the person running the import and starts with an *Originally by Jane Doe in Jira* note.
- **Dates.** Each comment keeps its Jira created and updated times.
- **Restricted comments.** A comment that is restricted to a role or group in Jira, or marked internal in a service desk (`jsdPublic: false`), is not copied, because everyone who can see the issue in Kanbrix could read it. If an earlier import already copied a comment that has since become restricted in Jira, Kanbrix deletes that copy and copies of its files (see [Copies of content that became restricted](#copies-of-content-that-became-restricted)). The result says how many restricted comments were not copied, and the import report lists them per issue under `restricted_comments`, for example `{"issue_key": "KEY-12", "count": 2}`.
- **Deleted or no longer visible comments.** Take care when you import again, or continue an import, with another account: comments that it cannot see are removed from Kanbrix. After a complete read that writes the comments, Kanbrix removes the copies of comments that Jira no longer returns, whether they were deleted in Jira or are no longer visible to the account whose token you use. This applies only to comments that were copied from Jira; comments you wrote in Kanbrix are never touched. If Jira has no comments left on an issue, all its copied comments are removed. If the read is incomplete, nothing is removed: a read counts as complete only when the number of distinct comments reaches the highest total Jira reported, so a later page that reports a lower total, none or no comments cannot end it early. The result says how many comments were removed (*2 comments that Jira no longer returns were removed.*), and the report lists them per issue under `removed_comments`, for example `{"issue_key": "KEY-12", "count": 2}`. A comment that Jira returns without any content, for example after its text was deleted, is not copied and an earlier copy of it is removed; these are listed under `empty_comments` in the same form.
- **Retry what failed.** It writes the comments of the issues whose comments failed. For an issue where only a file failed, it reads the comments again but writes none: it only removes [what is restricted now](#copies-of-content-that-became-restricted), and a comment that Jira no longer returns stays.
- **Importing again.** Kanbrix identifies each comment by its Jira ID, so importing again updates the comments it copied before instead of adding duplicates. Changes you made to those comments in Kanbrix are overwritten by the Jira text, and a copied comment you deleted in Kanbrix comes back.
- **Failures.** The result says how many issues are affected (*2 issues could not get all their comments. See the import report for details.*), and the report lists them under `content_failures` with the issue key and the reason, for example `{"issue_key": "KEY-12", "error": "..."}`. Use **Retry what failed**.

## Attachments

For Jira Cloud, when the project has attachments, the review shows an **Import attachments (N files, X MB)** checkbox. It is ticked by default. After the issues and comments, Kanbrix downloads the files from Jira and stores them on the matching issues (*Files: 100 of 1,000*). A failed file does not stop the others.

The files of an issue are those Jira listed when the issue was imported. A file added later comes with the next import; one that was deleted meanwhile is listed as a failure. If a file is added to a restricted comment while the import runs, files of that issue that are not used in the description or a public comment can be left out too; the next import copies them. A file of an issue that has moved to another Jira project is not copied.

- **Embedded media.** Images and videos embedded in a description or comment are linked by filename: the `[Attachment in Jira: filename]` placeholder is replaced by the copied file. Other embedded files become links, and so do SVG files and other types that Kanbrix never shows inline. Media without a filename keep the plain `[Attachment in Jira]` placeholder.
- **Files of restricted comments.** A file that is embedded in a restricted comment is not copied, because everyone who can see the issue in Kanbrix could download it. This applies to files whose name occurs in a restricted comment and in no public comment and not in the description. If several files of the issue share such a name, all of them are left out, even when one is also used in a public comment, because the name cannot tell them apart. The result says how many files were not copied (*2 files of restricted comments were not copied.*), and the report lists them under `restricted_files`, for example `{"issue_key": "KEY-12", "files": ["plan.pdf"]}`. Kanbrix recognises such a file only by being embedded in the comment: a file that is attached next to a restricted comment without being embedded cannot be recognised and is copied like any other file of the issue. If a restricted comment embeds a file that has no name, or a name that matches none of the issue's files (people can change that text in Jira), Kanbrix cannot tell which file it is; then no file of that issue is copied unless its name is used in the description or in a public comment and no other file of the issue has the same name, and the others are listed as left out. If that text was changed to the exact name of another file of the same issue, Kanbrix takes it for that other file and copies the one that is really embedded: the text is all Jira gives. Images that are only linked from another site (external media) are not files of the issue and count neither way. If the comments of an issue could not be read, its files are not copied and a failure says so (*The comments of this issue could not be read, so its files were not copied*); use **Retry what failed**.
- **Same filename.** When an issue has several files with the same name, the first placeholder of that name (the description first, then the comments by creation time) belongs to the first listed file, the second to the second, and so on. If a file cannot be copied, its placeholder stays as text and a later import fills it; the other files keep their places. A placeholder without a file of its own stays as text. Kanbrix cannot count placeholders in comments it did not copy (restricted comments, for example), so an issue with several files of the same name and such comments can end up with a link at the wrong position; the placeholders of a name used by one file are never affected.
- **Renamed by Jira.** When a name is already taken, Jira stores the new file as `name (long ID).ext`, while the text keeps `name.ext`. Kanbrix treats such a file as one with the original name. A placeholder with the full name belongs to that file alone and never takes the place of a file with the original name, whatever order the files are copied in.
- **Comments.** Files added in comments are covered too, and their placeholders in the imported comments are linked the same way.
- **Stored name and type.** A file is stored under the last part of its Jira filename (any folder path is dropped) and keeps the content type Jira served, else the type it listed, else the one its extension suggests.
- **Importing again.** Files that were already copied are skipped, so nothing is duplicated. With the box unticked, descriptions and comments are imported again with their placeholders, and the files already copied stay on the issue, except those removed because they became restricted. Tick the box and import once more to link them.
- **Size limit.** Files larger than 100 MiB are not copied and are listed as failures.
- **Failures.** The result says how many files could not be copied (*3 files in 2 issues could not be copied. See the import report for details.*). The report lists them under `content_failures`, for example `{"issue_key": "KEY-12", "error": "diagram.png: ..."}`. Use **Retry what failed** to retry them. A file that Jira lists without a usable id, or lists twice with different data (then none of its entries is copied), is listed there too (*Jira gave no id for this file*, *Jira listed this file twice with different data*).
- **Jira Cloud only.** Like comments, attachments are copied from Jira Cloud only. For Jira Server and Data Center the review does not list attachments and the checkbox is not shown. When the box is unticked, the report lists `attachments` under `excluded_fields`.

## Copies of content that became restricted

Every time an import has read all comments of an issue, also in **Retry what failed**, it removes the copies made earlier of comments and files that are restricted now.

- **Files.** A removed file disappears from the issue and its link stops working, also when **Import attachments** is unticked. Files uploaded in Kanbrix are never removed. A file that is also used in the description or a public comment stays, under the same rule as for copying: several files with one name cannot be told apart, so then all of them go. A file that Jira no longer lists still counts, under the name it is stored under. The result says how many files were removed (*2 files copied earlier were removed because they are now in restricted comments.*), and the report lists them under `removed_files`, for example `{"issue_key": "KEY-12", "files": ["plan.pdf"]}`. A removed file is copied again only when Jira still lists it, **Import attachments** is ticked and the rule for copying allows it.
- **The list of files.** To know which file a restricted comment embeds, Kanbrix needs Jira's list of the issue's files. If it cannot read the list of a long thread, nothing of the thread changes and its comments count as failed. In the rare case that Jira gives no list at all, all copies on that issue are removed when a restricted comment embeds a file.
- **Broken pictures.** After **Retry what failed**, or an import continued with another account, a description or comment can show a broken picture where a file was removed, until the next import writes the text again.

A copy can stay in Kanbrix when:

- the account of your token cannot see the restricted comment. Its files are then not recognised. An import that writes the comments removes the copy of the comment itself, because Jira no longer returns it;
- the issue was skipped or failed, for example because it is archived in Kanbrix or has another key in Jira now, or its project is archived;
- the comments of the issue could not be read, or the import was stopped before it read them;
- **Retry what failed** did not read the comments: it reads them only for issues where comments or files failed, and for a failed file only with **Import attachments** ticked;
- the comment or file was restricted after the import read the comments;
- the site is Jira Server or Data Center, where the import reads no comments.

What to do: run the import again with an account that sees restricted comments, or delete the file or comment in Kanbrix. A file deleted in Kanbrix is copied again by a later import that does not recognise it as restricted, while **Import attachments** is ticked.

## Sprints

A Jira import brings over every sprint its issues were in, including completed ones, with their name, goal, dates and state. Issues are placed as Jira places them:

- An issue in an active or future sprint goes to that sprint.
- A finished issue without one stays in the last completed sprint it was in. An issue counts as finished when you map its status to a Done column.
- An unfinished issue that was only in completed sprints goes to the backlog.

The first import that brings sprints sets the **Active sprint** filter on the default board, if one of them is running and the board has no filters yet. The filter follows whichever sprint is running; choose **All sprints** or a single sprint on the board to see more.

Untick **Import sprints** before importing to leave sprints out. Sprints already in the project then stay as they are. The choice is also there when Jira has no sprints any more but says that issues are in none (*Import sprints (none in Jira)*): ticked, those issues leave the sprints that an earlier import put them in.

Import again into the same project to update sprints, or to add them to a project that was imported without them. Jira's sprint names, goals, dates and states then replace those of the imported sprints. When a sprint turns out to be completed in Jira, its unfinished issues go to the backlog, including any you added in Kanbrix. Sprints you created in Kanbrix stay as they are, and an issue only leaves one when Jira has a sprint for it.

Kanbrix keeps one sprint per issue, so earlier sprints of an issue are not recorded, and reports on completed sprints only count the issues that stayed in them. Sprints without any issue are not imported, nor are any for projects that have sprints turned off or by users who may not manage sprints.

![Example Kanbrix destination board with Backlog, To Do, In Progress, In Review, and Done columns](screenshots/kanban-board.png)

[Kanbrix integration documentation](https://github.com/toozuuu/kanbrix#syncing-from-jira-github-linear--git-webhooks)
