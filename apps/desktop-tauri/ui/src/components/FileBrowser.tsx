import { useEffect, useRef } from "react";
import { fileSize, fileStateLabel, joinRemotePath } from "../lib/format";
import { useApp } from "../state/AppContext";

export function FileBrowser() {
  const {
    t,
    fileBrowser,
    closeFileBrowser,
    readListing,
    downloadEntry,
    uploadFiles,
    cancelFileOperation,
  } = useApp();
  const dialogRef = useRef<HTMLDialogElement | null>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (fileBrowser.open) {
      if (!dialog.open) dialog.showModal();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [fileBrowser.open]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    const handleClose = () => closeFileBrowser();
    dialog.addEventListener("close", handleClose);
    return () => dialog.removeEventListener("close", handleClose);
  }, [closeFileBrowser]);

  const uploadDisabled = !fileBrowser.path || fileBrowser.path === "@roots";

  return (
    <dialog id="file-browser" ref={dialogRef} className="file-browser panel">
      <div className="panel-heading">
        <h2 data-i18n="远程文件">{t("远程文件")}</h2>
        <div className="device-id-row">
          <button
            id="file-browser-cancel"
            className="ghost"
            type="button"
            data-i18n="取消"
            hidden={!fileBrowser.operationActive}
            onClick={() => void cancelFileOperation()}
          >
            {t("取消")}
          </button>
          <button
            id="file-browser-close"
            className="ghost"
            type="button"
            data-i18n="关闭"
            onClick={() => dialogRef.current?.close()}
          >
            {t("关闭")}
          </button>
        </div>
      </div>
      <div className="device-id-row">
        <button
          id="file-browser-up"
          className="ghost"
          type="button"
          data-i18n="上一级"
          disabled={!fileBrowser.parent}
          onClick={() => readListing(fileBrowser.parent)}
        >
          {t("上一级")}
        </button>
        <button
          id="file-browser-refresh"
          className="ghost"
          type="button"
          data-i18n="刷新"
          onClick={() => readListing(fileBrowser.path)}
        >
          {t("刷新")}
        </button>
        <button
          id="file-browser-upload"
          className="ghost"
          type="button"
          data-i18n="上传"
          disabled={uploadDisabled}
          onClick={() => void uploadFiles()}
        >
          {t("上传")}
        </button>
        <code id="file-browser-path">{fileBrowser.path || "—"}</code>
      </div>
      <p id="file-browser-status" className="muted" hidden={!fileBrowser.status}>
        {fileBrowser.status ?? ""}
      </p>
      <div id="file-browser-transfers" className="transfer-list">
        {fileBrowser.operationFiles.map((file) => (
          <div key={file.name + "-" + file.state} className="transfer-row">
            <div className="trusted-meta">
              <strong>{file.name}</strong>
              <span className="muted">
                {[
                  t(file.direction === "download" ? "下载" : "上传"),
                  fileSize(file.bytes) + " / " + fileSize(file.total),
                ].join(" · ")}
              </span>
            </div>
            <span className={"transfer-status is-" + file.state}>
              {fileStateLabel(file.state, t)}
            </span>
          </div>
        ))}
      </div>
      <div id="file-browser-list" className="file-browser-list">
        {fileBrowser.entries.length === 0 ? (
          <p className="muted" data-i18n="空目录">
            {t("空目录")}
          </p>
        ) : (
          fileBrowser.entries.map((entry) => {
            const target = entry.path || joinRemotePath(fileBrowser.path, entry.name);
            return (
              <div key={target} className="file-browser-row">
                <button
                  className="file-browser-name"
                  type="button"
                  disabled={!entry.directory}
                  onClick={() => readListing(target)}
                >
                  {entry.directory ? entry.name + "/" : entry.name}
                </button>
                <span className="file-browser-meta">
                  {[entry.directory ? "" : fileSize(entry.size), entry.modified || ""]
                    .filter(Boolean)
                    .join(" · ")}
                </span>
                {entry.directory ? null : (
                  <button
                    className="ghost"
                    type="button"
                    data-i18n="下载"
                    onClick={() => void downloadEntry(target)}
                  >
                    {t("下载")}
                  </button>
                )}
              </div>
            );
          })
        )}
      </div>
    </dialog>
  );
}
