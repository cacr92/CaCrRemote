import { test, expect } from "@playwright/test";
import { installTauriMock } from "./support/harness";

test("a failing command shows its error instead of an empty list", async ({ page }) => {
  await installTauriMock(page, { errors: ["trusted_devices"] });
  await page.goto("/");

  await expect(page.locator("#trusted-list")).toContainText("mock failure: trusted_devices");
  await expect(page.locator("#trusted-list")).not.toContainText("暂无可信设备");
});