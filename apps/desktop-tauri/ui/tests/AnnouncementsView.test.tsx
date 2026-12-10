import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../src/App";
import type { AnnouncementSnapshot } from "../src/lib/types";
import { createMockApi, sampleAnnouncements } from "./testUtils";

const item = {
  id: 7,
  revision: 3,
  title: "{{TITLE_ykkcnk8k}}",
  body: "See https://example.com/docs for details",
  updated_at: 0,
  read: false,
};

describe("AnnouncementsView", () => {
  it("expands an announcement and marks it read", async () => {
    const snapshot: AnnouncementSnapshot = {
      ...sampleAnnouncements,
      items: [item],
      total: 1,
      unread: 1,
    };
    const readSnapshot: AnnouncementSnapshot = {
      ...snapshot,
      items: [{ ...item, read: true }],
      unread: 0,
    };
    const mock = createMockApi({
      announcements: snapshot,
      announcement_read: readSnapshot,
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await waitFor(() => {
      expect(screen.getByText(item.title)).toBeInTheDocument();
    });
    expect(document.querySelector("#announcement-unread")?.textContent).toBe("1");

    const head = screen.getByText(item.title).closest("button");
    if (!head) throw new Error("announcement head missing");
    await user.click(head);

    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "announcement_read")).toBe(true);
    });
    const readCall = mock.calls.find((call) => call.command === "announcement_read");
    expect(readCall?.args).toMatchObject({ id: item.id, revision: item.revision });
    expect(await screen.findByRole("link")).toHaveTextContent("https://example.com/docs");
    expect(document.querySelector(".announcement-row.is-selected")).not.toBeNull();
    await waitFor(() => {
      expect(document.querySelector("#announcement-unread")?.textContent).toBe("");
    });
  });
});
