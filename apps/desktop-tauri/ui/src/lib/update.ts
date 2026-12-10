import type { Translator } from "./format";
import type { UpdateCheckDto, UpdateStateDto } from "./types";

export interface DescribedUpdate {
  text: string;
  envelope: string;
  url: string;
  installHidden: boolean;
  downloadHidden: boolean;
}

export function describeUpdate(result: UpdateCheckDto, t: Translator): DescribedUpdate {
  const empty: DescribedUpdate = {
    text: "",
    envelope: "",
    url: "",
    installHidden: true,
    downloadHidden: true,
  };
  if (result.status === "available") {
    const envelope = result.envelope || "";
    const url = result.downloadUrl || "";
    return {
      text:
        t("发现新版本 {0}").replace("{0}", "v" + result.version) +
        (result.releaseName ? " · " + result.releaseName : ""),
      envelope,
      url,
      installHidden: !envelope,
      downloadHidden: Boolean(envelope) || !url,
    };
  }
  if (result.status === "up-to-date") {
    return { ...empty, text: t("已是最新版本") + " (v" + result.currentVersion + ")" };
  }
  return { ...empty, text: t("检查更新失败，请稍后重试。") };
}

export interface UpdateStateView {
  text: string | null;
  cancelHidden: boolean;
  stopPolling: boolean;
}

export function updateStateView(state: UpdateStateDto, t: Translator): UpdateStateView {
  const active = ["downloading", "preparing"].includes(state.state);
  if (state.state === "downloading") {
    return {
      text: t("正在下载更新") + " " + state.progress + "%",
      cancelHidden: false,
      stopPolling: false,
    };
  }
  if (state.state === "preparing") {
    return { text: t("正在准备更新…"), cancelHidden: false, stopPolling: false };
  }
  if (state.state === "ready") {
    return { text: t("正在安装…"), cancelHidden: true, stopPolling: true };
  }
  if (state.state === "failed") {
    return {
      text: state.error || t("更新失败，请稍后重试。"),
      cancelHidden: true,
      stopPolling: true,
    };
  }
  return { text: null, cancelHidden: !active, stopPolling: false };
}

export function diagnosticsErrorMessage(code: string, t: Translator): string {
  if (code === "no_logs") return t("没有找到可导出的日志。");
  if (code === "read_failed") return t("无法读取日志，请稍后重试。");
  return t("无法保存诊断包，请选择其他位置重试。");
}
