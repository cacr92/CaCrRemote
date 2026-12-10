import { formatConnectedAt } from "../lib/format";
import { isIncomingRecord, parseLanRecentId } from "../lib/lan";
import { useApp } from "../state/AppContext";

export function RecentConnectionsView() {
  const {
    t,
    recentConnections,
    recentError,
    connectRecent,
    removeRecent,
    selectLanRecent,
  } = useApp();

  return (
    <article className="panel devices">
      <div className="panel-heading">
        <h2 data-i18n="设备">{t("设备")}</h2>
        <span id="device-count" className="muted">
          {recentConnections && recentConnections.length ? String(recentConnections.length) : ""}
        </span>
      </div>
      <div id="recent-list" className="recent-list">
        {recentError ? (
          <p className="muted">{recentError}</p>
        ) : !recentConnections || recentConnections.length === 0 ? (
          <p className="muted" data-i18n="连接过的设备会显示在这里，方便下次快速访问。">
            {t("连接过的设备会显示在这里，方便下次快速访问。")}
          </p>
        ) : (
          recentConnections.map((connection) => {
            const lanTarget = parseLanRecentId(connection.remoteId);
            const incoming = isIncomingRecord(connection.kind);
            const endpoint = incoming
              ? connection.controllerId
              : lanTarget
                ? lanTarget.address + ":" + lanTarget.port
                : connection.remoteId;
            return (
              <div key={connection.remoteId} className="recent-row">
                <div className="recent-preview">
                  {connection.preview ? (
                    <img src={"data:image/png;base64," + connection.preview} alt="" />
                  ) : null}
                </div>
                <div className="trusted-meta">
                  <strong>{connection.hostName || endpoint}</strong>
                  <span className="muted">{endpoint}</span>
                  <span className="muted">
                    {[connection.platform, formatConnectedAt(connection.connectedAt)]
                      .filter(Boolean)
                      .join(" · ")}
                  </span>
                  {incoming ? (
                    <span className="muted">{t("被控记录")}</span>
                  ) : !lanTarget && (connection.online === true || connection.online === false) ? (
                    <span className={"presence" + (connection.online ? " is-online" : "")}>
                      {t(connection.online ? "在线" : "离线")}
                    </span>
                  ) : null}
                </div>
                <div className="trusted-actions">
                  {incoming ? null : (
                    <button
                      className="ghost"
                      type="button"
                      onClick={() =>
                        lanTarget
                          ? selectLanRecent(lanTarget.address, lanTarget.port)
                          : connectRecent(connection.remoteId)
                      }
                    >
                      {t("连接")}
                    </button>
                  )}
                  <button
                    className="ghost"
                    type="button"
                    onClick={() => void removeRecent(connection.remoteId)}
                  >
                    {t("删除")}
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
