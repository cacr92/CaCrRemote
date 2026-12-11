import { useCallback, useEffect, useRef, useState } from "react";
import type { DragEvent } from "react";
import {
  GALLERY_BANDWIDTHS,
  GALLERY_FRAME_RATES,
  galleryAllSelected,
  galleryGeometry,
  galleryGroupOptions,
  galleryIsRenameable,
  galleryMemberMap,
  galleryPageCount,
  galleryPageIds,
  galleryVisibleIds,
} from "../lib/gallery";
import { ModalDialog } from "./ModalDialog";
import type { GalleryMember } from "../lib/types";
import { useApp } from "../state/AppContext";

export function GalleryView() {
  const {
    t,
    view,
    gallery,
    galleryGroup,
    setGalleryGroup,
    gallerySelect,
    gallerySwap,
    syncGalleryCapacity,
    galleryChangePage,
    gallerySelectAll,
    galleryStreamChanged,
    galleryLivePreviews,
    removeGalleryDevice,
    connectGalleryDevice,
    connectGalleryDevices,
    closeGalleryDevices,
    setAllAudio,
    distributeFiles,
    openGalleryAdd,
    openGalleryGroup,
    openGalleryRename,
    deleteGalleryGroup,
  } = useApp();

  const wallRef = useRef<HTMLDivElement | null>(null);
  const clampingRef = useRef(false);
  const [streamResolution, setStreamResolution] = useState("0");
  const [streamFrameRate, setStreamFrameRate] = useState("0");
  const [streamBandwidth, setStreamBandwidth] = useState("0");
  const [previewId, setPreviewId] = useState<string | null>(null);

  useEffect(() => {
    if (!gallery) return;
    setStreamResolution(String(gallery.streamResolution));
    setStreamFrameRate(String(Math.max(0, GALLERY_FRAME_RATES.indexOf(gallery.streamFrameRate))));
    setStreamBandwidth(String(Math.max(0, GALLERY_BANDWIDTHS.indexOf(gallery.streamBandwidthMbps))));
  }, [gallery]);

  const { members, groups } = galleryMemberMap(gallery ?? { members: [] });
  const { options, group: effectiveGroup } = galleryGroupOptions(gallery, galleryGroup, t);
  const visible = galleryVisibleIds(gallery ?? { wallIds: [] }, groups, effectiveGroup);
  const capacity = Math.max(1, gallery?.capacity ?? 1);
  const pages = galleryPageCount(visible.length, capacity);
  const pageIds = galleryPageIds(visible, gallery?.page ?? 0, capacity);
  const selected = new Set(gallery?.selected ?? []);
  const allSelected = galleryAllSelected(visible, selected);

  useEffect(() => {
    if (!gallery) return;
    if (gallery.page > pages - 1 && !clampingRef.current) {
      clampingRef.current = true;
      void galleryChangePage(pages - 1 - gallery.page).finally(() => {
        clampingRef.current = false;
      });
    }
  }, [gallery, pages, galleryChangePage]);

  const measure = useCallback(() => {
    const wall = wallRef.current;
    if (!wall) return;
    const gap = parseFloat(getComputedStyle(wall).rowGap) || 12;
    const computed = galleryGeometry(wall.clientWidth, wall.clientHeight, gap);
    syncGalleryCapacity(computed, visible.length);
  }, [syncGalleryCapacity, visible.length]);

  useEffect(() => {
    measure();
    const handleResize = () => measure();
    window.addEventListener("resize", handleResize);
    return () => window.removeEventListener("resize", handleResize);
  }, [measure, view, gallery?.capacity, effectiveGroup]);

  const stream = (resolution: string, frameRate: string, bandwidth: string) => {
    galleryStreamChanged(Number(resolution), Number(frameRate), Number(bandwidth));
  };

  const onDragStart = (event: DragEvent<HTMLDivElement>, id: string) => {
    event.dataTransfer.setData("text/plain", id);
    event.dataTransfer.effectAllowed = "move";
  };

  const onDrop = (event: DragEvent<HTMLDivElement>, target: string) => {
    event.preventDefault();
    const source = event.dataTransfer.getData("text/plain");
    gallerySwap(source, target, visible);
  };

  const card = (id: string, member: GalleryMember | undefined, assigned: Set<string>) => {
    const isSelected = selected.has(id);
    const preview = galleryLivePreviews[id] || member?.preview;
    return (
      <div
        key={id}
        className={"gallery-card" + (isSelected ? " is-selected" : "")}
        draggable
        data-id={id}
        onDragStart={(event) => onDragStart(event, id)}
        onDragOver={(event) => event.preventDefault()}
        onDrop={(event) => onDrop(event, id)}
      >
        <div className="gallery-card-top">
          <input
            type="checkbox"
            checked={isSelected}
            onChange={(event) => gallerySelect(id, event.target.checked)}
          />
          {member && (member.online === true || member.online === false) ? (
            <span className={"presence" + (member.online ? " is-online" : "")}>
              {t(member.online ? "在线" : "离线")}
            </span>
          ) : null}
        </div>
        <div
          className="gallery-preview"
          role="button"
          tabIndex={0}
          onClick={() => setPreviewId(id)}
          onKeyDown={(event) => event.key === "Enter" && setPreviewId(id)}
        >
          {preview ? (
            <img
              src={"data:image/png;base64," + preview}
              alt=""
              draggable={false}
            />
          ) : (
            t("未连接")
          )}
        </div>
        <div className="gallery-meta">
          <strong>{(member && member.hostName) || id}</strong>
          <span className="muted">{id}</span>
          <span className="muted">{[...assigned].join(", ") || t("未分组")}</span>
        </div>
        <div className="gallery-card-actions">
          <button
            className="ghost"
            type="button"
            disabled={!/^\d{9}$/.test(id) && !member?.endpoint}
            onClick={() => connectGalleryDevice(id)}
          >
            {t("连接")}
          </button>
          <button
            className="ghost"
            type="button"
            onClick={() => setPreviewId(id)}
          >
            {t("放大")}
          </button>
          <button
            className="ghost"
            type="button"
            onClick={() => openGalleryGroup(id, [...assigned])}
          >
            {t("修改分组")}
          </button>
          <button
            className="ghost"
            type="button"
            onClick={() =>
              removeGalleryDevice(id, effectiveGroup !== "*" && effectiveGroup !== "")
            }
          >
            {t("删除")}
          </button>
        </div>
      </div>
    );
  };

  const emptyText =
    effectiveGroup === "*" || effectiveGroup === ""
      ? t("添加设备，建立你的桌面墙")
      : t("该分组暂无近期连接");

  return (
    <section id="view-gallery" className={"view" + (view === "gallery" ? " is-active" : "")}>
      <article className="panel gallery-panel">
        <div className="panel-heading">
          <h2 data-i18n="设备墙">{t("设备墙")}</h2>
          <span id="gallery-count" className="muted">
            {selected.size
              ? visible.length + " · " + selected.size
              : String(visible.length)}
          </span>
        </div>
        <p className="muted" data-i18n="切换设备分组，查看其他连接记录。">
          {t("切换设备分组，查看其他连接记录。")}
        </p>
        <div className="gallery-toolbar">
          <label className="field gallery-group-field">
            <span data-i18n="分组">{t("分组")}</span>
            <select
              id="gallery-group"
              value={effectiveGroup}
              onChange={(event) => setGalleryGroup(event.target.value)}
            >
              {options.map((option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
          </label>
          <button
            id="gallery-add"
            className="primary"
            type="button"
            data-i18n="添加设备"
            onClick={openGalleryAdd}
          >
            {t("添加设备")}
          </button>
          <button
            id="gallery-select-all"
            className="ghost"
            type="button"
            data-i18n="全选"
            onClick={() => gallerySelectAll(visible, allSelected)}
          >
            {t(allSelected ? "取消全选" : "全选")}
          </button>
          <button
            id="gallery-rename-group"
            className="ghost"
            type="button"
            data-i18n="重命名分组"
            disabled={!galleryIsRenameable(effectiveGroup)}
            onClick={openGalleryRename}
          >
            {t("重命名分组")}
          </button>
          <button
            id="gallery-delete-group"
            className="ghost"
            type="button"
            data-i18n="删除分组"
            disabled={!galleryIsRenameable(effectiveGroup)}
            onClick={deleteGalleryGroup}
          >
            {t("删除分组")}
          </button>
          {selected.size ? (
            <>
              <button
                id="gallery-connect-selected"
                className="ghost"
                type="button"
                onClick={() => connectGalleryDevices([...selected])}
              >
                {t("批量连接")}
              </button>
              <button
                id="gallery-close-selected"
                className="ghost"
                type="button"
                onClick={() => closeGalleryDevices([...selected])}
              >
                {t("批量断开")}
              </button>
              <button
                id="gallery-mute-selected"
                className="ghost"
                type="button"
                onClick={() => setAllAudio(false)}
              >
                {t("静音全部")}
              </button>
              <button
                id="gallery-distribute"
                className="ghost"
                type="button"
                onClick={() => void distributeFiles()}
              >
                {t("分发文件")}
              </button>
            </>
          ) : null}
        </div>
        <div id="gallery-wall" className="gallery-wall" ref={wallRef}>
          {pageIds.length === 0 ? <p className="muted gallery-empty">{emptyText}</p> : null}
          {pageIds.map((id) =>
            card(id, members.get(id), groups.get(id) || new Set<string>()),
          )}
        </div>
        <div className="gallery-pager">
          <button
            id="gallery-prev"
            className="ghost"
            type="button"
            data-i18n="上一页"
            disabled={(gallery?.page ?? 0) <= 0}
            onClick={() => void galleryChangePage(-1)}
          >
            {t("上一页")}
          </button>
          <span id="gallery-page" className="muted">
            {(gallery?.page ?? 0) + 1 + " / " + pages}
          </span>
          <button
            id="gallery-next"
            className="ghost"
            type="button"
            data-i18n="下一页"
            disabled={(gallery?.page ?? 0) >= pages - 1}
            onClick={() => void galleryChangePage(1)}
          >
            {t("下一页")}
          </button>
        </div>
        <div className="gallery-settings">
          <label className="field">
            <span data-i18n="分辨率">{t("分辨率")}</span>
            <select
              id="gallery-resolution"
              value={streamResolution}
              onChange={(event) => {
                setStreamResolution(event.target.value);
                stream(event.target.value, streamFrameRate, streamBandwidth);
              }}
            >
              {[
                t("跟随设备设置"),
                "320 × 180",
                "640 × 360",
                "1280 × 720",
                "1920 × 1080",
                "2560 × 1440",
                "3840 × 2160",
                t("原始分辨率"),
              ].map((label, index) => (
                <option key={index} value={String(index)}>
                  {label}
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span data-i18n="帧率">{t("帧率")}</span>
            <select
              id="gallery-frame-rate"
              value={streamFrameRate}
              onChange={(event) => {
                setStreamFrameRate(event.target.value);
                stream(streamResolution, event.target.value, streamBandwidth);
              }}
            >
              <option value="0">{t("跟随设备设置")}</option>
              {GALLERY_FRAME_RATES.slice(1).map((rate, index) => (
                <option key={rate} value={String(index + 1)}>
                  {rate + " FPS"}
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span data-i18n="视频总带宽">{t("视频总带宽")}</span>
            <select
              id="gallery-bandwidth"
              value={streamBandwidth}
              onChange={(event) => {
                setStreamBandwidth(event.target.value);
                stream(streamResolution, streamFrameRate, event.target.value);
              }}
            >
              {GALLERY_BANDWIDTHS.map((rate, index) => (
                <option key={rate} value={String(index)}>
                  {rate + " Mbps"}
                </option>
              ))}
            </select>
          </label>
        </div>
      </article>
      <ModalDialog
        id="gallery-preview-dialog"
        open={previewId !== null}
        onClose={() => setPreviewId(null)}
      >
        <div className="gallery-preview-large">
          {(previewId ? galleryLivePreviews[previewId] : null) ||
          members.get(previewId ?? "")?.preview ? (
            <img
              src={
                "data:image/png;base64," +
                (galleryLivePreviews[previewId ?? ""] ||
                  members.get(previewId ?? "")?.preview)
              }
              alt=""
              draggable={false}
            />
          ) : (
            <p className="muted">{t("暂无画面预览")}</p>
          )}
          <div className="gallery-dialog-actions">
            <strong>
              {members.get(previewId ?? "")?.hostName || previewId || ""}
            </strong>
            <button
              id="gallery-preview-takeover"
              className="primary"
              type="button"
              disabled={previewId === null}
              onClick={() => {
                if (previewId) connectGalleryDevice(previewId);
                setPreviewId(null);
              }}
            >
              {t("接管")}
            </button>
            <button className="ghost" type="button" onClick={() => setPreviewId(null)}>
              {t("关闭")}
            </button>
          </div>
        </div>
      </ModalDialog>
    </section>
  );
}
