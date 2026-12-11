import type { SessionSnapshot } from "./types";

export type Translator = (key: string) => string;

export function fileSize(bytes: number): string {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = Number(bytes) || 0;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return (unit ? value.toFixed(1) : String(value)) + " " + units[unit];
}

export function joinRemotePath(base: string, name: string): string {
  const separator = base.includes("\\") ? "\\" : "/";
  return base.endsWith(separator) ? base + name : base + separator + name;
}

export const FILE_STATE_LABELS: Record<string, string> = {
  idle: "",
  preparing: "正在准备",
  transferring: "正在传输",
  queued: "等待中",
  completed: "传输完成",
  failed: "传输失败",
  cancelled: "已取消",
};

export function fileStateLabel(state: string, t: Translator): string {
  const key = FILE_STATE_LABELS[state];
  return key ? t(key) : state;
}

export function transferStatus(
  file: { status: string; received: number; total: number },
  t: Translator,
): string {
  if (file.status === "completed") return t("已完成");
  if (file.status === "failed") return t("失败");
  if (file.status === "cancelled") return t("已取消");
  const percent = file.total ? Math.min(100, Math.floor((file.received / file.total) * 100)) : 0;
  return t("正在接收") + " " + percent + "%";
}

export function sessionStatusKey(snapshot: Pick<SessionSnapshot, "signal">): string {
  if (snapshot.signal === "connected") return "已连接";
  if (
    snapshot.signal === "failed" ||
    snapshot.signal === "closed" ||
    snapshot.signal === "tls-cert-error"
  ) {
    return "连接失败";
  }
  return "未连接";
}

export function formatRtt(rttMs: number): string {
  return rttMs >= 0 ? Math.round(rttMs) + " ms" : "—";
}

export function formatBitrate(inboundBitrate: number): string {
  return inboundBitrate ? Math.round(inboundBitrate / 1000) + " kbps" : "—";
}

// Same gate as the Rust open_url command; keeps stray text as text.
export function webUrl(url: string): boolean {
  const match = /^https?:\/\/([^/?#]+)/i.exec(url || "");
  return match !== null && !match[1].endsWith("@") && !/[\u0000- \u007f\\<>"]/.test(url);
}

export function trimUrl(url: string): string {
  let end = url.length;
  while (end && ".,;:!?".includes(url[end - 1])) end -= 1;
  while (
    end &&
    url[end - 1] === ")" &&
    (url.slice(0, end).match(/\(/g) || []).length < (url.slice(0, end).match(/\)/g) || []).length
  ) {
    end -= 1;
  }
  return url.slice(0, end);
}

export type LinkToken =
  | { type: "text"; text: string }
  | { type: "link"; label: string; url: string; trailing: string };

// shortcut: label links end at the first ")", no balanced-paren URLs.
const LINK_PATTERN =
  /\[([^\[\]\r\n]+)\]\((https?:\/\/[^\s<>"'`\\{}\[\]，。；：！？、（）【】《》「」『』“”‘’]+)\)|(https?:\/\/[^\s<>"'`\\{}\[\]，。；：！？、（）【】《》「」『』“”‘’]+)/gi;

export function linkify(text: string): LinkToken[] {
  const tokens: LinkToken[] = [];
  let last = 0;
  LINK_PATTERN.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = LINK_PATTERN.exec(text))) {
    if (match.index > last) {
      tokens.push({ type: "text", text: text.slice(last, match.index) });
    }
    if (match[1] !== undefined) {
      const label = match[1];
      const url = match[2];
      if (webUrl(url)) {
        tokens.push({ type: "link", label, url, trailing: "" });
      } else {
        tokens.push({ type: "text", text: match[0] });
      }
    } else {
      const trimmed = trimUrl(match[3]);
      if (webUrl(trimmed)) {
        tokens.push({
          type: "link",
          label: trimmed,
          url: trimmed,
          trailing: match[3].slice(trimmed.length),
        });
      } else {
        tokens.push({ type: "text", text: match[0] });
      }
    }
    last = match.index + match[0].length;
  }
  if (last < text.length) tokens.push({ type: "text", text: text.slice(last) });
  return tokens;
}

export function mouseFlag(button: number, down: boolean): number {
  if (button === 0) return down ? 1 : 2;
  if (button === 2) return down ? 3 : 4;
  return down ? 5 : 6;
}

// Slint reports wheel notches as 60 logical pixels; the host accumulator
// turns them into whole notches at the device's gain. Horizontal travel is
// positive to the left, matching every host platform's native wheel sign.
export function wheelPixels(
  event: Pick<WheelEvent, "deltaX" | "deltaY" | "deltaMode">,
  vertical: boolean,
): number {
  const raw = vertical ? -event.deltaY : -event.deltaX;
  if (!raw) return 0;
  if (event.deltaMode === 1) return raw * 60;
  if (event.deltaMode === 2) return raw * 600;
  // A mouse notch arrives as 100–120 px in pixel mode.
  return Math.abs(raw) >= 100 ? Math.sign(raw) * 60 : raw;
}

export function pointerPosition(
  clientX: number,
  clientY: number,
  bounds: Pick<DOMRect, "left" | "top" | "width" | "height">,
): { x: number; y: number } {
  return {
    x: Math.min(1, Math.max(0, (clientX - bounds.left) / bounds.width)),
    y: Math.min(1, Math.max(0, (clientY - bounds.top) / bounds.height)),
  };
}

/// Maps a window point onto the remote display's screen coordinates.
export function remoteDropPoint(
  clientX: number,
  clientY: number,
  bounds: Pick<DOMRect, "left" | "top" | "width" | "height">,
  display: { left: number; top: number; right: number; bottom: number },
): { x: number; y: number } | null {
  const width = display.right - display.left;
  const height = display.bottom - display.top;
  if (bounds.width <= 0 || bounds.height <= 0 || width <= 0 || height <= 0) return null;
  const { x, y } = pointerPosition(clientX, clientY, bounds);
  return {
    x: display.left + Math.min(Math.floor(x * width), width - 1),
    y: display.top + Math.min(Math.floor(y * height), height - 1),
  };
}

function isArrayBufferView(value: unknown): value is ArrayBufferView {
  return typeof ArrayBuffer !== "undefined" && ArrayBuffer.isView(value);
}

/** Channel payloads arrive as ArrayBuffer or a byte array. */
export function toArrayBuffer(payload: unknown): ArrayBuffer | null {
  if (payload instanceof ArrayBuffer) return payload;
  if (isArrayBufferView(payload)) {
    return payload.buffer instanceof ArrayBuffer
      ? payload.buffer.slice(payload.byteOffset, payload.byteOffset + payload.byteLength)
      : null;
  }
  if (Array.isArray(payload) && payload.every((value) => typeof value === "number")) {
    return new Uint8Array(payload).buffer;
  }
  return null;
}

export function formatUpdatedAt(seconds: number | undefined): string {
  return seconds ? new Date(seconds * 1000).toLocaleString() : "";
}

export function formatConnectedAt(seconds: number): string {
  return seconds ? new Date(seconds * 1000).toLocaleString() : "";
}
