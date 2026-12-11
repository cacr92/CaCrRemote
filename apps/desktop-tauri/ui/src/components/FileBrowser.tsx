import { useCallback, useEffect, useRef, useState } from "react";
import type { LocalListing } from "../lib/types";
import { fileSize, fileStateLabel, joinRemotePath } from "../lib/format";
import { useApp } from "../state/AppContext";

export function FileBrowser() {
  const {
    api,
    t,
    fileBrowser,
    closeFileBrowser,
    readListing,
    downloadEntry,
    uploadFiles,
    transferFiles,
    cancelFileOperation,
    showToast,
  } = useApp();
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const [local, setLocal] = useState<LocalListing | null>(null);
  const [selected, setSelected] = useState<string[]>([]);

  const loadLocal = useCallback(
    (path?: string) => {
      setSelected([]);
      api
        .invoke<LocalListing>("local_directory", { path: path ?? null })
        .then(setLocal)
        .catch((error) => showToast(String(error), true));
    },
    [api, showToast],
  );

  useEffect(() => {
    if (fileBrowser.open && !local) loadLocal();
  }, [fileBrowser.open, local, loadLocal]);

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
  const selectedFiles = selected.filter(
    (path) => local?.entries.find((entry) => entry.path === path)?.directory === false,
  );

  const toggleSelected = (path: string) => {
    setSelected((current) =>
      current.includes(path)
        ? current.filter((item) => item !== path)
        : [...current, path],
    );
  };

  const uploadSelected = async () => {
    if (!selectedFiles.length || uploadDisabled) return;
    await transferFiles("upload", selectedFiles, fileBrowser.path);
    setSelected([]);
  };

  const downloadToLocal = async (path: string) => {
    if (local?.path) {
      await transferFiles("download", [path], local.path);
      return;
    }
    downloadEntry(path);
  };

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
                ]
                .join(" · ")}
              </span>
            </div>
            <span className={"transfer-status is-" + file.state}>
              {fileStateLabel(file.state, t)}
            </span>
          </div>
        ))}
      </div>

      <div className="file-browser-panes">
        <section className="file-browser-pane">
          <h3 data-i18n="本机文件">{t("本机文件")}</h3>
          <div className="device-id-row">
            <button
              id="local-browser-up"
              className="ghost"
              type="button"
              data-i18n="上一级"
              disabled={!local?.parent}
              onClick={() => loadLocal(local?.parent)}
            >
              {t("上一级")}
            </button>
            <button
              id="local-browser-refresh"
              className="ghost"
              type="button"
              data-i18n="刷新"
              onClick={() => loadLocal(local?.path)}
            >
              {t("刷新")}
            </button>
            <button
              id="local-browser-upload"
              className="ghost"
              type="button"
              data-i18n="上传选中"
              disabled={!selectedFiles.length || uploadDisabled}
              onClick={() => void uploadSelected()}
            >
              {t("上传选中")}
            </button>
          </div>
          <code id="local-browser-path">{local?.path || "—"}</code>
          <div id="local-browser-list" className="file-browser-list">
            {!local || local.entries.length === 0 ? (
              <p className="muted" data-i18n="空目录">
                {t("空目录")}
              </p>
            ) : (
              local.entries.map((entry) => (
                <div key={entry.path} className="file-browser-row">
                  {entry.directory ? (
                    <button
                      className="file-browser-name"
                      type="button"
                      onClick={() => loadLocal(entry.path)}
                    >
                      {entry.name + "/"}
                    </button>
                  ) : (
                    <>
                      <input
                        type="checkbox"
                        aria-label={entry.name}
                        checked={selected.includes(entry.path)}
                        onChange={() => toggleSelected(entry.path)}
                      />
                      <button className="file-browser-name" type="button" onClick={() => toggleSelected(entry.path)}>
                        {entry.name}
                      </button>
                    </>
                  )}
                  <span className="file-browser-meta">
                    {entry.directory ? "" : fileSize(entry.size)}
                  </span>
                </div>
              ))
            )}
          </div>
        </section>

        <section className="file-browser-pane">
          <h3 data-i18n="远程文件">{t("远程文件")}</h3>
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
          </div>
          <code id="file-browser-path">{fileBrowser.path || "—"}</code>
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
                        onClick={() => void downloadToLocal(target)}
                      >
                        {t("下载")}
                      </button>
                    )}
                  </div>
                );
              })
            )}
          </div>
        </section>
      </div>
    </dialog>
  );
}