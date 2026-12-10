import { test, expect } from "@playwright/test";
import { installTauriMock, sampleTrustedDevice } from "./support/harness";

test("trusted device renders and removing it invokes the command", async ({ page }) => {
  const tauri = await installTauriMock(page, { trustedDevices: [sampleTrustedDevice] });
  await page.goto("/");
  await expect(page.locator("#device-id")).toHaveText("123456789");

  const row = page.locator("#trusted-list .trusted-row");
  await expect(row).toHaveCount(1);
  await expect(page.locator("#trusted-count")).toHaveText("1");
  await expect(row.locator("strong")).toHaveText(sampleTrustedDevice.name);
  await expect(row.locator(".muted")).toHaveText(sampleTrustedDevice.deviceId);

  await row.getByRole("button", { name: "查看指纹" }).click();
  await expect(row.locator(".fingerprint")).toHaveText(sampleTrustedDevice.fingerprint);
  await expect(row.locator(".fingerprint")).toBeVisible();

  page.on("dialog", (dialog) => void dialog.accept());
  await tauri.setResponse("trusted_devices", []);
  await row.getByRole("button", { name: "移除信任" }).click();

  await expect.poll(async () => (await tauri.callsOf("remove_trusted_device")).length).toBe(1);
  const [removed] = await tauri.callsOf("remove_trusted_device");
  expect(removed.args).toEqual({ publicKey: sampleTrustedDevice.publicKey });
  await expect.poll(async () => (await tauri.callsOf("trusted_devices")).length).toBe(2);
  await expect(page.locator("#trusted-list")).toContainText("暂无可信设备");
  await expect(page.locator("#trusted-list .trusted-row")).toHaveCount(0);
});
