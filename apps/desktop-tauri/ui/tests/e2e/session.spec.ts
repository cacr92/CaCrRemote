import { test, expect } from "@playwright/test";
import { connectedSession, installTauriMock } from "./support/harness";

const remoteId = "987654321";

test("connect starts a session and the audio toggle sends its command", async ({ page }) => {
  const tauri = await installTauriMock(page, {
    responses: {
      connect_lan: connectedSession({ remoteId, connection: "direct" }),
    },
  });
  await page.goto("/");
  await expect(page.locator("#device-id")).toHaveText("123456789");

  await page.locator("#lan-address").fill("192.168.1.20");
  await page.locator("#lan-connect-password").fill("Ab12Cd");
  await page.locator("#lan-connect").click();

  await expect.poll(async () => (await tauri.callsOf("connect_lan")).length).toBe(1);
  const [started] = await tauri.callsOf("connect_lan");
  expect(started.args).toEqual({
    address: "192.168.1.20",
    port: 52888,
    password: "Ab12Cd",
    remember: false,
  });

  await expect(page.locator("#session-status")).toHaveText("已连接");
  await expect(page.locator("#session-local")).toHaveText(
    "10.0.0.1:5000 → 10.0.0.2:6000",
  );
  await expect(page.locator("#session-display-field")).toBeVisible();
  await expect(page.locator("#session-display option")).toHaveCount(2);
  await expect(page.locator("#session-display")).toHaveValue("1");
  await expect(page.locator("#remote-screen")).toHaveClass(/is-live/);

  await page.locator("#session-audio").check();
  await expect
    .poll(
      async () =>
        (await tauri.callsOf("session_set_audio")).filter(
          (call) => call.args?.enabled === true,
        ).length,
    )
    .toBe(1);
});
