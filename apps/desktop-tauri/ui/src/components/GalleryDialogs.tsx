import { useEffect, useRef, useState } from "react";
import { ModalDialog } from "./ModalDialog";
import { useApp } from "../state/AppContext";

export function GalleryDialogs() {
  const {
    t,
    gallery,
    galleryGroup,
    galleryDialog,
    galleryEditingDevice,
    galleryEditingAssigned,
    recentConnections,
    closeGalleryDialog,
    confirmGalleryAdd,
    saveGalleryGroup,
    saveGalleryRename,
  } = useApp();

  const [raw, setRaw] = useState("");
  const [credential, setCredential] = useState("");
  const [group, setGroup] = useState("");
  const [picked, setPicked] = useState<string[]>([]);
  const [checkedGroups, setCheckedGroups] = useState<string[]>([]);
  const [newGroup, setNewGroup] = useState("");
  const [renameValue, setRenameValue] = useState("");
  const addIdRef = useRef<HTMLInputElement | null>(null);
  const renameRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (galleryDialog === "add") {
      setRaw("");
      setCredential("");
      setGroup("");
      setPicked([]);
      window.setTimeout(() => addIdRef.current?.focus(), 0);
    } else if (galleryDialog === "group") {
      setCheckedGroups(galleryEditingAssigned);
      setNewGroup("");
    } else if (galleryDialog === "rename") {
      setRenameValue(galleryGroup);
      window.setTimeout(() => renameRef.current?.focus(), 0);
    }
  }, [galleryDialog, galleryEditingAssigned, galleryGroup]);

  const onWall = new Set(gallery?.wallIds ?? []);

  const togglePicked = (remoteId: string, checked: boolean) => {
    setPicked((current) =>
      checked ? [...current, remoteId] : current.filter((id) => id !== remoteId),
    );
  };

  const toggleGroup = (name: string, checked: boolean) => {
    setCheckedGroups((current) =>
      checked ? [...current, name] : current.filter((item) => item !== name),
    );
  };

  return (
    <>
      <ModalDialog
        id="gallery-add-dialog"
        open={galleryDialog === "add"}
        onClose={closeGalleryDialog}
      >
        <div className="panel-heading">
          <h2 data-i18n="添加设备">{t("添加设备")}</h2>
        </div>
        <label className="field">
          <span data-i18n="设备 ID">{t("设备 ID")}</span>
          <input
            id="gallery-add-id"
            ref={addIdRef}
            type="text"
            placeholder="123456789 / 192.168.1.10:4433"
            value={raw}
            onChange={(event) => setRaw(event.target.value)}
          />
        </label>
        <label className="field">
          <span data-i18n="密码">{t("密码")}</span>
          <input
            id="gallery-add-password"
            type="password"
            value={credential}
            onChange={(event) => setCredential(event.target.value)}
          />
        </label>
        <label className="field">
          <span data-i18n="分组名称（可选）">{t("分组名称（可选）")}</span>
          <input
            id="gallery-add-group"
            type="text"
            list="gallery-group-options"
            value={group}
            onChange={(event) => setGroup(event.target.value)}
          />
        </label>
        <datalist id="gallery-group-options">
          {(gallery?.groups ?? []).map((name) => (
            <option key={name} value={name} />
          ))}
        </datalist>
        <h3 data-i18n="最近连接">{t("最近连接")}</h3>
        <div id="gallery-recent" className="gallery-picker">
          {!recentConnections || recentConnections.length === 0 ? (
            <p className="muted" data-i18n="连接过的设备会显示在这里，方便下次快速访问。">
              {t("连接过的设备会显示在这里，方便下次快速访问。")}
            </p>
          ) : (
            recentConnections.map((connection) => (
              <label key={connection.remoteId} className="gallery-pick-row">
                <input
                  type="checkbox"
                  value={connection.remoteId}
                  disabled={onWall.has(connection.remoteId)}
                  checked={picked.includes(connection.remoteId)}
                  onChange={(event) =>
                    togglePicked(connection.remoteId, event.target.checked)
                  }
                />
                <span>
                  {(connection.hostName || connection.remoteId) + " · " + connection.remoteId}
                </span>
              </label>
            ))
          )}
        </div>
        <div className="gallery-dialog-actions">
          <button
            id="gallery-add-cancel"
            className="ghost"
            type="button"
            data-i18n="取消"
            onClick={closeGalleryDialog}
          >
            {t("取消")}
          </button>
          <button
            id="gallery-add-confirm"
            className="primary"
            type="button"
            data-i18n="添加"
            onClick={() => {
              void confirmGalleryAdd(raw.trim(), credential, group.trim(), picked).then(
                (saved) => {
                  if (saved) closeGalleryDialog();
                },
              );
            }}
          >
            {t("添加")}
          </button>
        </div>
      </ModalDialog>

      <ModalDialog
        id="gallery-group-dialog"
        open={galleryDialog === "group"}
        onClose={closeGalleryDialog}
      >
        <div className="panel-heading">
          <h2 data-i18n="修改分组">{t("修改分组")}</h2>
          <span id="gallery-group-device" className="muted">
            {galleryEditingDevice}
          </span>
        </div>
        <div id="gallery-group-list" className="gallery-picker">
          {(gallery?.groups ?? []).length === 0 ? (
            <p className="muted" data-i18n="未分组">
              {t("未分组")}
            </p>
          ) : (
            (gallery?.groups ?? []).map((name) => (
              <label key={name} className="gallery-pick-row">
                <input
                  type="checkbox"
                  value={name}
                  checked={checkedGroups.includes(name)}
                  onChange={(event) => toggleGroup(name, event.target.checked)}
                />
                <span>{name}</span>
              </label>
            ))
          )}
        </div>
        <label className="field">
          <span data-i18n="新建分组（可选）">{t("新建分组（可选）")}</span>
          <input
            id="gallery-group-new"
            type="text"
            value={newGroup}
            onChange={(event) => setNewGroup(event.target.value)}
          />
        </label>
        <div className="gallery-dialog-actions">
          <button
            id="gallery-group-cancel"
            className="ghost"
            type="button"
            data-i18n="取消"
            onClick={closeGalleryDialog}
          >
            {t("取消")}
          </button>
          <button
            id="gallery-group-save"
            className="primary"
            type="button"
            data-i18n="保存"
            onClick={() => {
              const names = [...checkedGroups];
              const extra = newGroup.trim();
              if (extra) names.push(extra);
              void saveGalleryGroup(names).then((saved) => {
                if (saved) closeGalleryDialog();
              });
            }}
          >
            {t("保存")}
          </button>
        </div>
      </ModalDialog>

      <ModalDialog
        id="gallery-rename-dialog"
        open={galleryDialog === "rename"}
        onClose={closeGalleryDialog}
      >
        <div className="panel-heading">
          <h2 data-i18n="重命名分组">{t("重命名分组")}</h2>
        </div>
        <label className="field">
          <span data-i18n="分组">{t("分组")}</span>
          <input
            id="gallery-rename-input"
            ref={renameRef}
            type="text"
            value={renameValue}
            onChange={(event) => setRenameValue(event.target.value)}
          />
        </label>
        <div className="gallery-dialog-actions">
          <button
            id="gallery-rename-cancel"
            className="ghost"
            type="button"
            data-i18n="取消"
            onClick={closeGalleryDialog}
          >
            {t("取消")}
          </button>
          <button
            id="gallery-rename-save"
            className="primary"
            type="button"
            data-i18n="保存"
            onClick={() => {
              void saveGalleryRename(renameValue.trim()).then((saved) => {
                if (saved) closeGalleryDialog();
              });
            }}
          >
            {t("保存")}
          </button>
        </div>
      </ModalDialog>
    </>
  );
}
