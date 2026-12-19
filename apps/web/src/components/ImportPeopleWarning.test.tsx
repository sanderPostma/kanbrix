import { render, screen, within } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it } from "vitest";
import { ImportPeopleWarning } from "./ImportPeopleWarning";
import type { PersonMatch } from "../lib/syncParsers";

const jane: PersonMatch = {
  account_id: "a-1",
  display_name: "Jane Doe",
  email: "jane@example.test",
  matched: "email",
  user_id: "u-1",
  member_name: "Jane Doe",
};
const noAccount: PersonMatch = {
  account_id: "a-2",
  display_name: "John Roe",
  email: "john@example.test",
  matched: "none",
  user_id: null,
  member_name: null,
};
const hidden: PersonMatch = {
  account_id: "a-3",
  display_name: "Hidden Person",
  email: null,
  matched: "none",
  user_id: null,
  member_name: null,
};
const byName: PersonMatch = {
  account_id: "a-4",
  display_name: "Sam Poe",
  email: null,
  matched: "name",
  user_id: "u-4",
  member_name: "Samantha Poe",
};

function renderWarning(people: PersonMatch[]) {
  return render(
    <MemoryRouter>
      <ImportPeopleWarning people={people} />
    </MemoryRouter>,
  );
}

describe("ImportPeopleWarning", () => {
  it("renders nothing when every person matched by email", () => {
    const { container } = renderWarning([jane]);
    expect(container).toBeEmptyDOMElement();
  });

  it("renders nothing for an empty list", () => {
    const { container } = renderWarning([]);
    expect(container).toBeEmptyDOMElement();
  });

  it("lists people without a matching member, split by whether Jira exposed the email", () => {
    renderWarning([jane, noAccount, hidden]);
    const panel = screen.getByRole("status");
    expect(panel).toHaveTextContent("2 people from Jira could not be matched to a workspace member");

    const noAccountGroup = within(panel).getByRole("group", { name: "No matching member" });
    expect(noAccountGroup).toHaveTextContent("John Roe");
    expect(noAccountGroup).toHaveTextContent("john@example.test");
    expect(noAccountGroup).not.toHaveTextContent("Hidden Person");

    const hiddenGroup = within(panel).getByRole("group", { name: "Email hidden by Jira" });
    expect(hiddenGroup).toHaveTextContent("Hidden Person");
    expect(within(panel).queryByText("Jane Doe")).not.toBeInTheDocument();
  });

  it("says that members sharing a name count as no match", () => {
    renderWarning([hidden]);
    expect(screen.getByRole("status")).toHaveTextContent(
      "Two members with the same name count as no match.",
    );
  });

  it("uses the singular heading for one person", () => {
    renderWarning([noAccount]);
    expect(screen.getByRole("status")).toHaveTextContent("1 person from Jira could not be matched to a workspace member");
    expect(screen.queryByRole("group", { name: "Email hidden by Jira" })).not.toBeInTheDocument();
  });

  it("lists name matches with the member they matched", () => {
    renderWarning([byName, noAccount]);
    const group = screen.getByRole("group", { name: "Matched by name" });
    expect(group).toHaveTextContent("Sam Poe");
    expect(group).toHaveTextContent("Samantha Poe");
  });

  it("shows only the name-match group when everyone else matched", () => {
    renderWarning([jane, byName]);
    const panel = screen.getByRole("status");
    expect(panel).not.toHaveTextContent("could not be matched to a workspace member");
    expect(within(panel).getByRole("group", { name: "Matched by name" })).toBeInTheDocument();
  });

  it("links to the members page to invite people", () => {
    renderWarning([noAccount]);
    const link = screen.getByRole("link", { name: "Invite people" });
    expect(link).toHaveAttribute("href", "/members");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", expect.stringContaining("noopener"));
    expect(link).toHaveAccessibleDescription("Opens in a new tab");
    expect(screen.getByRole("status")).toHaveTextContent("run Fetch & Preview again");
    expect(screen.getByRole("status")).toHaveTextContent(
      "Reporters and comment authors fall back to you, with a note naming the original person. Assignees are left unassigned.",
    );
  });
});
