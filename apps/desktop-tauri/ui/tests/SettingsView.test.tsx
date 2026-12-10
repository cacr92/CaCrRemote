import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../src/App";
import { createMockApi } from "./testUtils";

describe("SettingsView", () => {
  it("saves the gathered form through the typed command", async () => {
    const mock = createMockApi();
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    const port = document.querySelector<HTMLInputElement>("#signal-port-input");
    if (!port) throw new Error("port field missing");
    await waitFor(() => expect(port.value).toBe("9099"));

    await user.click(screen.getByRole("radio", { name: "IP 连接" }));
    await user.click(screen.getByRole("checkbox", { name: "启用 IP 连接" }));
    await user.clear(port);
    await user.type(port, "9443");
    await user.click(screen.getByRole("button", { name: "保存" }));

    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "save_settings")).toBe(true);
    });
    const call = mock.calls.find((entry) => entry.command === "save_settings");
    expect(call?.args?.settings).toMatchObject({
      directIpMode: true,
      enableIpDirect: true,
      signalServerPort: 9443,
      proxyUrl: "proxy.example:8080",
      proxyUsername: "user",
      videoEncodeFormat: 1,
      privacyMode: 1,
      languageSetting: 0,
    });
    expect(await screen.findByText(/已保存并生效/)).toBeInTheDocument();
  });
});
