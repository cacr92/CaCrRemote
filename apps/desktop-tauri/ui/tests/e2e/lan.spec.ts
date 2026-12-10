import { test, expect } from "@playwright/test";
import {
  baseSettings,
  connectedSession,
  installTauriMock,
  runningHost,
} from "./support/harness";

const lanStatus = {
  enabled: true,
  listening: true,
  error: "",
  identity: "123456789",
  password: "ABC123",
  passwordPending: false,
  port: 52888,
  listenAll: false,
  accepting: true,
  addresses: [{ address: "192.168.1.10", port: 52888 }],
  controllers: [],
};

test("connects over LAN and manages the host listening state", async ({ page }) => {
  const tauri = await installTauriMock(page, {
    settings: { ...baseSettings, enableIpDirect: true },
    host: runningHost,
    responses: {
      lan_status: lanStatus,
      lan_update: { ...lanStatus, port: 6003 },
      lan_new_password: {
        ...lanStatus,
        password: "NEW123",
        passwordPending: true,
      },
      connect_lan: connectedSession(),
    },
  });
  await page.goto("/");

  await expect(page.locator("#lan-panel")).toBeVisible();
  await expect(page.locator("#lan-status")).toHaveText("已开启");
  await expect(page.locator("#lan-addresses")).toContainText("192.168.1.10:52888");

  await page.getByRole("tab", { name: "IP 连接" }).click();
  await page.locator("#lan-address").fill("192.168.1.20");
  await page.locator("#lan-connect-password").fill("ab12CD");
  await page.locator("#lan-connect").click();

  await expect.poll(async () => (await tauri.callsOf("connect_lan")).length).toBe(1);
  const [connected] = await tauri.callsOf("connect_lan");
  expect(connected.args).toEqual({
    address: "192.168.1.20",
    port: 52888,
    password: "ab12CD",
    remember: false,
  });
  await expect(page.locator("#session-status")).toHaveText("已连接");

  await page.locator("#lan-port").fill("6003");
  await page.locator("#lan-save-port").click();
  await expect.poll(async () => (await tauri.callsOf("lan_update")).length).toBe(1);
  const [updated] = await tauri.callsOf("lan_update");
  expect(updated.args).toEqual({
    port: 6003,
    listenAll: false,
    accepting: true,
    password: null,
  });

  await page.locator("#lan-regenerate-password").click();
  await expect.poll(async () => (await tauri.callsOf("lan_new_password")).length).toBe(
    1,
  );
});