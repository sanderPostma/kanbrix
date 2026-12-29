"""Exercise pilot onboarding, ticket work, import, and settings on a disposable stack."""
import json
import os
import re
from pathlib import Path
from uuid import uuid4
from playwright.sync_api import sync_playwright, expect

ORIGIN = os.environ.get("KANBRIX_BROWSER_TEST_ORIGIN", "http://localhost:5173")


def account(context, name):
    email = f"{uuid4()}@example.test"
    password = str(uuid4())
    response = context.request.post("/api/v1/auth/register", data={
        "email": email, "name": name, "password": password,
    })
    assert response.ok, response.status
    return email, password, context.request.get("/api/v1/auth/me").json()


def issue_edit_action(dialog, name):
    return dialog.locator("form > fieldset > header").get_by_role("button", name=name, exact=True)


def check_settings_tabs(page):
    geometry = """items => {
        const nav = items[0].closest('nav');
        const box = nav.getBoundingClientRect();
        return [box.width, items.map(item => {
            const {x, y, width} = item.getBoundingClientRect();
            return [x - box.x + nav.scrollLeft, y - box.y + nav.scrollTop, width].map(Math.round);
        })];
    }"""
    page.goto("/settings")
    settings = page.get_by_role("navigation", name="Settings sections")
    expect(settings.get_by_role("link", name="Integrations")).to_be_visible()
    links = settings.get_by_role("link")
    positions = links.evaluate_all(geometry)
    settings.get_by_role("link", name="System", exact=True).click()
    panel = page.get_by_role("heading", name="System information").locator("..")
    expect(panel).to_be_visible()
    assert panel.evaluate("el => getComputedStyle(el).animationName") == "none"
    assert links.evaluate_all(geometry) == positions

    settings.get_by_role("link", name="Organization").click()
    sections = page.get_by_role("navigation", name="Configuration sections")
    calendar = sections.get_by_role("button", name="Calendar")
    expect(calendar).to_be_visible()
    buttons = sections.get_by_role("button")
    positions = buttons.evaluate_all(geometry)
    calendar.click()
    sections.get_by_role("button", name="History").click()
    expect(page.get_by_role("heading", name="Revision history")).to_be_visible()
    expect(page).to_have_url(ORIGIN + "/settings?view=organization&section=History")
    assert buttons.evaluate_all(geometry) == positions
    page.go_back()
    expect(calendar).to_have_attribute("aria-current", "page")


def check_mobile_board(page, api, issue, stages):
    page.set_viewport_size({"width": 390, "height": 800})
    page.goto("/kanban")
    expect(page.get_by_role("button", name="List view")).to_have_attribute("aria-pressed", "true")
    expect(page.get_by_role("heading", name="Pilot")).to_be_visible()
    expect(page.get_by_role("button", name="New Issue", exact=True)).to_have_count(1)
    assert page.locator("main").evaluate("el => el.scrollWidth <= el.clientWidth")

    page.get_by_role("button", name=re.compile(r"^Prepare updated notes\s+PILOT-2$")).press("Enter")
    dialog = page.get_by_role("dialog", name="PILOT-2", exact=True)
    expect(dialog.get_by_role("heading", name="Prepare updated notes")).to_be_visible()
    dialog.get_by_role("button", name="Close dialog").click()
    path = f"/api/v1/issues/{issue}"
    with page.expect_response(lambda r: path in r.url and r.request.method in ("PATCH", "POST")) as saved:
        page.get_by_role("combobox", name="Move PILOT-2 to status").select_option(stages["InProgress"])
    assert saved.value.ok, saved.value.text()
    assert api.get(path).json()["status_id"] == stages["InProgress"]

    page.get_by_role("button", name="Board view").click()
    expect(page.get_by_role("button", name="Board view")).to_have_attribute("aria-pressed", "true")
    page.set_viewport_size({"width": 1280, "height": 800})


def check_jira_mapping(page, api, base):
    created = api.post(base + "/projects", data={"name": "Jira Pilot", "project_key": "JIRAP"})
    assert created.ok, created.text()
    destination = created.json()
    workflow_path = f"/api/v1/projects/{destination['id']}/workflow"
    workflow = api.get(workflow_path).json()
    queue = next(column for column in workflow["columns"] if column["category"] == "Todo")
    queue["name"] = "Needs triage"
    qa = next(column for column in workflow["columns"] if column["category"] == "InReview")
    qa["name"] = "QA handoff"
    published = api.put(workflow_path, data=workflow)
    assert published.ok, published.text()
    updated_workflow = api.get(workflow_path).json()

    tickets = [
        {"external_id": "JIRA-991", "title": "Accessibility QA", "issue_type": "Task",
         "priority": "Medium", "status": "Ready for QA", "labels": []},
        {"external_id": "JIRA-992", "title": "Prioritize follow-up", "issue_type": "Task",
         "priority": "Medium", "status": "Needs triage", "labels": []},
    ]
    run = {
        "id": str(uuid4()), "provider": "jira", "status": "ready",
        "source": {"id": None, "base_url": "https://example.atlassian.net",
                   "project_key": "JIRA", "project_name": "Source project"},
        "content_copy": False, "created_by_name": "Ada", "created_at": "2026-01-01T00:00:00Z",
        "started_by_name": None, "finished_at": None, "total": 2, "total_is_estimate": False, "scanned": 2,
        "issues": {"pending": 2, "created": 0, "updated": 0, "skipped": 0, "failed": 0},
        "unknown_source_count": 0,
        "comments": {"pending_issues": 0, "total_issues": 0, "restricted": 0, "removed": 0, "failed_issues": 0},
        "files": {"pending": 0, "copied": 0, "failed": 0, "failed_issues": 0, "left_out": 0, "removed": 0},
        "mapping": None, "statuses": [{"name": ticket["status"], "count": 1} for ticket in tickets],
        "attachments": {"count": 0, "bytes": 0}, "sample": tickets, "destination": None, "options": None,
        "number_collision_count": 0,
        "sprints": {"known": True, "active": 0, "planned": 0, "completed": 0, "unknown_issues": 0,
                    "empty_issues": 0, "state": "none", "reason": None, "imported": 0},
    }
    revision = updated_workflow["revision"]
    starts = []
    runs_path = base + "/sync/runs"
    runs_url = re.compile(re.escape(runs_path) + r"(?=[/?]|$)")

    def answer_runs(route):
        method = route.request.method
        tail = route.request.url.split(runs_path)[1].split("?")[0]
        if tail == "":
            if method == "POST":
                route.fulfill(status=201, json=run)
            else:
                route.fulfill(json={"runs": []})
        elif tail == f"/{run['id']}":
            route.fulfill(json=run)
        elif tail == f"/{run['id']}/people":
            route.fulfill(json={"unmatched_count": 0, "by_name_count": 0, "people": [], "next": None})
        elif tail == f"/{run['id']}/start":
            body = route.request.post_data_json
            starts.append(body)
            if body["status_mapping"]["workflow_revision"] != revision:
                route.fulfill(status=409, json={"error": {
                    "code": "CONFLICT", "message": "The destination workflow changed.",
                }})
                return
            run.update({
                "status": "importing", "mapping": body["status_mapping"]["status_ids"],
                "destination": {"project_id": body["target_project_id"], "project_key": "JIRAP"},
                "options": {key: body[key] for key in ("keep_source_ids", "import_attachments", "import_sprints")},
            })
            route.fulfill(json=run)
        elif tail == f"/{run['id']}/step":
            run.update({"status": "finished", "finished_at": "2026-01-01T00:01:00Z",
                        "issues": {"pending": 0, "created": 2, "updated": 0, "skipped": 0, "failed": 0}})
            route.fulfill(json={"status": "finished", "phase": "issues", "units": 1,
                                "wait_seconds": 0, "wait_reason": None})
        else:
            route.fulfill(status=404, json={"error": {"code": "NOT_FOUND", "message": f"Not mocked: {tail}"}})

    page.route(runs_url, answer_runs)
    try:
        page.goto("/settings?view=integrations&panel=import&provider=jira")
        expect(page.get_by_role("heading", name="Import from Jira", exact=True)).to_be_visible()
        page.get_by_label("Jira Base URL").fill("https://example.atlassian.net")
        page.get_by_label("Jira API Token").fill("preview-test-only")
        page.get_by_label("Jira Project Key").fill("JIRA")
        page.get_by_role("button", name="Fetch & Preview Tickets").click()
        page.get_by_label("Destination project").select_option(destination["id"])

        mapping = page.get_by_role("combobox", name="Map status Ready for QA")
        expect(mapping.locator("option", has_text="QA handoff")).to_have_attribute("value", qa["id"])
        start = page.get_by_role("button", name="Sync 2 Tickets to Kanbrix")
        expect(start).to_be_disabled()
        mapping.select_option(qa["id"])
        expect(page.get_by_role("combobox", name="Map status Needs triage")).to_have_value(queue["id"])

        path = base + "/sync/import"
        import_payload = {
            "target_project_id": destination["id"], "project_name": "Jira Pilot", "project_key": "JIRAP",
            "status_mapping": {"workflow_revision": updated_workflow["revision"], "status_ids": {}},
            "issues": tickets,
        }
        issues_path = f"/api/v1/projects/{destination['id']}/issues"
        rejected = api.post(path, data=import_payload)
        assert rejected.status == 400, rejected.text()
        import_payload["status_mapping"]["status_ids"] = {
            "Ready for QA": str(uuid4()), "Needs triage": queue["id"],
        }
        rejected = api.post(path, data=import_payload)
        assert rejected.status == 409, rejected.text()
        chosen = {"Ready for QA": qa["id"], "Needs triage": queue["id"]}
        import_payload["status_mapping"] = {"workflow_revision": workflow["revision"], "status_ids": chosen}
        rejected = api.post(path, data=import_payload)
        assert rejected.status == 409, rejected.text()
        assert api.get(issues_path).json() == []

        # The workflow changes while the review is open: the start is refused and the choices stay.
        next(column for column in updated_workflow["columns"] if column["category"] == "Done")["name"] = "Shipped"
        published = api.put(workflow_path, data=updated_workflow)
        assert published.ok, published.text()
        revision = api.get(workflow_path).json()["revision"]
        with page.expect_response(lambda r: r.url.endswith(workflow_path)):
            start.click()
        refusal = "Could not start the import. The destination workflow changed."
        expect(page.get_by_role("alert").filter(has_text=refusal).first).to_be_visible()
        expect(mapping).to_have_value(qa["id"])
        expect(mapping.locator("option", has_text="Shipped")).to_have_count(1)

        start.click()
        expect(page.get_by_text("Synced 2 tickets into JIRAP")).to_be_visible()
        assert [body["status_mapping"] for body in starts] == [
            {"workflow_revision": updated_workflow["revision"], "status_ids": chosen},
            {"workflow_revision": revision, "status_ids": chosen},
        ], starts
        assert starts[-1]["target_project_id"] == destination["id"]

        # The server takes the mapping that the page sent.
        import_payload["status_mapping"] = starts[-1]["status_mapping"]
        imported = api.post(path, data=import_payload)
        assert imported.ok, imported.text()
        issues = api.get(issues_path).json()
        assert {issue["title"]: issue["status_id"] for issue in issues} == {
            "Accessibility QA": qa["id"], "Prioritize follow-up": queue["id"],
        }
    finally:
        page.unroute(runs_url)


def check_grouped_board_pagination(page, api, base):
    created = api.post(base + "/projects", data={"name": "Grouped board", "project_key": "PAGE"})
    assert created.ok, created.text()
    project = created.json()
    status = next(column for column in project["statuses"] if column["category"] == "Todo")
    for index in range(52):
        response = api.post(f"/api/v1/projects/{project['id']}/issues", data={
            "title": f"Grouped ticket {index + 1}", "status_id": status["id"],
        })
        assert response.ok, response.text()

    page.set_viewport_size({"width": 1280, "height": 800})
    page.goto("/kanban?view=board")
    page.get_by_label("Active project").select_option(project["id"])
    group = page.get_by_role("combobox", name="Group board by swimlane")
    if not group.is_visible():
        display = page.get_by_role("button", name="Display")
        if display.is_visible():
            display.click()
        else:
            page.get_by_text(re.compile(r"^(Advanced|More) filters$", re.I)).click()
    group.select_option("assignee")
    more = page.get_by_role("button", name=f"Load more {status['name']} issues")
    last = page.get_by_role("button", name=re.compile(r"\bPAGE-52\b")).filter(has_text="Grouped ticket 52")
    expect(more).to_be_visible()
    expect(last).to_have_count(0)
    more.click()
    expect(last).to_be_visible()


def check_sample_setup(browser):
    sample = browser.new_context(base_url=ORIGIN)
    try:
        account(sample, "Sample project trial")
        page = sample.new_page()
        page.goto("/dashboard")
        page.get_by_role("button", name="Load sample project").click()
        expect(page).to_have_url(re.compile(rf"^{re.escape(ORIGIN)}/kanban(?:\?.*)?$"))
        ticket = page.get_by_role("button", name=re.compile(r"\bDM[0-9A-F]+-1\b"))
        expect(ticket.filter(has_text="Configure tiered in-memory HashMap + Redis cache and DB health checks")).to_be_visible()
    finally:
        sample.close()


with sync_playwright() as playwright:
    browser = playwright.chromium.launch()
    guest = browser.new_context(base_url=ORIGIN)
    landing = guest.new_page()
    with landing.expect_response(lambda r: r.url.endswith("/api/v1/auth/me")) as guest_session:
        landing.goto("/")
    assert guest_session.value.status == 401
    expect(landing.get_by_role("link", name="Sign in", exact=True)).to_be_visible()
    expect(landing).to_have_url(ORIGIN + "/")
    guest.close()

    owner = browser.new_context(base_url=ORIGIN)
    member = browser.new_context(base_url=ORIGIN)
    _, _, ada = account(owner, "Ada")
    email, password, kai = account(member, "Kai")
    api = owner.request
    ws = api.get("/api/v1/workspaces").json()[0]["id"]
    base = f"/api/v1/workspaces/{ws}"
    previous_tab = owner.new_page()
    previous_tab.goto("/dashboard")
    expect(previous_tab.get_by_role("heading", name="Set up your first project")).to_be_visible()
    previous_tab.close()

    page = owner.new_page()
    page.goto("/")
    expect(page).to_have_url(ORIGIN + "/dashboard")
    expect(page.get_by_role("heading", name="Set up your first project")).to_be_visible()
    expect(page.get_by_role("button", name="New Issue", exact=True)).to_have_count(0)
    page.get_by_role("link", name="Import from Jira", exact=True).click()
    expect(page.get_by_role("heading", name="Import from Jira", exact=True)).to_be_visible()
    page.goto("/dashboard")
    page.get_by_role("link", name="Create project", exact=True).click()
    modal = page.get_by_role("dialog")
    modal.get_by_label("Project Name").press_sequentially("Pilot")
    key_input = modal.get_by_label("Project Key", exact=False)
    expect(key_input).to_have_value(re.compile(r"^[A-Z0-9]{2,10}$"))
    key_input.fill("PILOT")
    modal.get_by_label("Project Name").fill("Pilot board")
    expect(key_input).to_have_value("PILOT")
    modal.get_by_label("Project Name").fill("Pilot")
    modal.get_by_role("button", name="Create Project", exact=True).click()
    expect(page.get_by_role("heading", name="Start working in Pilot")).to_be_visible()
    page.get_by_role("button", name="Invite a teammate").click()
    expect(page).to_have_url(ORIGIN + "/members")
    invitee_page = member.new_page()
    with invitee_page.expect_websocket(lambda socket: socket.url.endswith("/notifications/live")):
        invitee_page.goto("/dashboard")
    invitee_page.get_by_role("button", name="Notifications", exact=True).click()
    expect(invitee_page.get_by_text("No notifications yet", exact=True)).to_be_visible()
    page.get_by_role("button", name="Invite Member", exact=True).click()
    invite = page.get_by_role("dialog")
    invite.locator("input[type=email]").fill(email)
    with page.expect_response(lambda r: r.request.method == "POST" and r.url.endswith(base + "/invitations")) as sent:
        invite.get_by_role("button", name="Send Invitation").click()
    assert sent.value.ok, sent.value.text()
    invitation = sent.value.json()
    assert invitation["notified_existing_user"]
    link = invitation["invitation_link"]
    expect(invite.get_by_label("Invitation link")).to_have_value(link)
    invite.get_by_role("button", name="Done").click()
    expect(invite).not_to_be_visible()

    accept = invitee_page.get_by_role("button", name="Accept", exact=True)
    expect(accept).to_be_visible(timeout=5000)
    assert all(w["id"] != ws for w in member.request.get("/api/v1/workspaces").json())
    with invitee_page.expect_response(
        lambda r: r.request.method == "POST" and "/api/v1/invitations/" in r.url and r.url.endswith("/accept")
    ) as accepted:
        accept.click()
    assert accepted.value.ok, accepted.value.text()
    assert accepted.value.json()["id"] == ws
    expect(accept).to_have_count(0)
    assert any(w["id"] == ws for w in member.request.get("/api/v1/workspaces").json())
    invitee_page.close()
    page.reload()
    kai_row = page.get_by_role("row").filter(has_text="Kai")
    for role in ("Viewer", "Member"):
        kai_row.get_by_role("button", name="Change role for Kai").click()
        role_dialog = page.get_by_role("dialog", name="Change member role")
        role_dialog.get_by_role("combobox", name="Workspace role").select_option(role)
        with page.expect_response(lambda r: r.request.method == "PATCH" and "/members/" in r.url) as changed:
            role_dialog.get_by_role("button", name="Save role").click()
        assert changed.value.status == 204, changed.value.text()
        expect(role_dialog).to_have_count(0)
        expect(kai_row.get_by_role("cell", name=role, exact=True)).to_be_visible()
    expect(page.get_by_role("button", name="Change role for Ada")).to_have_count(0)
    project = next(p for p in api.get(base + "/projects").json() if p["project_key"] == "PILOT")
    project = api.get("/api/v1/projects/" + project["id"]).json()
    stages = {s["category"]: s["id"] for s in project["statuses"]}
    page.goto("/settings?view=integrations")
    providers = page.get_by_role("group", name="Sync source")
    expect(providers).to_have_count(1)
    providers.get_by_role("button", name="CSV / JSON File").click()
    page.get_by_label("Choose CSV or JSON file").set_input_files({
        "name": "jira-export.csv", "mimeType": "text/csv",
        "buffer": (b"Issue key,Summary,Status,Issue Type,Labels,Labels\n"
                   b"SRC-1,Review release,Todo,Task,web,release\n"
                   b"SRC-2,Prepare notes,Todo,Task,docs,release\n"
                   b"SRC-3,Check build,Todo,Bug,ci,release\n"),
    })
    page.get_by_label("Destination project").select_option(project["id"])
    for expected in ("created", "updated"):
        page.get_by_role("button", name="Sync 3 Tickets to Kanbrix").click()
        expect(page.get_by_text(f"3 {expected}", exact=False).first).to_be_visible()
        with page.expect_download() as download:
            page.get_by_role("button", name="Download import report").click()
        report = json.loads(Path(download.value.path()).read_text())
        assert report[expected] == 3
        assert [row["external_id"] for row in report["outcomes"]] == ["SRC-1", "SRC-2", "SRC-3"]
    page.goto("/dashboard")
    chart = page.get_by_role("region", name="Member workload")
    for key, person in [("PILOT-1 Review release", ada), ("PILOT-2 Prepare notes", ada), ("PILOT-3 Check build", kai)]:
        chart.get_by_role("button", name="Unassigned", exact=False).click()
        chart.get_by_role("button", name=key).click()
        dialog = page.get_by_role("dialog")
        dialog.get_by_role("button", name="Edit issue").click()
        assignee_input = dialog.get_by_role("combobox", name="Assignees")
        assignee_input.click()
        assignee_input.fill(person["name"])
        dialog.get_by_role("option", name=person["name"], exact=False).first.click()
        with page.expect_response(lambda r: r.request.method == "PATCH" and "/issues/" in r.url) as update:
            issue_edit_action(dialog, "Save").click()
        assert update.value.ok
        expect(dialog.get_by_role("button", name="Edit issue")).to_be_visible()
        page.keyboard.press("Escape")
    expect(chart.get_by_role("button", name="Ada", exact=False)).to_contain_text("67%")
    expect(chart.get_by_role("button", name="Kai", exact=False)).to_contain_text("33%")
    chart.get_by_role("button", name="Ada", exact=False).click()
    chart.get_by_role("button", name="PILOT-1 Review release").click()
    page.get_by_role("dialog").get_by_role("button", name="Edit issue").click()
    page.get_by_label("Status", exact=True).select_option(stages["Done"])
    with page.expect_response(lambda r: r.request.method == "PATCH" and "/issues/" in r.url) as update:
        issue_edit_action(page.get_by_role("dialog"), "Save").click()
    assert update.value.ok
    expect(page.get_by_role("dialog").get_by_role("button", name="Edit issue")).to_be_visible()
    page.keyboard.press("Escape")
    expect(chart.get_by_text("1 (50%)", exact=True)).to_have_count(2)
    label_response = api.post(base + "/labels", data={"project_id": project["id"], "name": "One save"})
    assert label_response.ok, label_response.text()
    label_id = label_response.json()["id"]
    board_issue_id = api.get(base + "/search?q=PILOT-2").json()[0]["id"]
    issue_api = f"/api/v1/issues/{board_issue_id}"
    with page.expect_websocket(lambda socket: socket.url.endswith(f"/projects/{project['id']}/live")):
        page.goto("/kanban")
    expect(page.get_by_text("Prepare notes", exact=True)).to_be_visible()
    # The board reloads at most every five seconds, so a change may take longer than that to show.
    updated = api.patch(issue_api, data={"title": "Changed from the API"})
    assert updated.ok, updated.text()
    expect(page.get_by_text("Changed from the API", exact=True)).to_be_visible(timeout=10000)
    restored = api.patch(issue_api, data={"title": "Prepare notes"})
    assert restored.ok, restored.text()
    expect(page.get_by_text("Prepare notes", exact=True)).to_be_visible(timeout=10000)
    card = page.get_by_text("PILOT-2", exact=True)
    card.click()
    board_issue = page.get_by_role("dialog", name="PILOT-2", exact=True)
    expect(board_issue.get_by_role("heading", name="Prepare notes")).to_be_visible()
    expect(board_issue.get_by_text("Assignees", exact=True).locator("..").locator("dd")).to_contain_text("Ada")
    expect(board_issue.get_by_role("combobox")).to_have_count(0)
    expect(board_issue.get_by_role("textbox")).to_have_count(0)
    expect(board_issue.get_by_role("button", name="Delete issue")).to_have_count(0)
    board_issue.get_by_role("button", name="Edit issue").click()
    expect(board_issue.get_by_role("combobox", name="Status", exact=True)).to_be_visible()
    board_issue.get_by_label("Title", exact=True).fill("Discard this title")
    board_issue.get_by_label("Priority", exact=True).select_option("High")
    board_issue.get_by_role("checkbox", name="One save").check()
    board_issue.get_by_role("button", name="Delete issue").click()
    confirmation = page.get_by_role("dialog", name="Delete issue?")
    expect(confirmation).to_be_visible()
    page.keyboard.press("Escape")
    expect(confirmation).not_to_be_visible()
    expect(board_issue.get_by_label("Title", exact=True)).to_have_value("Discard this title")
    issue_edit_action(board_issue, "Cancel").click()
    expect(board_issue.get_by_role("heading", name="Prepare notes")).to_be_visible()
    original = api.get(issue_api).json()
    assert original["title"] == "Prepare notes" and original["priority"] != "High"
    assert label_id not in [label["id"] for label in original["labels"]]
    expect(board_issue.get_by_role("combobox")).to_have_count(0)

    board_issue.get_by_role("button", name="Edit issue").click()
    board_issue.get_by_label("Title", exact=True).fill("Prepare updated notes")
    board_issue.get_by_role("textbox", name="Edit description").fill("Release details")
    board_issue.get_by_label("Priority", exact=True).select_option("High")
    board_issue.get_by_role("checkbox", name="One save").check()
    assert api.get(issue_api).json()["title"] == "Prepare notes"
    issue_route = "**" + issue_api
    page.route(issue_route, lambda route: route.fulfill(
        status=503, json={"error": {"message": "Try saving again."}},
    ) if route.request.method == "PATCH" else route.fallback())
    issue_edit_action(board_issue, "Save").click()
    expect(board_issue.get_by_role("alert")).to_have_text("Try saving again.")
    expect(board_issue.get_by_label("Title", exact=True)).to_have_value("Prepare updated notes")
    page.unroute(issue_route)
    with page.expect_response(lambda r: r.request.method == "PATCH" and r.url.endswith(issue_api)) as update:
        issue_edit_action(board_issue, "Save").click()
    assert update.value.ok
    saved_fields = update.value.request.post_data_json
    assert saved_fields == {
        "title": "Prepare updated notes", "description": "<p>Release details</p>",
        "priority": "High", "labels": sorted([label_id] + [label["id"] for label in original["labels"]]),
    }, saved_fields
    expect(board_issue.get_by_role("heading", name="Prepare updated notes")).to_be_visible()
    expect(board_issue.get_by_text("Release details", exact=True)).to_be_visible()
    expect(board_issue.get_by_role("combobox")).to_have_count(0)

    board_issue.get_by_role("button", name="Edit issue").click()
    board_issue.get_by_role("button", name="Close dialog").click()
    expect(board_issue.get_by_role("button", name="Edit issue")).to_be_visible()
    board_issue.get_by_role("button", name="Close dialog").click()
    expect(board_issue).to_have_count(0)
    card.click()
    expect(board_issue.get_by_role("button", name="Edit issue")).to_be_visible()
    expect(board_issue.get_by_role("combobox")).to_have_count(0)
    board_issue.get_by_role("button", name="Close dialog").click()
    expect(board_issue).to_have_count(0)

    check_mobile_board(page, api, board_issue_id, stages)
    for width in (390, 1280):
        page.set_viewport_size({"width": width, "height": 800})
        check_settings_tabs(page)
    for scheme in ("light", "dark"):
        page.emulate_media(color_scheme=scheme)
        for width in (390, 1280):
            page.set_viewport_size({"width": width, "height": 800})
            for path in ("/settings?view=workflow", "/settings?section=History"):
                page.goto(path)
                heading = "Revision history" if "History" in path else "Pilot workflow"
                expect(page.get_by_role("heading", name=heading)).to_be_visible()
                assert page.locator("main").evaluate("el => el.scrollWidth <= el.clientWidth + 1")
            page.keyboard.press("Control+k")
            dialog = page.get_by_role("dialog")
            expect(dialog).to_be_visible()
            dialog.get_by_role("textbox").press("ArrowDown")
            expect(dialog.locator("button:focus")).to_have_count(1)
            page.keyboard.press("Escape")
    response = api.post(base + "/projects", data={"name": "Support", "project_key": "SUP"})
    assert response.ok, response.text()
    support = response.json()
    support_todo = next(status["id"] for status in support["statuses"] if status["category"] == "Todo")
    support_todo_name = next(status["name"] for status in support["statuses"] if status["id"] == support_todo)
    support_done = next(status["id"] for status in support["statuses"] if status["category"] == "Done")
    response = api.post(f"/api/v1/projects/{support['id']}/issues", data={
        "title": "Triage support queue", "status_id": support_todo, "assignee_id": ada["id"],
    })
    assert response.ok, response.text()
    support_issue_id = response.json()["id"]
    page.goto("/dashboard")
    sidebar = page.get_by_role("complementary", name="Workspace sidebar")
    expect(sidebar.get_by_label("Active project")).to_have_value(project["id"])
    sidebar.get_by_role("link", name="My Work").click()
    expect(page.get_by_role("heading", name="My Work")).to_be_visible()
    assignments = page.get_by_role("region", name="Open assignments")
    expect(assignments.get_by_role("button", name="PILOT-2", exact=False)).to_be_visible()
    expect(assignments.get_by_role("button", name="PILOT-1", exact=False)).to_have_count(0)
    support_issue = assignments.get_by_role("button", name="SUP-1", exact=False)
    support_issue.click()
    issue = page.get_by_role("dialog", name="SUP-1", exact=True)
    expect(issue).to_be_visible()
    issue.get_by_role("button", name="Edit issue").click()
    status_select = issue.get_by_role("combobox", name="Status", exact=True)
    expect(status_select).to_have_value(support_todo)
    expect(status_select.locator(f'option[value="{support_done}"]')).to_have_count(1)
    page.keyboard.press("Escape")
    expect(issue.get_by_role("button", name="Edit issue")).to_be_visible()
    page.keyboard.press("Escape")
    expect(issue).not_to_be_visible()
    expect(sidebar.get_by_label("Active project")).to_have_value(project["id"])
    support_issue.press("Enter")
    expect(issue).to_be_visible()
    expect(issue.locator("dd").get_by_text(support_todo_name, exact=True)).to_be_visible()

    owner.grant_permissions(["clipboard-read", "clipboard-write"], origin=ORIGIN)
    issue.get_by_role("button", name="Copy issue link").click()
    issue_url = f"{ORIGIN}/issues/{support_issue_id}"
    expect(page.get_by_text("Issue link copied")).to_be_visible()
    assert page.evaluate("navigator.clipboard.readText()") == issue_url
    page.goto(issue_url)
    expect(issue).to_be_visible()
    expect(issue.locator("dd").get_by_text(support_todo_name, exact=True)).to_be_visible()
    page.reload()
    expect(issue).to_be_visible()
    page.goto(f"/kanban?project={support['id']}&issue={support_issue_id}")
    expect(page).to_have_url(issue_url)
    expect(issue).to_be_visible()
    issue.get_by_role("button", name="Close dialog").click()
    expect(page).to_have_url(re.compile(rf"^{re.escape(ORIGIN)}/kanban(?:\?.*)?$"))
    page.get_by_role("button", name="Search issues", exact=True).click()
    page.get_by_role("textbox", name="Search workspace").fill("SUP-1")
    expect(page).to_have_url(issue_url)
    expect(issue).to_be_visible()

    signed_out = browser.new_context(base_url=ORIGIN)
    member_page = signed_out.new_page()
    member_workspace = next(workspace["id"] for workspace in member.request.get("/api/v1/workspaces").json()
                            if workspace["id"] != ws)
    member_page.add_init_script(f"localStorage.setItem('kanbrix-active-workspace', {json.dumps(member_workspace)});")
    member_page.goto(issue_url)
    expect(member_page).to_have_url(ORIGIN + "/login")
    member_page.get_by_label("Email").fill(email)
    member_page.locator("input[type=password]").fill(password)
    member_page.get_by_role("button", name="Sign In", exact=True).click()
    expect(member_page).to_have_url(issue_url)
    expect(member_page.get_by_role("dialog", name="SUP-1", exact=True)).to_be_visible()
    expect(member_page.get_by_role("dialog").locator("dd").get_by_text(support_todo_name, exact=True)).to_be_visible()

    outsider = browser.new_context(base_url=ORIGIN)
    account(outsider, "Outside the workspace")
    outsider_page = outsider.new_page()
    outsider_page.goto(issue_url)
    expect(outsider_page.get_by_role("alert")).to_contain_text("This issue is unavailable")
    expect(outsider_page.get_by_role("dialog")).to_have_count(0)
    check_jira_mapping(page, api, base)
    check_grouped_board_pagination(page, api, base)
    check_sample_setup(browser)
    browser.close()
