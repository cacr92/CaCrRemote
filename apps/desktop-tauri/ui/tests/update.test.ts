import { describe, expect, it } from "vitest";
import { describeUpdate, updateStateView } from "../src/lib/update";
import type { UpdateCheckDto } from "../src/lib/types";

const t = (key: string) => key;

const failed: UpdateCheckDto = {
  status: "failed",
  currentVersion: "1.7.9",
  version: "",
  releaseName: "",
  releaseNotes: "",
  releaseDate: "",
  downloadUrl: "",
  envelope: "",
};

describe("update check text", () => {
  it("describes an available envelope install", () => {
    const described = describeUpdate(
      {
        ...failed,
        status: "available",
        version: "1.8.0",
        releaseName: "Spring",
        envelope: "signed",
        downloadUrl: "https://example.com/app.zip",
      },
      t,
    );
    expect(described.text).toBe("发现新版本 v1.8.0 · Spring");
    expect(described.envelope).toBe("signed");
    expect(described.installHidden).toBe(false);
    expect(described.downloadHidden).toBe(true);
  });

  it("offers the release page when there is no in-app envelope", () => {
    const described = describeUpdate(
      {
        ...failed,
        status: "available",
        version: "1.8.0",
        downloadUrl: "https://example.com/app.zip",
      },
      t,
    );
    expect(described.installHidden).toBe(true);
    expect(described.downloadHidden).toBe(false);
  });

  it("reports current and failed checks", () => {
    expect(
      describeUpdate({ ...failed, status: "up-to-date", currentVersion: "1.7.9" }, t).text,
    ).toBe("已是最新版本 (v1.7.9)");
    expect(describeUpdate(failed, t).text).toBe("检查更新失败，请稍后重试。");
  });
});

describe("update state text", () => {
  it("shows progress and the cancel button while downloading", () => {
    const view = updateStateView({ state: "downloading", progress: 42, error: "" }, t);
    expect(view.text).toBe("正在下载更新 42%");
    expect(view.cancelHidden).toBe(false);
    expect(view.stopPolling).toBe(false);
  });

  it("hides cancel and stops polling once ready or failed", () => {
    expect(updateStateView({ state: "ready", progress: 100, error: "" }, t)).toEqual({
      text: "正在安装…",
      cancelHidden: true,
      stopPolling: true,
    });
    expect(updateStateView({ state: "failed", progress: 0, error: "boom" }, t)).toEqual({
      text: "boom",
      cancelHidden: true,
      stopPolling: true,
    });
    expect(updateStateView({ state: "failed", progress: 0, error: "" }, t).text).toBe(
      "更新失败，请稍后重试。",
    );
  });

  it("leaves the status alone for idle states", () => {
    const view = updateStateView({ state: "idle", progress: 0, error: "" }, t);
    expect(view.text).toBeNull();
    expect(view.cancelHidden).toBe(true);
  });
});
