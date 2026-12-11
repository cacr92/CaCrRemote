import { afterEach, describe, expect, it, vi } from "vitest";
import { createTauriApi } from "../src/lib/tauri";

afterEach(() => {
  delete window.__TAURI__;
});

describe("createTauriApi", () => {
  it("reports itself unavailable when the page runs outside Tauri", async () => {
    const api = createTauriApi();

    expect(api.available).toBe(false);
    await expect(api.invoke("settings")).rejects.toThrow("Tauri API unavailable");
    const unlisten = await api.listen("session", () => undefined);
    expect(unlisten()).toBeUndefined();
    expect(api.createChannel(() => undefined)).toBeNull();
    expect(api.currentWindow()).toBeNull();
  });

  it("forwards commands and events to the injected globals", async () => {
    // vi.fn erases the generic signature Tauri's invoke needs, so cast once here.
    const invoke = vi.fn(async (command: string, args?: Record<string, unknown>) => ({
      command,
      args,
    })) as unknown as <T>(command: string, args?: Record<string, unknown>) => Promise<T>;
    const listen = vi.fn(async () => () => undefined);
    window.__TAURI__ = { core: { invoke }, event: { listen } };

    const api = createTauriApi();
    expect(api.available).toBe(true);

    await expect(api.invoke("session_start", { remoteId: "123" })).resolves.toEqual({
      command: "session_start",
      args: { remoteId: "123" },
    });
    expect(invoke).toHaveBeenCalledWith("session_start", { remoteId: "123" });

    const handler = () => undefined;
    await api.listen("host", handler);
    expect(listen).toHaveBeenCalledWith("host", handler);
  });

  it("wires a channel's onmessage to the consumer", () => {
    const received: unknown[] = [];
    class Channel {
      onmessage: ((payload: unknown) => void) | null = null;
    }
    window.__TAURI__ = { core: { Channel } };

    const channel = createTauriApi().createChannel((payload) => received.push(payload));
    expect(channel).toBeInstanceOf(Channel);

    channel?.onmessage?.("frame");
    expect(received).toEqual(["frame"]);
  });

  it("exposes the current window when Tauri provides one", async () => {
    const current = { isFullscreen: async () => true, setFullscreen: async () => undefined };
    const getCurrentWindow = vi.fn(() => current);
    window.__TAURI__ = { window: { getCurrentWindow } };

    const windowApi = createTauriApi().currentWindow();
    expect(windowApi).toBe(current);
    expect(getCurrentWindow).toHaveBeenCalledTimes(1);
    await expect(windowApi?.isFullscreen()).resolves.toBe(true);
  });
});