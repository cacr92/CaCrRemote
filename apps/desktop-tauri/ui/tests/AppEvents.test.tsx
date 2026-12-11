import { render, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { App } from "../src/App";
import type { FileTransferDto } from "../src/lib/types";
import { connectedSession, createMockApi, runningHost, sampleSettings } from "./testUtils";

describe("AppProvider events", () => {
  it("applies host events pushed by the shell", async () => {
    const mock = createMockApi({ host_snapshot: { ...runningHost, running: false, peerId: "" } });
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#host-status")?.textContent).toBeTruthy();
    });

    mock.emit("host", runningHost);
    await waitFor(() => {
      expect(document.querySelector("#host-peer")?.textContent).toBe(runningHost.peerId);
      expect(document.querySelector("#host-displays")?.textContent).toBe("1");
    });
    expect(document.querySelector("#host-stop")?.hasAttribute("hidden")).toBe(false);
  });

  it("applies session snapshots and shows the failure state", async () => {
    const mock = createMockApi({ session_snapshot: connectedSession() });
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#session-status")?.textContent).toBe("已连接");
    });

    mock.emit("session", { ...connectedSession(), signal: "failed", error: "handshake failed" });
    await waitFor(() => {
      expect(document.querySelector("#session-status")?.textContent).toBe("连接失败");
    });
    // A failed session can still be disconnected.
    expect(document.querySelector<HTMLButtonElement>("#session-stop")?.disabled).toBe(false);
  });

  it("replaces the received file list when the host pushes one", async () => {
    const mock = createMockApi({ file_transfers: [] });
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#file-transfer-count")?.textContent).toBe("");
    });

    const files: FileTransferDto[] = [
      { id: 1, remote: "Desk", name: "one.txt", total: 10, received: 10, status: "completed" },
      { id: 2, remote: "Desk", name: "two.txt", total: 10, received: 5, status: "active" },
    ];
    mock.emit("file-transfer", files);
    await waitFor(() => {
      expect(document.querySelector("#file-transfer-count")?.textContent).toBe("2");
    });
    expect(document.querySelectorAll("#file-transfer-list .transfer-row").length).toBe(2);
  });

  it("surfaces host warnings as error toasts", async () => {
    const mock = createMockApi();
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#toast")?.className).not.toContain("is-visible");
    });

    mock.emit("host-warning", "屏幕录制权限未授予");
    await waitFor(() => {
      expect(document.querySelector("#toast")?.textContent).toBe("屏幕录制权限未授予");
    });
    expect(document.querySelector("#toast")?.className).toContain("is-error");
  });

  it("reloads settings when another window changes them", async () => {
    const mock = createMockApi();
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(mock.calls.some((entry) => entry.command === "settings")).toBe(true);
    });
    const before = mock.calls.filter((entry) => entry.command === "settings").length;

    mock.setResponse("settings", { ...sampleSettings, languageSetting: 2 });
    mock.emit("settings-changed", null);
    await waitFor(() => {
      const after = mock.calls.filter((entry) => entry.command === "settings").length;
      expect(after).toBeGreaterThan(before);
    });
  });

  it("reports an unavailable Tauri API instead of hanging on load", async () => {
    const mock = createMockApi();
    Object.defineProperty(mock.api, "available", { value: false });
    render(<App api={mock.api} />);

    await waitFor(() => {
      expect(document.querySelector("#toast")?.textContent).toBe("Tauri API unavailable");
    });
  });
});