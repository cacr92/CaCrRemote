import { render, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../src/App";
import {
  createMockApi,
  runningHost,
  sampleLanStatus,
  sampleSettings,
} from "./testUtils";

describe("LAN host panel", () => {
  it("renders the listening state and applies port and password updates", async () => {
    const mock = createMockApi({
      settings: { ...sampleSettings, enableIpDirect: true },
      host_snapshot: runningHost,
      lan_status: sampleLanStatus,
      lan_update: { ...sampleLanStatus, port: 6002 },
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await waitFor(() => {
      expect(document.querySelector("#lan-status")?.textContent).toBe("已开启");
    });
    expect(document.querySelector("#lan-identity")?.textContent).toBe("123456789");
    expect(document.querySelector("#lan-host-password")?.textContent).toBe("ABC123");
    expect(document.querySelector("#lan-addresses")?.textContent).toContain(
      "192.168.1.10:52888",
    );
    expect(document.querySelector("#lan-controllers")?.textContent).toBe(
      "暂无已连接设备",
    );

    const port = document.querySelector<HTMLInputElement>("#lan-port");
    if (!port) throw new Error("port field missing");
    await waitFor(() => expect(port.value).toBe("52888"));
    await user.clear(port);
    await user.type(port, "6002");
    await user.click(document.querySelector<HTMLButtonElement>("#lan-save-port")!);

    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "lan_update")).toBe(true);
    });
    const updates = mock.calls.filter((call) => call.command === "lan_update");
    expect(updates[0]?.args).toEqual({
      port: 6002,
      listenAll: false,
      accepting: true,
      password: null,
    });

    const nextPassword = document.querySelector<HTMLInputElement>(
      "#lan-new-password",
    );
    if (!nextPassword) throw new Error("new password field missing");
    await user.type(nextPassword, "Zx9Y8w");
    await user.click(
      document.querySelector<HTMLButtonElement>("#lan-save-password")!,
    );
    await waitFor(() => {
      expect(mock.calls.filter((call) => call.command === "lan_update").length).toBe(2);
    });
    const latest = mock.calls.filter((call) => call.command === "lan_update")[1];
    expect(latest?.args).toMatchObject({ password: "Zx9Y8w" });
  });

  it("regenerates the password and polls until it is ready", async () => {
    let polls = 0;
    const mock = createMockApi({
      settings: { ...sampleSettings, enableIpDirect: true },
      host_snapshot: runningHost,
      lan_status: () => {
        polls += 1;
        return polls <= 1
          ? { ...sampleLanStatus, passwordPending: true }
          : sampleLanStatus;
      },
      lan_new_password: {
        ...sampleLanStatus,
        password: "NEW123",
        passwordPending: true,
      },
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await waitFor(() => {
      expect(
        document.querySelector("#lan-regenerate-password"),
      ).not.toBeNull();
    });
    await user.click(
      document.querySelector<HTMLButtonElement>("#lan-regenerate-password")!,
    );

    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "lan_new_password")).toBe(
        true,
      );
    });
    await waitFor(() => {
      expect(document.querySelector("#lan-host-password")?.textContent).toBe("ABC123");
    });
    expect(
      mock.calls.filter((call) => call.command === "lan_status").length,
    ).toBeGreaterThan(1);
  });
});