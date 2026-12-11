import { useEffect } from "react";
import { useApp } from "../state/AppContext";

export function HostView() {
  const { t, host, startHost, stopHost, showToast } = useApp();
  const running = Boolean(host?.running);
  const managed = Boolean(host?.managed);

  useEffect(() => {
    if (host?.error) showToast(host.error, true);
  }, [host, showToast]);

  return (
    <article className="panel host">
      <div className="panel-heading">
        <h2 data-i18n="远程控制">{t("远程控制")}</h2>
        <span id="host-status" className="badge">
          {running ? t("已开启") : t("未连接")}
        </span>
      </div>
      {!managed && (
        <div className="device-id-row">
          <button
            id="host-start"
            className="primary"
            type="button"
            data-i18n="开启"
            disabled={running}
            onClick={() => void startHost()}
          >
            {t("开启")}
          </button>
          <button
            id="host-stop"
            className="ghost"
            type="button"
            data-i18n="断开"
            disabled={!running}
            onClick={() => void stopHost()}
          >
            {t("断开")}
          </button>
        </div>
      )}
      {managed && (
        <p className="muted" data-i18n="系统服务托管">
          {t("系统服务托管")}
        </p>
      )}
      <dl className="facts">
        <div>
          <dt data-i18n="设备 ID">{t("设备 ID")}</dt>
          <dd id="host-peer">{host && host.peerId ? host.peerId : "—"}</dd>
        </div>
        <div>
          <dt data-i18n="设备">{t("设备")}</dt>
          <dd id="host-controllers">
            {host && host.controllers && host.controllers.length
              ? host.controllers.join(", ")
              : "—"}
          </dd>
        </div>
        <div>
          <dt data-i18n="显示器">{t("显示器")}</dt>
          <dd id="host-displays">{host ? String(host.displays) : "—"}</dd>
        </div>
      </dl>
    </article>
  );
}
