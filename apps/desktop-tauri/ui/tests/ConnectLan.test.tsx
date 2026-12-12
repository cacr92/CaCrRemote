import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../src/App";
import { connectedSession, createMockApi, sampleSettings } from "./testUtils";

describe("LAN connect", () => {
  it("connects directly without an ID mode switch", async () => {
    const mock = createMockApi();
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#device-id")?.textContent).toBe("123456789");
    });
    expect(document.querySelector("#lan-connect-form")).not.toBeNull();
    expect(document.querySelector("#remote-id")).toBeNull();
    expect(screen.queryByRole("tab", { name: "ID 连接" })).toBeNull();
  });

  it("connects through connect_lan with the default port and remember flag", async () => {
    const mock = createMockApi({
      settings: { ...sampleSettings, enableIpDirect: true },
      connect_lan: connectedSession(),
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

        const address = document.querySelector<HTMLInputElement>("#lan-address");
    const password = document.querySelector<HTMLInputElement>("#lan-connect-password");
    if (!address || !password) throw new Error("LAN form inputs missing");
    await user.type(address, "192.168.1.20");
    await user.type(password, "ab12CD");
    await user.click(document.querySelector<HTMLButtonElement>("#lan-connect")!);

    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "connect_lan")).toBe(true);
    });
    const call = mock.calls.find((entry) => entry.command === "connect_lan");
    expect(call?.args).toEqual({
      address: "192.168.1.20",
      port: 52888,
      password: "ab12CD",
      remember: false,
    });
  });

  it("lets a saved password fill an empty field and passes the remember flag", async () => {
    const mock = createMockApi({
      settings: { ...sampleSettings, enableIpDirect: true },
      connect_lan: connectedSession(),
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    const address = document.querySelector<HTMLInputElement>("#lan-address");
    if (!address) throw new Error("LAN form inputs missing");
    await user.type(address, "192.168.1.20");
    await user.click(document.querySelector<HTMLInputElement>("#lan-remember")!);
    await user.click(document.querySelector<HTMLButtonElement>("#lan-connect")!);

    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "connect_lan")).toBe(true);
    });
    const call = mock.calls.find((entry) => entry.command === "connect_lan");
    expect(call?.args).toEqual({
      address: "192.168.1.20",
      port: 52888,
      password: "",
      remember: true,
    });
  });

  it("rejects an empty address and a password that is not six characters", async () => {
    const mock = createMockApi({
      settings: { ...sampleSettings, enableIpDirect: true },
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await user.click(document.querySelector<HTMLButtonElement>("#lan-connect")!);
    expect(
      await screen.findByText("填写主机名或 IPv4 地址，不含协议和路径"),
    ).toBeInTheDocument();
    expect(mock.calls.some((call) => call.command === "connect_lan")).toBe(false);

    const address = document.querySelector<HTMLInputElement>("#lan-address");
    const password = document.querySelector<HTMLInputElement>("#lan-connect-password");
    if (!address || !password) throw new Error("LAN form inputs missing");
    await user.type(address, "10.0.0.5");
    await user.type(password, "abc12");
    await user.click(document.querySelector<HTMLButtonElement>("#lan-connect")!);
    expect(
      await screen.findByText("密码必须为 6 位英文字母或数字。"),
    ).toBeInTheDocument();
    expect(mock.calls.some((call) => call.command === "connect_lan")).toBe(false);
  });

  it("fills the IP form from a LAN recent connection", async () => {
    const mock = createMockApi({
      settings: { ...sampleSettings, enableIpDirect: true },
      recent_connections: [
        {
          remoteId: "lan-192.168.1.30-6001",
          hostName: "",
          platform: "",
          connectedAt: 1,
          preview: null,
          online: null,
          kind: "lan_direct",
          controllerId: "",
        },
      ],
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    const row = await waitFor(() => {
      const found = document.querySelector<HTMLElement>("#recent-list .recent-row");
      if (!found) throw new Error("recent row missing");
      return found;
    });
    await user.click(within(row).getByRole("button", { name: "连接" }));

    expect(document.querySelector<HTMLInputElement>("#lan-address")?.value).toBe(
      "192.168.1.30",
    );
    expect(document.querySelector<HTMLInputElement>("#lan-connect-port")?.value).toBe(
      "6001",
    );
  });

  it("shows incoming records without a connect action", async () => {
    const mock = createMockApi({
      settings: { ...sampleSettings, enableIpDirect: true },
      recent_connections: [
        {
          remoteId: "incoming-" + "a".repeat(64),
          hostName: "Host",
          platform: "macos",
          connectedAt: 1,
          preview: null,
          online: null,
          kind: "incoming_cloud",
          controllerId: "123456789",
        },
      ],
    });
    render(<App api={mock.api} />);

    const row = await waitFor(() => {
      const found = document.querySelector<HTMLElement>("#recent-list .recent-row");
      if (!found) throw new Error("recent row missing");
      return found;
    });
    expect(within(row).getByText("被控记录")).toBeInTheDocument();
    expect(within(row).getByText("123456789")).toBeInTheDocument();
    expect(within(row).queryByRole("button", { name: "连接" })).toBeNull();
  });

  it("connects from a pasted connection link and locks the parsed fields", async () => {
    const mock = createMockApi({
      settings: { ...sampleSettings, enableIpDirect: true },
      connect_lan: connectedSession(),
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    const link = document.querySelector<HTMLInputElement>("#lan-link");
    if (!link) throw new Error("connection link field missing");
    await user.type(link, "cacr://10.0.0.9:6001?p=Zx9Y8w");

    await waitFor(() => {
      expect(document.querySelector<HTMLInputElement>("#lan-address")?.value).toBe(
        "10.0.0.9",
      );
    });
    expect(document.querySelector<HTMLInputElement>("#lan-connect-port")?.value).toBe(
      "6001",
    );
    expect(
      document.querySelector<HTMLInputElement>("#lan-connect-password")?.value,
    ).toBe("Zx9Y8w");
    expect(document.querySelector<HTMLInputElement>("#lan-address")?.disabled).toBe(
      true,
    );

    await user.click(document.querySelector<HTMLButtonElement>("#lan-connect")!);
    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "connect_lan")).toBe(true);
    });
    const call = mock.calls.find((entry) => entry.command === "connect_lan");
    expect(call?.args).toEqual({
      address: "10.0.0.9",
      port: 6001,
      password: "Zx9Y8w",
      remember: false,
    });
  });
});