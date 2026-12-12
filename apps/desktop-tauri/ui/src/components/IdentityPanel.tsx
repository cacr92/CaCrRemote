import { useEffect } from "react";
import { useApp } from "../state/AppContext";

export function IdentityPanel() {
  const { t, settings, deviceId, lan, lanStatus, showToast } = useApp();
  const visible = Boolean(settings);

  useEffect(() => {
    if (!visible) return;
    void lanStatus();
    const timer = setInterval(() => void lanStatus(), 1000);
    return () => clearInterval(timer);
  }, [visible, lanStatus]);

  const identity = lan?.identity || deviceId;
  const addresses = Array.isArray(lan?.addresses) ? lan.addresses : [];
  const endpoints = addresses.map((entry) => entry.address + ":" + entry.port);
  const endpoint = endpoints.join(", ") || "—";

  const copyEndpoint = async () => {
    try {
      await navigator.clipboard.writeText(endpoints.join(", "));
      showToast(t("IP 和端口已复制"));
    } catch (error) {
      showToast(String(error), true);
    }
  };

  return (
    <article className="panel identity">
      <div className="panel-heading">
        <h2 data-i18n="设备 ID">{t("设备 ID")}</h2>
        <span id="connection-mode" className="badge">
          {settings ? t("IP 连接") : ""}
        </span>
      </div>
      <div className="device-id-row">
        <code id="device-id">{identity || "—"}</code>
        <button
          id="copy-id"
          className="ghost"
          data-i18n="复制 IP 和端口"
          disabled={endpoints.length === 0}
          onClick={() => void copyEndpoint()}
        >
          {t("复制 IP 和端口")}
        </button>
      </div>
      <dl className="facts">
        <div>
          <dt data-i18n="本机 IP / 端口">{t("本机 IP / 端口")}</dt>
          <dd id="local-endpoint">{endpoint}</dd>
        </div>
      </dl>
    </article>
  );
}
