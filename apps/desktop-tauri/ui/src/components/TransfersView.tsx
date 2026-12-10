import { transferStatus } from "../lib/format";
import { useApp } from "../state/AppContext";

export function TransfersView() {
  const { t, transfers } = useApp();
  return (
    <article className="panel received-files">
      <div className="panel-heading">
        <h2 data-i18n="接收的文件">{t("接收的文件")}</h2>
        <span id="file-transfer-count" className="muted">
          {transfers.length ? String(transfers.length) : ""}
        </span>
      </div>
      <div id="file-transfer-list" className="transfer-list">
        {transfers.length === 0 ? (
          <p className="muted" data-i18n="暂无接收的文件">
            {t("暂无接收的文件")}
          </p>
        ) : (
          transfers.map((file) => (
            <div key={file.id} className="transfer-row">
              <div className="trusted-meta">
                <strong>{file.name}</strong>
                <span className="muted">{file.remote}</span>
              </div>
              <span className={"transfer-status is-" + file.status}>
                {transferStatus(file, t)}
              </span>
            </div>
          ))
        )}
      </div>
    </article>
  );
}
