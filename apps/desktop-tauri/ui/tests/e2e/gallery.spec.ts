import { test, expect } from "@playwright/test";
import { connectedSession, installTauriMock, sampleGallery } from "./support/harness";

const first = sampleGallery.members[0];

test("gallery wall opens a session window for a device", async ({ page }) => {
  const tauri = await installTauriMock(page, {
    gallery: sampleGallery,
    responses: { open_session_window: "session-1" },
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

  await card.getByRole("button", { name: "连接", exact: true }).click();
  await expect.poll(async () => (await tauri.callsOf("open_session_window")).length).toBe(1);
  const [opened] = await tauri.callsOf("open_session_window");
  expect(opened.args).toEqual({ remoteId: first.id, credential: "", endpoint: null });
  // The wall stays open; the device runs in its own window.
  await expect(page.locator("#view-gallery")).toHaveClass(/is-active/);
});

test("gallery batches connect, mute and close the selected devices", async ({ page }) => {
  const tauri = await installTauriMock(page, {
    gallery: sampleGallery,
    responses: { open_session_window: "session-1", sessions_close: 1, sessions_set_audio: 2 },
  });
  await page.goto("/");
  await page.getByRole("button", { name: "设备墙" }).click();

  const card = page.locator(`.gallery-card[data-id="${first.id}"]`);
  await card.locator('input[type="checkbox"]').check();
  await expect(page.getByRole("button", { name: "批量连接" })).toBeVisible();

  await page.getByRole("button", { name: "批量连接" }).click();
  await expect.poll(async () => (await tauri.callsOf("open_session_window")).length).toBe(1);
  const [opened] = await tauri.callsOf("open_session_window");
  expect(opened.args?.remoteId).toBe(first.id);

  await page.getByRole("button", { name: "静音全部" }).click();
  await expect.poll(async () => (await tauri.callsOf("sessions_set_audio")).length).toBe(1);

  await page.getByRole("button", { name: "批量断开" }).click();
  await expect.poll(async () => (await tauri.callsOf("sessions_close")).length).toBe(1);
  const [closed] = await tauri.callsOf("sessions_close");
  expect(closed.args).toEqual({ remoteIds: [first.id] });
});

test("a session window connects to the device the wall opened it for", async ({ page }) => {
  const tauri = await installTauriMock(page, {
    responses: { session_connect_pending: connectedSession() },
  });
  await page.goto("/?sessionWindow=1");
  await expect(page.locator("#session-status")).toHaveText("已连接");
  await expect(page.locator(".titlebar")).toHaveCount(0);
  await expect.poll(async () => (await tauri.callsOf("session_connect_pending")).length).toBe(1);
  await expect(page.locator("#session-stop")).toBeEnabled();
});
