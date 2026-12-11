import { fireEvent, render, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { App } from "../src/App";
import { createMockApi, sampleSettings } from "./testUtils";

const originalUserAgent = navigator.userAgent;

beforeAll(() => {
  Object.defineProperty(window.navigator, "userAgent", {
    value: "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0)",
    configurable: true,
  });
});

afterAll(() => {
  Object.defineProperty(window.navigator, "userAgent", {
    value: originalUserAgent,
    configurable: true,
  });
});

describe("SettingsView", () => {
  it("shows macOS permission status and requests access", async () => {
    const mock = createMockApi({
      settings: sampleSettings,
      macos_permission_status: {
        accessibility: false,
        screenRecording: true,
        migrationRunning: false,
        migrationFailed: false,
      },
    });
    render(<App api={mock.api} />);

    await waitFor(() => {
      expect(document.querySelector("#permission-panel")).not.toBeNull();
    });
    const panel = document.querySelector("#permission-panel") as HTMLElement;
    expect(panel.textContent).toContain("辅助功能权限");
    expect(panel.textContent).toContain("屏幕录制权限");
    expect(panel.textContent).toContain("已授权");

    const request = panel.querySelector("button");
    expect(request?.textContent).toBe("管理系统权限");
    fireEvent.click(request as HTMLButtonElement);

    await waitFor(() => {
      expect(mock.calls).toContainEqual({
        command: "macos_request_permission",
        args: { kind: "accessibility" },
      });
    });
  });

  it("retries a failed permission migration", async () => {
    const mock = createMockApi({
      settings: sampleSettings,
      macos_permission_status: {
        accessibility: false,
        screenRecording: false,
        migrationRunning: false,
        migrationFailed: true,
      },
    });
    render(<App api={mock.api} />);

    const retry = await waitFor(() => {
      const button = Array.from(document.querySelectorAll("#permission-panel button")).find(
        (item) => item.textContent === "重试权限迁移",
      );
      expect(button).toBeTruthy();
      return button as HTMLButtonElement;
    });
    fireEvent.click(retry);
    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "macos_retry_permission_migration")).toBe(
        true,
      );
    });
  });

  it("saves the immersive fullscreen preference", async () => {
    const mock = createMockApi({ settings: sampleSettings });
    render(<App api={mock.api} />);

    const toggle = await waitFor(() => {
      const input = document.querySelector<HTMLInputElement>("#immersive-fullscreen");
      expect(input).not.toBeNull();
      return input as HTMLInputElement;
    });
    expect(toggle.checked).toBe(true);
    await userEvent.setup().click(toggle);
    await waitFor(() => {
      expect(
        document.querySelector<HTMLInputElement>("#immersive-fullscreen")?.checked,
      ).toBe(false);
    });
    fireEvent.submit(document.querySelector("#settings-form") as HTMLFormElement);

    await waitFor(() => {
      const save = mock.calls.find((call) => call.command === "save_settings");
      expect(save).toBeTruthy();
      const settings = (save?.args as { settings?: { macosImmersiveFullscreen?: boolean } })
        .settings;
      expect(settings?.macosImmersiveFullscreen).toBe(false);
    });
  });
});