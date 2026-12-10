import { useApp } from "../state/AppContext";

export function IdentityPanel() {
  const { t, settings, deviceId, copyDeviceId } = useApp();
  const idMode = !settings?.directIpMode;
  return (
    <article className="panel identity">
      <div className="panel-heading">
        <h2 data-i18n="设备 ID">{t("设备 ID")}</h2>
        <span id="connection-mode" className="badge">
          {settings ? t(idMode ? "ID 连接" : "IP 连接") : ""}
        </span>
      </div>
      <div className="device-id-row">
        <code id="device-id">{deviceId}</code>
        <button
          id="copy-id"
          className="ghost"
          data-i18n="复制 IP 和端口"
          disabled={deviceId === "—"}
          onClick={() => void copyDeviceId()}
        >
          {t("复制 IP 和端口")}
        </button>
      </div>
      <p className="muted" data-i18n="9 位设备 ID">
        {t("9 位设备 ID")}
      </p>
      <dl className="facts">
        <div>
          <dt data-i18n="服务器地址">{t("服务器地址")}</dt>
          <dd id="signal-host">{settings?.signalServerHost ?? "—"}</dd>
        </div>
        <div>
          <dt data-i18n="信令服务端口">{t("信令服务端口")}</dt>
          <dd id="signal-port">{settings ? String(settings.signalServerPort) : "—"}</dd>
        </div>
        <div>
          <dt data-i18n="本机 IP / 端口">{t("本机 IP / 端口")}</dt>
          <dd id="local-endpoint">
            {settings ? t(idMode ? "未连接服务器" : "IP 连接未就绪") : "—"}
          </dd>
        </div>
      </dl>
    </article>
  );
}
