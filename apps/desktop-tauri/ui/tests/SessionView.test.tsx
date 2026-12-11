import { fireEvent, render, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../src/App";
import { connectedSession, createMockApi } from "./testUtils";

describe("SessionView", () => {
  it("renders a connected snapshot and enables stop", async () => {
    const mock = createMockApi({
      session_snapshot: connectedSession(),
      wheel_sensitivity: 120,
    });
    render(<App api={mock.api} />);

    await waitFor(() => {
      expect(document.querySelector("#session-status")?.textContent).toBe("已连接");
    });
    expect(document.querySelector("#session-local")?.textContent).toBe(
      "10.0.0.1:5000 → 10.0.0.2:6000",
    );
    expect(document.querySelector("#session-rtt")?.textContent).toBe("12 ms");
    expect(document.querySelector("#session-bitrate")?.textContent).toBe("250 kbps");
    expect(
      document.querySelector<HTMLButtonElement>("#session-connect")?.disabled,
    ).toBe(true);
    expect(document.querySelector<HTMLButtonElement>("#session-stop")?.disabled).toBe(false);
    expect(document.querySelector("#session-display-field")?.hasAttribute("hidden")).toBe(
      false,
    );
    await waitFor(() => {
      expect(document.querySelector<HTMLSelectElement>("#session-display")?.value).toBe("1");
    });
    expect(document.querySelector<HTMLSelectElement>("#session-resolution")?.value).toBe(
      "0",
    );
    expect(document.querySelector<HTMLSelectElement>("#session-quality")?.value).toBe("1");
    expect(document.querySelector<HTMLSelectElement>("#session-frame-rate")?.value).toBe(
      "60",
    );
    expect(document.querySelector<HTMLSelectElement>("#session-preference")?.value).toBe(
      "2",
    );
    expect(document.querySelector("#session-privacy")?.textContent).toBe("隐私屏：已开启");
    expect(document.querySelector("#session-privacy-unlock")?.hasAttribute("hidden")).toBe(
      false,
    );
    await waitFor(() => {
      expect(document.querySelector<HTMLInputElement>("#session-wheel")?.value).toBe("120");
    });
  });

  it("stops the session through the control and audio commands", async () => {
    const mock = createMockApi({ session_snapshot: connectedSession() });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await waitFor(() => {
      expect(
        document.querySelector<HTMLButtonElement>("#session-stop")?.disabled,
      ).toBe(false);
    });
    const stop = document.querySelector<HTMLButtonElement>("#session-stop");
    if (!stop) throw new Error("stop button missing");
    await user.click(stop);

    await waitFor(() => {
      expect(mock.calls.some((call) => call.command === "stop_session")).toBe(true);
    });
    expect(
      mock.calls.some(
        (call) =>
          call.command === "session_set_control" && call.args?.enabled === false,
      ),
    ).toBe(true);
    expect(
      mock.calls.some(
        (call) => call.command === "session_set_audio" && call.args?.enabled === false,
      ),
    ).toBe(true);
  });

  it("shares the microphone through the session command", async () => {
    const pending = connectedSession({
      microphone: {
        supported: true,
        state: "off",
        pending: true,
        active: false,
        error: "",
      },
    });
    const mock = createMockApi({
      session_snapshot: connectedSession({
        microphone: {
          supported: true,
          state: "off",
          pending: false,
          active: false,
          error: "",
        },
      }),
      session_set_microphone: pending,
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    const control = await waitFor(() => {
      const found = document.querySelector<HTMLInputElement>("#session-control");
      if (!found) throw new Error("control toggle missing");
      return found;
    });
    await user.click(control);
    const microphone = await waitFor(() => {
      const found = document.querySelector<HTMLButtonElement>("#session-microphone");
      if (!found) throw new Error("microphone button missing");
      return found;
    });
    expect(microphone.disabled).toBe(false);
    expect(microphone.textContent).toBe("共享麦克风");
    await user.click(microphone);

    await waitFor(() => {
      expect(
        mock.calls.some(
          (call) =>
            call.command === "session_set_microphone" && call.args?.enabled === true,
        ),
      ).toBe(true);
    });
    await waitFor(() => {
      expect(document.querySelector("#session-microphone")?.textContent).toBe("连接中…");
    });
  });

  it("lets each device opt out of clipboard sync", async () => {
    const mock = createMockApi({
      session_snapshot: connectedSession(),
      session_clipboard_sync: true,
      session_set_clipboard_sync: false,
    });
    render(<App api={mock.api} />);

    const toggle = await waitFor(() => {
      const found = document.querySelector<HTMLInputElement>("#session-clipboard-sync");
      if (!found) throw new Error("clipboard toggle missing");
      return found;
    });
    await waitFor(() => {
      expect(document.querySelector<HTMLInputElement>("#session-clipboard-sync")?.checked).toBe(
        true,
      );
    });
    fireEvent.click(toggle);
    await waitFor(() => {
      expect(
        mock.calls.some(
          (call) =>
            call.command === "session_set_clipboard_sync" && call.args?.enabled === false,
        ),
      ).toBe(true);
    });
  });

  it("passes the device ID and password to start_session", async () => {
    const mock = createMockApi({ start_session: connectedSession() });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    const id = await waitFor(() => {
      const found = document.querySelector<HTMLInputElement>("#remote-id");
      if (!found) throw new Error("id input missing");
      return found;
    });
    await user.type(id, "987654321");
    await user.type(
      document.querySelector<HTMLInputElement>("#id-connect-password")!,
      "Abc123",
    );
    await user.click(document.querySelector<HTMLButtonElement>("#session-connect")!);

    await waitFor(() => {
      expect(
        mock.calls.some(
          (call) =>
            call.command === "start_session" &&
            call.args?.remoteId === "987654321@Abc123",
        ),
      ).toBe(true);
    });
  });

  it("asks the backend to remember the device password", async () => {
    const mock = createMockApi({ start_session: connectedSession() });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    const id = await waitFor(() => {
      const found = document.querySelector<HTMLInputElement>("#remote-id");
      if (!found) throw new Error("id input missing");
      return found;
    });
    await user.type(id, "987654321");
    await user.click(document.querySelector<HTMLInputElement>("#id-remember")!);
    await user.click(document.querySelector<HTMLButtonElement>("#session-connect")!);

    await waitFor(() => {
      const call = mock.calls.find((entry) => entry.command === "start_session");
      expect(call?.args).toEqual({ remoteId: "987654321", remember: true });
    });
  });

  it("types layout text instead of key edges on a text host", async () => {
    const mock = createMockApi({
      session_snapshot: connectedSession({ hostPlatform: "macos", textInput: true }),
    });
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#session-status")?.textContent).toBe("已连接");
    });
    const keyboard = document.querySelector<HTMLTextAreaElement>("#session-keyboard");
    if (!keyboard) throw new Error("keyboard input missing");

    fireEvent.keyDown(keyboard, { key: "é", keyCode: 233 });
    await waitFor(() => {
      expect(
        mock.calls.some(
          (call) => call.command === "session_text" && call.args?.text === "é",
        ),
      ).toBe(true);
    });
    fireEvent.keyUp(keyboard, { key: "é", keyCode: 233 });
    expect(mock.calls.some((call) => call.command === "session_key")).toBe(false);
  });

  it("forwards composed text and suppresses the keys an IME owns", async () => {
    const mock = createMockApi({
      session_snapshot: connectedSession({ hostPlatform: "windows", textInput: true }),
    });
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#session-status")?.textContent).toBe("已连接");
    });
    const keyboard = document.querySelector<HTMLTextAreaElement>("#session-keyboard");
    if (!keyboard) throw new Error("keyboard input missing");

    fireEvent.keyDown(keyboard, { key: "Process", keyCode: 229 });
    fireEvent.compositionEnd(keyboard, { data: "你" });
    await waitFor(() => {
      expect(
        mock.calls.some(
          (call) => call.command === "session_text" && call.args?.text === "你",
        ),
      ).toBe(true);
    });
    fireEvent.keyUp(keyboard, { key: "Process", keyCode: 229 });
    expect(mock.calls.some((call) => call.command === "session_key")).toBe(false);
  });

  it("lets the local IME compose dead keys and sends only committed text", async () => {
    const mock = createMockApi({
      session_snapshot: connectedSession({ hostPlatform: "macos", textInput: true }),
    });
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#session-status")?.textContent).toBe("已连接");
    });
    const keyboard = document.querySelector<HTMLTextAreaElement>("#session-keyboard");
    if (!keyboard) throw new Error("keyboard input missing");

    fireEvent.keyDown(keyboard, { key: "Dead", code: "Quote", keyCode: 222 });
    fireEvent.keyUp(keyboard, { key: "Dead", code: "Quote", keyCode: 222 });
    fireEvent.compositionEnd(keyboard, { data: "é" });
    await waitFor(() => {
      expect(
        mock.calls.some(
          (call) => call.command === "session_text" && call.args?.text === "é",
        ),
      ).toBe(true);
    });
    expect(mock.calls.some((call) => call.command === "session_key")).toBe(false);
  });

  it("keeps Ctrl+Alt+F local and tracks the remote keyboard focus", async () => {
    const mock = createMockApi({ session_snapshot: connectedSession() });
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#session-status")?.textContent).toBe("已连接");
    });
    const keyboard = document.querySelector<HTMLTextAreaElement>("#session-keyboard");
    if (!keyboard) throw new Error("keyboard input missing");

    fireEvent.focus(keyboard);
    expect(
      mock.calls.some(
        (call) => call.command === "session_keyboard_focus" && call.args?.focused === true,
      ),
    ).toBe(true);

    fireEvent.keyDown(keyboard, {
      key: "f",
      code: "KeyF",
      keyCode: 70,
      ctrlKey: true,
      altKey: true,
    });
    fireEvent.keyUp(keyboard, {
      key: "f",
      code: "KeyF",
      keyCode: 70,
      ctrlKey: true,
      altKey: true,
    });
    expect(mock.calls.some((call) => call.args?.key === 70)).toBe(false);

    fireEvent.blur(keyboard);
    expect(
      mock.calls.some(
        (call) => call.command === "session_keyboard_focus" && call.args?.focused === false,
      ),
    ).toBe(true);
  });

  it("still sends key edges for typing keys on a Windows host", async () => {
    const mock = createMockApi({
      session_snapshot: connectedSession({ hostPlatform: "windows", textInput: true }),
    });
    render(<App api={mock.api} />);
    await waitFor(() => {
      expect(document.querySelector("#session-status")?.textContent).toBe("已连接");
    });
    const keyboard = document.querySelector<HTMLTextAreaElement>("#session-keyboard");
    if (!keyboard) throw new Error("keyboard input missing");

    fireEvent.keyDown(keyboard, { key: "a", code: "KeyA", keyCode: 65 });
    fireEvent.keyUp(keyboard, { key: "a", code: "KeyA", keyCode: 65 });
    await waitFor(() => {
      expect(
        mock.calls.some(
          (call) =>
            call.command === "session_key" &&
            call.args?.key === 65 &&
            call.args?.down === true &&
            call.args?.scanCode === 0x1e &&
            call.args?.extended === false,
        ),
      ).toBe(true);
    });
    expect(
      mock.calls.some(
        (call) =>
          call.command === "session_key" && call.args?.key === 65 && call.args?.down === false,
      ),
    ).toBe(true);
    expect(mock.calls.some((call) => call.command === "session_text")).toBe(false);
  });

  it("toggles group control through the session command", async () => {
    const mock = createMockApi({
      session_snapshot: connectedSession(),
      session_group_control: false,
      session_set_group_control: true,
    });
    render(<App api={mock.api} />);
    const user = userEvent.setup();

    await waitFor(() => {
      expect(document.querySelector("#session-group-control")).not.toBeNull();
    });
    const toggle = document.querySelector<HTMLInputElement>("#session-group-control");
    expect(toggle?.hidden).toBe(false);
    await user.click(toggle as HTMLInputElement);
    await waitFor(() => {
      const call = mock.calls.find((entry) => entry.command === "session_set_group_control");
      expect(call?.args?.enabled).toBe(true);
    });
  });
});
