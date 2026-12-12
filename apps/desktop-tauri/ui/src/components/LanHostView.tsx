import { useEffect, useState } from "react";
import {
  buildConnectionLink,
  DEFAULT_LAN_PORT,
  isValidLanPassword,
  normalizeLanPassword,
  parseLanPort,
} from "../lib/lan";
import { useApp } from "../state/AppContext";

export function LanHostView() {
  const {
    t,
    settings,
    host,
    view,
    lan,
    lanError,
    lanStatus,
    lanUpdate,
    lanNewpassword,
    showToast,
  } = useApp();
  const visible =
    view === "connect" &&
    Boolean(settings?.enableIpDirect) &&
    Boolean(host?.running) &&
    !host?.managed;

  const [port, setPort] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [listenAll, setListenAll] = useState(false);
  const [accepting, setAccepting] = useState(true);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!visible) return;
    void lanStatus();
    const timer = setInterval(() => void lanStatus(), 1000);
    return () => clearInterval(timer);
  }, [visible, lanStatus]);

  // Only follow values pushed by the backend when they actually change, so an
  // in-progress edit is not wiped by the one-second status poll.
  useEffect(() => {
    if (!lan) return;
    setPort(String(lan.port || DEFAULT_LAN_PORT));
    setListenAll(Boolean(lan.listenAll));
    setAccepting(Boolean(lan.accepting));
  }, [lan?.port, lan?.listenAll, lan?.accepting]);

  const apply = async (
    nextPort: number,
    nextListenAll: boolean,
    nextAccepting: boolean,
    password: string | null,
  ): Promise<boolean> => {
    setBusy(true);
    try {
      return await lanUpdate(nextPort, nextListenAll, nextAccepting, password);
    } finally {
      setBusy(false);
    }
  };

  const savePort = async () => {
    const value = parseLanPort(port);
    if (value === null) {
      showToast(t("请输入 1–65535 之间的整数端口。"), true);
      return;
    }
    await apply(value, listenAll, accepting, null);
  };

  const savePassword = async () => {
    const value = normalizeLanPassword(newPassword);
    if (!isValidLanPassword(value)) {
      showToast(t("密码必须为 6 位英文字母或数字。"), true);
      return;
    }
    if (await apply(lan?.port ?? DEFAULT_LAN_PORT, listenAll, accepting, value)) {
      setNewPassword("");
    }
  };

  const toggleListenAll = async (checked: boolean) => {
    setListenAll(checked);
    if (!(await apply(lan?.port ?? DEFAULT_LAN_PORT, checked, accepting, null))) {
      setListenAll(!checked);
    }
  };

  const toggleAccepting = async (checked: boolean) => {
    setAccepting(checked);
    if (!(await apply(lan?.port ?? DEFAULT_LAN_PORT, listenAll, checked, null))) {
      setAccepting(!checked);
    }
  };

  const regenerate = async () => {
    setBusy(true);
    try {
      await lanNewpassword();
    } finally {
      setBusy(false);
    }
  };

  const copy = async (text: string, message: string) => {
    try {
      await navigator.clipboard.writeText(text);
      showToast(message);
    } catch (error) {
      showToast(String(error), true);
    }
  };

  if (!visible) return null;

  const addresses = Array.isArray(lan?.addresses) ? lan.addresses : [];
  const controllers = Array.isArray(lan?.controllers) ? lan.controllers : [];
  const password = lan?.password ?? "";
  const error = lanError || lan?.error || "";

  return (
    <article id="lan-panel" className="panel lan-panel">
      <div className="panel-heading">
        <h2 data-i18n="局域网">{t("局域网")}</h2>
        <span id="lan-status" className="badge">
          {t(lan?.listening ? "已开启" : "未连接")}
        </span>
      </div>
      {error ? (
        <p id="lan-error" className="error-text">
          {error}
        </p>
      ) : null}
      {lan?.passwordPending ? (
        <p id="lan-password-pending" className="muted">
          {t("密码修改正在处理中，请等待服务器确认。")}
        </p>
      ) : null}
      <dl className="facts">
        <div>
          <dt data-i18n="设备 ID">{t("设备 ID")}</dt>
          <dd id="lan-identity">{lan?.identity || "—"}</dd>
        </div>
        <div>
          <dt data-i18n="连接密码">{t("连接密码")}</dt>
          <dd id="lan-host-password">{password || "—"}</dd>
        </div>
      </dl>
      <div className="device-id-row">
        <button
          id="lan-copy-password"
          className="ghost"
          type="button"
          disabled={!password}
          onClick={() => void copy(password, t("已复制到剪贴板"))}
        >
          {t("复制密码")}
        </button>
        <button
          id="lan-regenerate-password"
          className="ghost"
          type="button"
          disabled={busy}
          onClick={() => void regenerate()}
        >
          {t("刷新随机密码")}
        </button>
      </div>
      <p className="muted" data-i18n="将 IP 和密码分享给连接方">
        {t("将 IP 和密码分享给连接方")}
      </p>
      <div id="lan-addresses" className="lan-address-list">
        {addresses.length === 0 ? (
          <p className="muted">—</p>
        ) : (
          addresses.map((entry) => {
            const label = entry.address + ":" + entry.port;
            const link = password
              ? buildConnectionLink(entry.address, entry.port, password)
              : "";
            return (
              <div key={label} className="lan-address-entry">
                <div className="lan-address-row">
                  <code>{label}</code>
                  <button
                    className="ghost"
                    type="button"
                    onClick={() => void copy(label, t("IP 和端口已复制"))}
                  >
                    {t("复制 IP 和端口")}
                  </button>
                </div>
                {link ? (
                  <div className="lan-address-row">
                    <code>{link}</code>
                    <button
                      className="ghost"
                      type="button"
                      onClick={() => void copy(link, t("已复制到剪贴板"))}
                    >
                      {t("复制连接链接")}
                    </button>
                  </div>
                ) : null}
              </div>
            );
          })
        )}
      </div>
      <label className="field">
        <span data-i18n="局域网端口">{t("局域网端口")}</span>
        <div className="inline">
          <input
            id="lan-port"
            type="number"
            inputMode="numeric"
            min={1}
            max={65535}
            value={port}
            disabled={busy}
            onChange={(event) => setPort(event.target.value)}
          />
          <button
            id="lan-save-port"
            className="ghost"
            type="button"
            disabled={busy}
            onClick={() => void savePort()}
          >
            {t("修改端口")}
          </button>
        </div>
      </label>
      <label className="field">
        <span data-i18n="修改密码">{t("修改密码")}</span>
        <div className="inline">
          <input
            id="lan-new-password"
            type="password"
            maxLength={6}
            autoComplete="off"
            spellCheck={false}
            value={newPassword}
            disabled={busy}
            onChange={(event) => setNewPassword(event.target.value)}
          />
          <button
            id="lan-save-password"
            className="ghost"
            type="button"
            disabled={busy}
            onClick={() => void savePassword()}
          >
            {t("修改密码")}
          </button>
        </div>
      </label>
      <label className="row">
        <span data-i18n="监听所有 IP 接口">{t("监听所有 IP 接口")}</span>
        <input
          id="lan-listen-all"
          type="checkbox"
          checked={listenAll}
          disabled={busy}
          onChange={(event) => void toggleListenAll(event.target.checked)}
        />
      </label>
      <p
        className="muted"
        data-i18n="所有接口共用一个端口，包括 VPN。分享时请选择实际 IP；关闭后恢复各 IP 的独立端口。"
      >
        {t("所有接口共用一个端口，包括 VPN。分享时请选择实际 IP；关闭后恢复各 IP 的独立端口。")}
      </p>
      <label className="row">
        <span data-i18n="接受连接">{t("接受连接")}</span>
        <input
          id="lan-accepting"
          type="checkbox"
          checked={accepting}
          disabled={busy}
          onChange={(event) => void toggleAccepting(event.target.checked)}
        />
      </label>
      <h3 data-i18n="设备">{t("设备")}</h3>
      <div id="lan-controllers">
        {controllers.length ? controllers.join(", ") : t("暂无已连接设备")}
      </div>
    </article>
  );
}