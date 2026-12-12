import { test, expect } from "@playwright/test";
import { installTauriMock } from "./support/harness";

test("connect view renders and screenshots", async ({ page }, testInfo) => {
  await installTauriMock(page);

  await page.emulateMedia({ reducedMotion: "reduce" });
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => pageErrors.push(String(error)));
  await page.goto("/");
  await expect(page.locator("#device-id")).toHaveText("123456789");
  await expect(page.locator("#local-endpoint")).toHaveText("192.168.1.10:52888");
  await expect(page.locator("#host-status")).toHaveText("未连接");
  await page.addStyleTag({
    content: "*,*::before,*::after{animation:none!important;transition:none!important}",
  });
  await page.screenshot({
    path: testInfo.outputPath("connect-view.png"),
    fullPage: true,
    animations: "disabled",
  });

  await page.getByRole("button", { name: "设置" }).click();
  await expect(page.locator("#settings-form")).toBeVisible();
  await page.getByRole("button", { name: "设备墙" }).click();
  await expect(page.locator("#view-gallery")).toBeVisible();
  await page.getByRole("button", { name: "关于" }).click();
  await expect(page.locator("#view-about")).toBeVisible();
  expect(pageErrors).toEqual([]);
});
