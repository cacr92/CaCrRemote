import { describe, expect, it } from "vitest";
import {
  formToSettings,
  isMacController,
  isValidSignalPort,
  settingsToForm,
  swapModifierLabels,
} from "../src/lib/settings";
import { sampleSettings } from "./testUtils";

describe("settings form mapping", () => {
  it("populates every field from the DTO", () => {
    const form = settingsToForm(sampleSettings);
    expect(form.connectionMode).toBe("id");
    expect(form.signalServerPort).toBe("9099");
    expect(form.proxyUrl).toBe("  proxy.example:8080  ");
    expect(form.videoEncodeFormat).toBe(1);
    expect(form.privacyMode).toBe(1);
    expect(form.fileTransferSavePath).toBe("/tmp/downloads");
  });

  it("gathers fields back into a DTO with trimmed proxy values", () => {
    const form = settingsToForm(sampleSettings);
    const next = formToSettings(
      {
        ...form,
        connectionMode: "ip",
        enableIpDirect: true,
        ipDirectOnly: true,
        signalServerPort: "9443",
        proxyUrl: "  proxy.example:9099  ",
        proxyUsername: "  user  ",
        privacyMode: 2,
        forceRelay: true,
        autoVirtualDisplay: false,
        muteLocalAudio: true,
      },
      sampleSettings,
    );
    expect(next.directIpMode).toBe(true);
    expect(next.enableIpDirect).toBe(true);
    expect(next.ipDirectOnly).toBe(true);
    expect(next.signalServerPort).toBe(9443);
    expect(next.proxyUrl).toBe("proxy.example:9099");
    expect(next.proxyUsername).toBe("user");
    expect(next.proxyCredential).toBe("secret");
    expect(next.privacyMode).toBe(2);
    expect(next.forceRelay).toBe(true);
    expect(next.autoVirtualDisplay).toBe(false);
    expect(next.muteLocalAudio).toBe(true);
    expect(next.languageSetting).toBe(sampleSettings.languageSetting);
  });

  it("keeps the stored port when the field is cleared", () => {
    const form = settingsToForm(sampleSettings);
    const next = formToSettings({ ...form, signalServerPort: "" }, sampleSettings);
    expect(next.signalServerPort).toBe(sampleSettings.signalServerPort);
  });

  it("validates the signaling port range", () => {
    expect(isValidSignalPort(1)).toBe(true);
    expect(isValidSignalPort(65535)).toBe(true);
    expect(isValidSignalPort(0)).toBe(false);
    expect(isValidSignalPort(65536)).toBe(false);
  });
});

describe("modifier swap copy", () => {
  it("chooses the controller-side labels", () => {
    expect(isMacController("Mozilla/5.0 (Macintosh)")).toBe(true);
    expect(isMacController("Mozilla/5.0 (Windows NT 10.0)")).toBe(false);
    expect(swapModifierLabels(true).labelKey).toContain("Windows");
    expect(swapModifierLabels(false).hintKey).toContain("Ctrl 对应 Command");
  });
});
