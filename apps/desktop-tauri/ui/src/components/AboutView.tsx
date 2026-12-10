import { useApp } from "../state/AppContext";

export function AboutView() {
  const {
    t,
    view,
    buildInfo,
    exportDiagnostics,
    updateStatus,
    updateInstallHidden,
    updateDownloadHidden,
    updateCancelHidden,
    checkUpdate,
    installUpdate,
    cancelUpdate,
    openUpdateDownload,
  } = useApp();

  return (
    <section id="view-about" className={"view" + (view === "about" ? " is-active" : "")}>
      <article className="panel about">
        <h2 data-i18n="关于 CaCrRemote">{t("关于 CaCrRemote")}</h2>
        <dl className="facts">
          <div>
            <dt data-i18n="版本">{t("版本")}</dt>
            <dd id="about-version">{buildInfo ? buildInfo.version : "—"}</dd>
          </div>
          <div>
            <dt data-i18n="源码版本">{t("源码版本")}</dt>
            <dd id="about-revision">
              {buildInfo
                ? buildInfo.cacrremoteRevision + " (" + buildInfo.cacrremoteState + ")"
                : "—"}
            </dd>
          </div>
          <div>
            <dt>MiniRTC</dt>
            <dd id="about-minirtc">
              {buildInfo
                ? buildInfo.minirtcRevision + " (" + buildInfo.minirtcState + ")"
                : "—"}
            </dd>
          </div>
        </dl>
        <p
          className="muted"
          data-i18n="将 CaCrRemote、MiniRTC 日志和基本版本信息保存为 ZIP 文件。"
        >
          {t("将 CaCrRemote、MiniRTC 日志和基本版本信息保存为 ZIP 文件。")}
        </p>
        <button
          id="export-diagnostics"
          className="ghost"
          type="button"
          data-i18n="导出诊断日志"
          onClick={() => void exportDiagnostics()}
        >
          {t("导出诊断日志")}
        </button>
        <div className="device-id-row">
          <button
            id="check-update"
            className="ghost"
            type="button"
            data-i18n="检查更新"
            onClick={() => void checkUpdate()}
          >
            {t("检查更新")}
          </button>
          <button
            id="install-update"
            className="ghost"
            type="button"
            data-i18n="安装更新"
            hidden={updateInstallHidden}
            onClick={() => void installUpdate()}
          >
            {t("安装更新")}
          </button>
          <button
            id="cancel-update"
            className="ghost"
            type="button"
            data-i18n="取消"
            hidden={updateCancelHidden}
            onClick={() => void cancelUpdate()}
          >
            {t("取消")}
          </button>
          <button
            id="update-download"
            className="ghost"
            type="button"
            data-i18n="打开发布页"
            hidden={updateDownloadHidden}
            onClick={openUpdateDownload}
          >
            {t("打开发布页")}
          </button>
        </div>
        <p id="update-status" className="muted">
          {updateStatus}
        </p>
        <p className="muted">© 2026 JUNKUN DI. GPL-3.0</p>
      </article>
    </section>
  );
}
