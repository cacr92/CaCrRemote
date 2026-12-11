import { render, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../src/App";
import type { FileBrowserReply, LocalListing } from "../src/lib/types";
import { connectedSession, createMockApi } from "./testUtils";

const listing = {
  request_id: 7,
  state: "ready",
  ok: true,
  path: "/home/user",
  parent: "/home",
  next_offset: null,
  entries: [
    { name: "docs", directory: true, size: 0, modified: "2026-01-01 10:00" },
    { name: "notes.txt", directory: false, size: 2048, modified: "2026-01-02 11:00" },
  ],
};

const localListing: LocalListing = {
  path: "/Users/me",
  parent: "/Users",
  entries: [
    { name: "Downloads", path: "/Users/me/Downloads", directory: true, size: 0 },
    { name: "photo.png", path: "/Users/me/photo.png", directory: false, size: 1024 },
  ],
};

function browserMock(reply: FileBrowserReply = listing) {
  const calls: Array<Record<string, unknown>> = [];
  const localCalls: Array<Record<string, unknown>> = [];
  const mock = createMockApi({
    session_snapshot: connectedSession(),
    local_directory: ((args?: Record<string, unknown>) => {
      localCalls.push(args ?? {});
      return localListing;
    }) as (args?: Record<string, unknown>) => unknown,
    session_file_browser: ((args?: Record<string, unknown>) => {
      const request = (args?.request ?? {}) as Record<string, unknown>;
      calls.push(request);
      switch (request.operation) {
        case "list":
          return { request_id: 7, state: "pending" };
        case "list_result":
          return reply;
        case "status":
          return {
            state: "completed",
            files: [
              {
                name: "notes.txt",
                direction: "download",
                bytes: 2048,
                total: 2048,
                state: "completed",
              },
            ],
          };
        default:
          return undefined;
      }
    }) as (args?: Record<string, unknown>) => unknown,
    "plugin:dialog|open": "/tmp/save",
  });
  return { mock, calls, localCalls };
}

async function openBrowser() {
  const user = userEvent.setup();
  await waitFor(() => {
    expect(document.querySelector<HTMLButtonElement>("#session-files")?.disabled).toBe(false);
  });
  await user.click(document.querySelector<HTMLButtonElement>("#session-files")!);
  return user;
}

const remoteRows = () =>
  [...document.querySelectorAll("#file-browser-list .file-browser-row")];
const localRows = () => [...document.querySelectorAll("#local-browser-list .file-browser-row")];

describe("FileBrowser", () => {
  it("lists a remote directory and navigates into a folder", async () => {
    const { mock, calls } = browserMock();
    render(<App api={mock.api} />);
    const user = await openBrowser();

    await waitFor(() => {
      expect(remoteRows().length).toBe(2);
    });
    expect(document.querySelector("#file-browser-path")?.textContent).toBe("/home/user");
    const rows = remoteRows();
    expect(rows[0].querySelector("button")?.textContent).toBe("docs/");
    expect(rows[1].querySelector("button")?.textContent).toBe("notes.txt");
    expect(rows[1].querySelector(".file-browser-meta")?.textContent).toContain("2.0 KB");
    // A folder has no download button, a file does.
    expect(rows[0].querySelectorAll("button").length).toBe(1);
    expect(rows[1].querySelectorAll("button").length).toBe(2);
    expect(document.querySelector<HTMLButtonElement>("#file-browser-upload")?.disabled).toBe(
      false,
    );

    await user.click(rows[0].querySelector("button")!);
    await waitFor(() => {
      expect(calls.some((entry) => entry.operation === "list" && entry.path === "/home/user/docs")).toBe(
        true,
      );
    });
  });

  it("lists the local directory next to the remote one", async () => {
    const { mock } = browserMock();
    render(<App api={mock.api} />);
    await openBrowser();

    await waitFor(() => {
      expect(localRows().length).toBe(2);
    });
    expect(document.querySelector("#local-browser-path")?.textContent).toBe("/Users/me");
    const rows = localRows();
    expect(rows[0].querySelector("button")?.textContent).toBe("Downloads/");
    expect(rows[1].querySelector("button")?.textContent).toBe("photo.png");
    expect(document.querySelector<HTMLButtonElement>("#local-browser-up")?.disabled).toBe(false);
  });

  it("shows an empty root and keeps upload disabled there", async () => {
    const { mock } = browserMock({
      request_id: 7,
      state: "ready",
      ok: true,
      path: "@roots",
      parent: "",
      next_offset: null,
      entries: [],
    });
    render(<App api={mock.api} />);
    await openBrowser();

    await waitFor(() => {
      expect(document.querySelector("#file-browser-path")?.textContent).toBe("@roots");
    });
    expect(document.querySelector("#file-browser-list .muted")?.textContent).toBe("空目录");
    expect(document.querySelector<HTMLButtonElement>("#file-browser-upload")?.disabled).toBe(
      true,
    );
    expect(document.querySelector<HTMLButtonElement>("#file-browser-up")?.disabled).toBe(true);
  });

  it("shows a listing error instead of an empty directory", async () => {
    const { mock } = browserMock({
      request_id: 7,
      state: "ready",
      ok: false,
      error: "permission denied",
    });
    render(<App api={mock.api} />);
    await openBrowser();

    await waitFor(() => {
      expect(document.querySelector("#file-browser-status")?.textContent).toBe(
        "Error: permission denied",
      );
    });
    expect(document.querySelector("#file-browser-status")?.hasAttribute("hidden")).toBe(false);
  });

  it("downloads a file into the local directory shown on the left", async () => {
    const { mock, calls } = browserMock();
    render(<App api={mock.api} />);
    const user = await openBrowser();

    await waitFor(() => {
      expect(remoteRows().length).toBe(2);
    });
    const fileRow = remoteRows()[1];
    const download = [...fileRow.querySelectorAll("button")].find(
      (button) => button.textContent === "下载",
    );
    await user.click(download!);

    await waitFor(() => {
      const started = calls.find((entry) => entry.operation === "download");
      expect(started?.paths).toEqual(["/home/user/notes.txt"]);
      expect(started?.destination).toBe("/Users/me");
    });
    await waitFor(() => {
      const row = document.querySelector("#file-browser-transfers .transfer-row");
      expect(row?.querySelector("strong")?.textContent).toBe("notes.txt");
      expect(row?.querySelector(".transfer-status")?.textContent).toBe("传输完成");
    });
  });

  it("uploads the selected local files into the remote directory", async () => {
    const { mock, calls } = browserMock();
    render(<App api={mock.api} />);
    const user = await openBrowser();

    await waitFor(() => {
      expect(localRows().length).toBe(2);
    });
    const checkbox = localRows()[1].querySelector<HTMLInputElement>('input[type="checkbox"]');
    expect(checkbox).not.toBeNull();
    expect(document.querySelector<HTMLButtonElement>("#local-browser-upload")?.disabled).toBe(
      true,
    );
    await user.click(checkbox!);
    await waitFor(() => {
      expect(document.querySelector<HTMLButtonElement>("#local-browser-upload")?.disabled).toBe(
        false,
      );
    });
    await user.click(document.querySelector<HTMLButtonElement>("#local-browser-upload")!);

    await waitFor(() => {
      const started = calls.find((entry) => entry.operation === "upload");
      expect(started?.paths).toEqual(["/Users/me/photo.png"]);
      expect(started?.destination).toBe("/home/user");
    });
  });
});