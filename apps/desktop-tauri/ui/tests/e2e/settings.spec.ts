import { test, expect } from "@playwright/test";
import { installTauriMock } from "./support/harness";

test("settings form saves the gathered values", async ({ page }) => {
  const tauri = await installTauriMock(page);
  await page.goto("/");
  await expect(page.locator("#device-id")).toHaveText("123456789");

  await page.getByRole("button", { name: "设置" }).click();
  await expect(page.locator("#settings-form")).toBeVisible();
  await page.getByRole("radio", { name: "IP 连接" }).check();
  await page.getByRole("checkbox", { name: "启用 IP 连接" }).check();
  await page.locator("#signal-port-input").fill("9443");
  await page.locator("#save").click();

  await expect.poll(async () => (await tauri.callsOf("save_settings")).length).toBe(1);
  const [saved] = await tauri.callsOf("save_settings");
  expect(saved.args?.settings).toMatchObject({
    directIpMode: true,
    enableIpDirect: true,
    signalServerPort: 9443,
    signalServerHost: "signal.example",
    languageSetting: 0,
  });

  await expect(page.locator("#save-status")).toHaveText("已保存并生效。");
  await expect(page.locator("#signal-port-input")).toHaveValue("9443");
  await expect(page.getByRole("radio", { name: "IP 连接" })).toBeChecked();
});

test("language selection saves immediately and updates the UI", async ({ page }) => {
  const tauri = await installTauriMock(page);
  await page.goto("/");
  await expect(page.locator("#device-id")).toHaveText("123456789");

  await page.locator("#language").selectOption("2");

  await expect.poll(async () => (await tauri.callsOf("save_settings")).length).toBe(1);
  const [saved] = await tauri.callsOf("save_settings");
  expect(saved.args?.settings).toMatchObject({
    languageSetting: 2,
    signalServerHost: "signal.example",
    signalServerPort: 9099,
  });
  await expect(page.locator("#language")).toHaveValue("2");
  expect(await page.evaluate(() => document.documentElement.lang)).toBe("ru");
  await expect(page.locator("#save-status")).toHaveText("已保存并生效。");
});
