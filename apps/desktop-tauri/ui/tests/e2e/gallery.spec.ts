import { test, expect } from "@playwright/test";
import { connectedSession, installTauriMock, sampleGallery } from "./support/harness";

const first = sampleGallery.members[0];

test("gallery wall renders, selects a member and connects", async ({ page }) => {
  const tauri = await installTauriMock(page, {
    gallery: sampleGallery,
    responses: { start_session: connectedSession({ remoteId: first.id }) },
  });
  await page.goto("/");
  await expect(page.locator("#device-id")).toHaveText("123456789");

  await page.getByRole("button", { name: "设备墙" }).click();
  await expect(page.locator("#gallery-wall .gallery-card")).toHaveCount(2);

  const card = page.locator(`.gallery-card[data-id="${first.id}"]`);
  await expect(card.locator("strong")).toHaveText(first.hostName);
  await expect(card.locator(".presence")).toHaveText("在线");

  await card.locator('input[type="checkbox"]').check();
  await expect.poll(async () => (await tauri.callsOf("gallery_select")).length).toBe(1);
  const [selected] = await tauri.callsOf("gallery_select");
  expect(selected.args).toEqual({ remoteId: first.id, selected: true });
  await expect(card).toHaveClass(/is-selected/);

  await card.getByRole("button", { name: "连接" }).click();
  await expect.poll(async () => (await tauri.callsOf("start_session")).length).toBe(1);
  const [started] = await tauri.callsOf("start_session");
  expect(started.args).toEqual({ remoteId: first.id, remember: false });
  await expect(page.locator("#view-connect")).toHaveClass(/is-active/);
  await expect(page.locator("#session-status")).toHaveText("已连接");
});
