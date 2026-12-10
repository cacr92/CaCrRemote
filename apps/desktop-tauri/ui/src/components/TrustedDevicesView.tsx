import { useState } from "react";
import { useApp } from "../state/AppContext";

export function TrustedDevicesView() {
  const { t, trustedDevices, trustedError, removeTrustedDevice } = useApp();
  const [shownFingerprints, setShownFingerprints] = useState<Set<string>>(new Set());

  const toggleFingerprint = (publicKey: string) => {
    setShownFingerprints((current) => {
      const next = new Set(current);
      if (next.has(publicKey)) next.delete(publicKey);
      else next.add(publicKey);
      return next;
    });
  };

  return (
    <article className="panel trusted-devices">
      <div className="panel-heading">
        <h2 data-i18n="管理可信设备">{t("管理可信设备")}</h2>
        <span id="trusted-count" className="muted">
          {trustedDevices && trustedDevices.length ? String(trustedDevices.length) : ""}
        </span>
      </div>
      <div id="trusted-list" className="trusted-list">
        {trustedError ? (
          <p className="muted">{trustedError}</p>
        ) : !trustedDevices || trustedDevices.length === 0 ? (
          <p className="muted" data-i18n="暂无可信设备">
            {t("暂无可信设备")}
          </p>
        ) : (
          trustedDevices.map((device) => {
            const shown = shownFingerprints.has(device.publicKey);
            return (
              <div key={device.publicKey} className="trusted-row">
                <div className="trusted-meta">
                  <strong>{device.name || device.deviceId}</strong>
                  <span className="muted">{device.deviceId}</span>
                  <code className="fingerprint" hidden={!shown}>
                    {device.fingerprint}
                  </code>
                </div>
                <div className="trusted-actions">
                  <button
                    className="ghost"
                    type="button"
                    onClick={() => toggleFingerprint(device.publicKey)}
                  >
                    {t(shown ? "收起指纹" : "查看指纹")}
                  </button>
                  <button
                    className="ghost"
                    type="button"
                    onClick={() => void removeTrustedDevice(device.publicKey)}
                  >
                    {t("移除信任")}
                  </button>
                </div>
              </div>
            );
          })
        )}
      </div>
    </article>
  );
}
