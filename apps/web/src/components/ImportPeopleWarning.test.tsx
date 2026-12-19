import { fireEvent, render, screen, within } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { describe, expect, it, vi } from "vitest";
import { ImportPeopleWarning } from "./ImportPeopleWarning";
import type { PersonMatch } from "../lib/importRuns";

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

function renderWarning(people: PersonMatch[], extra: Partial<React.ComponentProps<typeof ImportPeopleWarning>> = {}) {
  return render(
    <MemoryRouter>
      <ImportPeopleWarning
        people={people}
        unmatchedCount={people.filter(person => person.matched === "none").length}
        byNameCount={people.filter(person => person.matched === "name").length}
        {...extra}
      />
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
    expect(screen.getByRole("status")).toHaveTextContent("People who have joined before you start the import are matched.");
    expect(screen.getByRole("status")).toHaveTextContent(
      "Reporters and comment authors fall back to you, with a note naming the original person. Assignees are left unassigned.",
    );
  });

  it("says how many people there are in all, from the counts, when only a page is loaded", () => {
    renderWarning([noAccount], { unmatchedCount: 1234, byNameCount: 0 });
    expect(screen.getByRole("status")).toHaveTextContent("1,234 people from Jira could not be matched to a workspace member");
  });

  it("offers more people while there are more, and loads them on request", () => {
    const loadMore = vi.fn();
    renderWarning([noAccount], { unmatchedCount: 300, hasMore: true, onLoadMore: loadMore });
    fireEvent.click(screen.getByRole("button", { name: "Show more people" }));
    expect(loadMore).toHaveBeenCalledTimes(1);
  });

  it("offers nothing more when the last page is loaded, and disables the button while loading", () => {
    renderWarning([noAccount]);
    expect(screen.queryByRole("button", { name: "Show more people" })).not.toBeInTheDocument();
    renderWarning([noAccount], { hasMore: true, loadingMore: true, onLoadMore: vi.fn() });
    expect(screen.getByRole("button", { name: "Show more people" })).toBeDisabled();
  });

  it("lets the user check again after inviting people", () => {
    const again = vi.fn();
    renderWarning([noAccount], { onCheckAgain: again });
    fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    expect(again).toHaveBeenCalledTimes(1);
  });
});
