import { describe, expect, it } from "vitest";
import {
  fileSize,
  fileStateLabel,
  formatBitrate,
  formatRtt,
  joinRemotePath,
  linkify,
  mouseFlag,
  pointerPosition,
  remoteDropPoint,
  sessionStatusKey,
  transferStatus,
  trimUrl,
  wheelPixels,
  webUrl,
} from "../src/lib/format";

describe("file sizes and paths", () => {
  it("formats byte counts with binary units", () => {
    expect(fileSize(0)).toBe("0 B");
    expect(fileSize(1024)).toBe("1.0 KB");
    expect(fileSize(1536)).toBe("1.5 KB");
    expect(fileSize(1048576)).toBe("1.0 MB");
  });

  it("joins remote paths with the base separator", () => {
    expect(joinRemotePath("/home/user", "file.txt")).toBe("/home/user/file.txt");
    expect(joinRemotePath("/home/user/", "file.txt")).toBe("/home/user/file.txt");
    expect(joinRemotePath("C:\\Users", "file.txt")).toBe("C:\\Users\\file.txt");
    expect(joinRemotePath("C:\\Users\\", "file.txt")).toBe("C:\\Users\\file.txt");
  });
});

describe("web urls", () => {
  it("accepts http(s) links and rejects userinfo and control characters", () => {
    expect(webUrl("https://example.com/a?b=c")).toBe(true);
    expect(webUrl("http://example.com")).toBe(true);
    expect(webUrl("https://evil.example@")).toBe(false);
    expect(webUrl("ftp://example.com")).toBe(false);
    expect(webUrl("https://exa mple.com")).toBe(false);
    expect(webUrl("https://example.com/<script>")).toBe(false);
  });

  it("trims sentence punctuation and unmatched closing parens", () => {
    expect(trimUrl("https://example.com/x.")).toBe("https://example.com/x");
    expect(trimUrl("https://example.com/x).")).toBe("https://example.com/x");
    expect(trimUrl("https://example.com/x(1)")).toBe("https://example.com/x(1)");
  });
});

describe("linkify", () => {
  it("turns labelled and bare URLs into link tokens", () => {
    const tokens = linkify("[docs](https://a.example) and https://b.example/x,");
    expect(tokens).toEqual([
      { type: "link", label: "docs", url: "https://a.example", trailing: "" },
      { type: "text", text: " and " },
      {
        type: "link",
        label: "https://b.example/x",
        url: "https://b.example/x",
        trailing: ",",
      },
    ]);
  });

  it("keeps unsafe targets as plain text", () => {
    expect(linkify("https://evil.example@")).toEqual([
      { type: "text", text: "https://evil.example@" },
    ]);
  });
});

describe("session and wheel helpers", () => {
  it("maps session signals to badge labels", () => {
    expect(sessionStatusKey({ signal: "connected" })).toBe("已连接");
    expect(sessionStatusKey({ signal: "failed" })).toBe("连接失败");
    expect(sessionStatusKey({ signal: "tls-cert-error" })).toBe("连接失败");
    expect(sessionStatusKey({ signal: "idle" })).toBe("未连接");
  });

  it("formats rtt and bitrate", () => {
    expect(formatRtt(12.4)).toBe("12 ms");
    expect(formatRtt(-1)).toBe("—");
    expect(formatBitrate(250000)).toBe("250 kbps");
    expect(formatBitrate(0)).toBe("—");
  });

  it("converts wheel deltas to the host pixel scale", () => {
    expect(wheelPixels({ deltaY: -120, deltaX: 0, deltaMode: 0 }, true)).toBe(60);
    expect(wheelPixels({ deltaY: 3, deltaX: 0, deltaMode: 1 }, true)).toBe(-180);
    expect(wheelPixels({ deltaY: 1, deltaX: 0, deltaMode: 2 }, true)).toBe(-600);
    expect(wheelPixels({ deltaY: 20, deltaX: 0, deltaMode: 0 }, true)).toBe(-20);
  });

  it("maps mouse buttons and clamps pointer coordinates", () => {
    expect(mouseFlag(0, true)).toBe(1);
    expect(mouseFlag(0, false)).toBe(2);
    expect(mouseFlag(2, true)).toBe(3);
    expect(mouseFlag(1, false)).toBe(6);
    expect(
      pointerPosition(150, 50, { left: 100, top: 0, width: 100, height: 100 }),
    ).toEqual({ x: 0.5, y: 0.5 });
    expect(
      pointerPosition(500, 500, { left: 100, top: 0, width: 100, height: 100 }),
    ).toEqual({ x: 1, y: 1 });
  });

  it("maps a drop onto the selected display's screen coordinates", () => {
    const bounds = { left: 100, top: 50, width: 200, height: 100 };
    const display = { left: 1920, top: 0, right: 4480, bottom: 1440 };
    expect(remoteDropPoint(200, 100, bounds, display)).toEqual({ x: 3200, y: 720 });
    expect(remoteDropPoint(500, 500, bounds, display)).toEqual({ x: 4479, y: 1439 });
    expect(remoteDropPoint(0, 0, { left: 0, top: 0, width: 0, height: 10 }, display)).toBeNull();
  });

  it("translates file states and transfer progress", () => {
    expect(fileStateLabel("completed", (key) => key)).toBe("传输完成");
    expect(fileStateLabel("odd", (key) => key)).toBe("odd");
    expect(transferStatus({ status: "idle", received: 50, total: 200 }, (key) => key)).toBe(
      "正在接收 25%",
    );
    expect(transferStatus({ status: "completed", received: 0, total: 0 }, (key) => key)).toBe(
      "已完成",
    );
  });
});
