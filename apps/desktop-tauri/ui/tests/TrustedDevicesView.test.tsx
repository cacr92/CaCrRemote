import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { App } from "../src/App";
import type { TrustedDeviceDto } from "../src/lib/types";
import { createMockApi } from "./testUtils";

const devices: TrustedDeviceDto[] = [
  {
    publicKey: "pk-alice",
    name: "Alice",
    deviceId: "111111111",
    fingerprint: "AA:BB:CC",
  },
  {
    publicKey: "pk-unnamed",
    name: "",
    deviceId: "222222222",
    fingerprint: "DD:EE:FF",
  },
];

describe("TrustedDevicesView", () => {
  it("lists devices, reveals a fingerprint and removes trust", async () => {
    const mock = createMockApi({ trusted_devices: devices });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await waitFor(() => {
      expect(document.querySelectorAll(".trusted-row").length).toBe(2);
    });
    expect(screen.getByText("Alice")).toBeInTheDocument();
    // A device without a name is labelled with its id.
    const rows = document.querySelectorAll(".trusted-row");
    expect(rows[1].querySelector("strong")?.textContent).toBe("222222222");
    expect(document.querySelector("#trusted-count")?.textContent).toBe("2");

    const fingerprints = document.querySelectorAll<HTMLElement>("code.fingerprint");
    expect(fingerprints[0].hidden).toBe(true);
    await user.click(screen.getAllByRole("button", { name: "查看指纹" })[0]);
    expect(fingerprints[0].hidden).toBe(false);
    expect(screen.getByRole("button", { name: "收起指纹" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "收起指纹" }));
    expect(fingerprints[0].hidden).toBe(true);

    await user.click(screen.getAllByRole("button", { name: "移除信任" })[0]);
    await waitFor(() => {
      const call = mock.calls.find((entry) => entry.command === "remove_trusted_device");
      expect(call?.args?.publicKey).toBe("pk-alice");
    });
    expect(confirm).toHaveBeenCalledWith("移除信任?");
  });

  it("does not remove trust when the confirmation is declined", async () => {
    const mock = createMockApi({ trusted_devices: devices });
    vi.spyOn(window, "confirm").mockReturnValue(false);
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await waitFor(() => {
      expect(document.querySelectorAll(".trusted-row").length).toBe(2);
    });
    await user.click(screen.getAllByRole("button", { name: "移除信任" })[0]);
    expect(mock.calls.some((entry) => entry.command === "remove_trusted_device")).toBe(false);
  });

  it("shows the empty state when nothing is trusted", async () => {
    const mock = createMockApi({ trusted_devices: [] });
    render(<App api={mock.api} />);

    await waitFor(() => {
      expect(screen.getByText("暂无可信设备")).toBeInTheDocument();
    });
    expect(document.querySelector("#trusted-count")?.textContent).toBe("");
  });

  it("shows why the list failed to load instead of claiming it is empty", async () => {
    const mock = createMockApi({
      trusted_devices: () => {
        throw new Error("keychain locked");
      },
    });
    render(<App api={mock.api} />);

    await waitFor(() => {
      expect(screen.getByText("Error: keychain locked")).toBeInTheDocument();
    });
    expect(screen.queryByText("暂无可信设备")).not.toBeInTheDocument();
  });
});