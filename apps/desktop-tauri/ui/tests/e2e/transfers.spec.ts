import { test, expect } from "@playwright/test";
import { installTauriMock, sampleTransfers } from "./support/harness";

test("transfers list renders progress and status", async ({ page }) => {
  await installTauriMock(page, { transfers: sampleTransfers });
  await page.goto("/");
  await expect(page.locator("#device-id")).toHaveText("123456789");

  const rows = page.locator("#file-transfer-list .transfer-row");
  await expect(rows).toHaveCount(2);
  await expect(page.locator("#file-transfer-count")).toHaveText("2");

  await expect(rows.nth(0).locator("strong")).toHaveText(sampleTransfers[0].name);
  await expect(rows.nth(0).locator(".muted")).toHaveText(sampleTransfers[0].remote);
  await expect(rows.nth(0).locator(".transfer-status")).toHaveText("正在接收 25%");
  await expect(rows.nth(1).locator("strong")).toHaveText(sampleTransfers[1].name);
  await expect(rows.nth(1).locator(".transfer-status")).toHaveText("已完成");
});
