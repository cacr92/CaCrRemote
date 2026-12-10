import { test, expect } from "@playwright/test";
import { idleHost, installTauriMock, runningHost } from "./support/harness";

test("host panel renders the running host and drives start and stop", async ({ page }) => {
  const tauri = await installTauriMock(page, { host: runningHost });
  await page.goto("/");

  await expect(page.locator("#host-status")).toHaveText("已开启");
  await expect(page.locator("#host-peer")).toHaveText(runningHost.peerId);
  await expect(page.locator("#host-controllers")).toHaveText(
    runningHost.controllers.join(", "),
  );
  await expect(page.locator("#host-displays")).toHaveText(String(runningHost.displays));
  await expect(page.locator("#host-start")).toBeDisabled();
  await expect(page.locator("#host-stop")).toBeEnabled();

  await tauri.setResponse("host_snapshot", idleHost);
  await page.locator("#host-stop").click();
  await expect.poll(async () => (await tauri.callsOf("stop_host")).length).toBe(1);
  await expect(page.locator("#host-status")).toHaveText("未连接");
  await expect(page.locator("#host-peer")).toHaveText("—");
  await expect(page.locator("#host-start")).toBeEnabled();
  await expect(page.locator("#host-stop")).toBeDisabled();

  const commands = (await tauri.calls()).map((call) => call.command);
  expect(commands.lastIndexOf("host_snapshot")).toBeGreaterThan(
    commands.indexOf("stop_host"),
  );

  await page.locator("#host-start").click();
  await expect.poll(async () => (await tauri.callsOf("start_host")).length).toBe(1);
  const [started] = await tauri.callsOf("start_host");
  expect(started.args).toEqual({ fps: 60 });
  await expect(page.locator("#host-status")).toHaveText("已开启");
  await expect(page.locator("#host-controllers")).toHaveText(
    runningHost.controllers.join(", "),
  );
  await expect(page.locator("#host-displays")).toHaveText(String(runningHost.displays));
});
