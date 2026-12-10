// CaCrRemote desktop window: settings and identity over Tauri commands.
(function () {
  "use strict";

  const i18n = window.CaCrRemoteI18n;
  const invoke = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke;
  const listen = window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen;
  const $ = (selector) => document.querySelector(selector);

  let settings = null;
  let lastSnapshot = null;
  let wheelSensitivity = 100;
  let wheelSensitivityLoaded = false;

  function languageValue(index) {
    return index < 10 ? index : index + 1;
  }

  function buildLanguageOptions(selected) {
    const select = $("#language");
    select.replaceChildren();
    const system = new Option(i18n.t("跟随系统"), "10");
    select.add(system);
    i18n.names.forEach((name, index) => {
      select.add(new Option(name, String(languageValue(index))));
    });
    select.value = String(selected);
  }

  function setRadio(name, value) {
    document.querySelectorAll(`input[name="${name}"]`).forEach((input) => {
      input.checked = input.value === value;
    });
  }

  function populateForm() {
    setRadio("connection-mode", settings.directIpMode ? "ip" : "id");
    $("#enable-ip").checked = settings.enableIpDirect;
    $("#ip-only").checked = settings.ipDirectOnly;
    $("#signal-host-input").value = settings.signalServerHost;
    $("#signal-port-input").value = settings.signalServerPort;
    $("#self-hosted").checked = settings.selfHosted;
    $("#video-format").value = String(settings.videoEncodeFormat);
    $("#desktop-rate-control").checked = settings.desktopRealtimeRateControl;
    $("#proxy-mode").value = String(settings.proxyMode);
    $("#proxy-url").value = settings.proxyUrl;
    $("#proxy-username").value = settings.proxyUsername;
    $("#proxy-credential").value = settings.proxyCredential;
    $("#privacy-screen").checked = settings.privacyScreen;
    $("#privacy-unlock").checked = settings.privacyLocalUnlock;
    $("#privacy-mode").value = String(settings.privacyMode ?? 0);
    $("#lock-on-disconnect").checked = settings.lockOnDisconnect;
    $("#trusted-only").checked = settings.trustedDevicesOnly;
    $("#save-previews").checked = settings.saveRemotePreviews;
    $("#remote-cursor").checked = settings.useRemoteCursor;
    $("#clipboard-sync").checked = settings.clipboardSync;
    $("#pause-minimized").checked = settings.pauseVideoWhenMinimized;
    const macController = navigator.userAgent.includes("Mac");
    $("#swap-modifier-label").dataset.i18n = macController
      ? "控制 Windows 或 Linux 时互换 Ctrl 与 Command"
      : "控制 macOS 时互换 Ctrl 与 Command";
    $("#swap-modifier-hint").dataset.i18n = macController
      ? "控制 Windows 或 Linux 时，Command 对应 Ctrl，Control 对应 Win 或 Super。"
      : "控制 macOS 时，Ctrl 对应 Command，Win 或 Super 对应 Control。";
    $("#swap-modifier-row").hidden = !settings.swapMacosCtrlCmdAvailable;
    $("#swap-modifier-hint").hidden = !settings.swapMacosCtrlCmdAvailable;
    $("#swap-modifier").checked = settings.swapMacosCtrlCmd;
    $("#session-swap").checked = settings.swapMacosCtrlCmd;
    $("#autostart").checked = settings.autostart;
    $("#daemon").checked = settings.daemon;
    $("#file-save-path").value = settings.fileTransferSavePath;
    buildLanguageOptions(settings.languageSetting);
  }

  function gatherForm() {
    const mode = document.querySelector('input[name="connection-mode"]:checked');
    return {
      ...settings,
      directIpMode: mode ? mode.value === "ip" : false,
      enableIpDirect: $("#enable-ip").checked,
      ipDirectOnly: $("#ip-only").checked,
      signalServerPort: Number($("#signal-port-input").value) || settings.signalServerPort,
      selfHosted: $("#self-hosted").checked,
      videoEncodeFormat: Number($("#video-format").value),
      desktopRealtimeRateControl: $("#desktop-rate-control").checked,
      proxyMode: Number($("#proxy-mode").value),
      proxyUrl: $("#proxy-url").value.trim(),
      proxyUsername: $("#proxy-username").value.trim(),
      proxyCredential: $("#proxy-credential").value,
      privacyScreen: $("#privacy-screen").checked,
      privacyLocalUnlock: $("#privacy-unlock").checked,
      privacyMode: Number($("#privacy-mode").value),
      lockOnDisconnect: $("#lock-on-disconnect").checked,
      trustedDevicesOnly: $("#trusted-only").checked,
      saveRemotePreviews: $("#save-previews").checked,
      useRemoteCursor: $("#remote-cursor").checked,
      clipboardSync: $("#clipboard-sync").checked,
      pauseVideoWhenMinimized: $("#pause-minimized").checked,
      swapMacosCtrlCmd: $("#swap-modifier").checked,
      autostart: $("#autostart").checked,
      daemon: $("#daemon").checked,
      fileTransferSavePath: $("#file-save-path").value,
      languageSetting: Number($("#language").value),
    };
  }

  function showConnectionState() {
    const idMode = !settings.directIpMode;
    $("#connection-mode").textContent = i18n.t(idMode ? "ID 连接" : "IP 连接");
    $("#signal-host").textContent = settings.signalServerHost;
    $("#signal-port").textContent = String(settings.signalServerPort);
    $("#local-endpoint").textContent = idMode
      ? i18n.t("未连接服务器")
      : i18n.t("IP 连接未就绪");
  }

  function sessionLabel(snapshot) {
    if (snapshot.signal === "connected") return "已连接";
    if (snapshot.signal === "failed" || snapshot.signal === "closed" || snapshot.signal === "tls-cert-error")
      return "连接失败";
    return "未连接";
  }

  function renderSession(snapshot) {
    if (!snapshot) return;
    lastSnapshot = snapshot;
    $("#session-status").textContent = i18n.t(sessionLabel(snapshot));
    $("#session-local").textContent =
      [snapshot.localEndpoint, snapshot.remoteEndpoint].filter(Boolean).join(" → ") || "—";
    $("#session-rtt").textContent =
      snapshot.rttMs >= 0 ? Math.round(snapshot.rttMs) + " ms" : "—";
    $("#session-bitrate").textContent = snapshot.inboundBitrate
      ? Math.round(snapshot.inboundBitrate / 1000) + " kbps"
      : "—";
    $("#session-connect").disabled =
      snapshot.signal === "connected" || snapshot.signal === "connecting";
    $("#session-stop").disabled = snapshot.signal === "idle";
    $("#remote-screen").classList.toggle("is-live", snapshot.signal === "connected");
    $("#file-send-hint").hidden = snapshot.signal !== "connected";
    $("#session-swap-field").hidden =
      snapshot.signal !== "connected" || !snapshot.swapModifier;
    $("#session-wheel-field").hidden = snapshot.signal !== "connected";
    if (snapshot.signal !== "connected") {
      wheelSensitivityLoaded = false;
    } else if (!wheelSensitivityLoaded) {
      wheelSensitivityLoaded = true;
      invoke("wheel_sensitivity")
        .then((value) => {
          wheelSensitivity = value;
          $("#session-wheel").value = String(value);
          $("#session-wheel-value").textContent = value + "%";
        })
        .catch(() => {
          wheelSensitivityLoaded = false;
        });
    }
    const displays = Array.isArray(snapshot.displays) ? snapshot.displays : [];
    const displaySelect = $("#session-display");
    $("#session-display-field").hidden =
      snapshot.signal !== "connected" || displays.length < 2;
    if (displaySelect.options.length !== displays.length) {
      displaySelect.replaceChildren();
      for (const display of displays) {
        const option = document.createElement("option");
        option.value = String(display.index);
        option.textContent = display.name || "Display " + (display.index + 1);
        displaySelect.appendChild(option);
      }
    }
    displaySelect.value = String(snapshot.display);
    renderDisplaySettings(snapshot);
    const privacy = snapshot.privacy || {};
    const privacyButton = $("#session-privacy");
    privacyButton.disabled = !privacy.canToggle;
    privacyButton.textContent = i18n.t(
      privacy.unsupported
        ? "隐私屏：不可用"
        : privacy.enabled
          ? "隐私屏：已开启"
          : privacy.off
            ? "隐私屏：已关闭"
            : "隐私屏"
    );
    $("#session-privacy-unlock").hidden = !privacy.unlockNotice;
    $("#session-privacy-unlock-lock").disabled = !privacy.canLock;
    $("#session-files").disabled = snapshot.signal !== "connected";
    const browser = $("#file-browser");
    if (browser.open && snapshot.signal !== "connected") browser.close();
  }

  function renderDisplaySettings(snapshot) {
    const resolution = snapshot.displayResolution || {};
    const modes = Array.isArray(resolution.modes) ? resolution.modes : [];
    const resolutionField = $("#session-resolution-field");
    resolutionField.hidden =
      snapshot.signal !== "connected" || !resolution.supported || !modes.length;
    const resolutionSelect = $("#session-resolution");
    if (resolutionSelect.options.length !== modes.length) {
      resolutionSelect.replaceChildren();
      modes.forEach((mode, index) => {
        resolutionSelect.add(new Option(mode.width + " × " + mode.height, String(index)));
      });
    }
    resolutionSelect.value = String(resolution.selected ?? -1);
    resolutionSelect.disabled = Boolean(resolution.pending);
    const resolutionMessage = resolution.failed
      ? "调整失败，请重试。"
      : resolution.pending
        ? "正在应用…"
        : "";
    const resolutionFeedback = $("#session-resolution-feedback");
    resolutionFeedback.textContent = resolutionMessage ? i18n.t(resolutionMessage) : "";
    resolutionFeedback.hidden = !resolutionMessage;

    const video = snapshot.videoSettings || {};
    const supported = snapshot.signal === "connected" && video.supported;
    for (const selector of ["#session-quality-field", "#session-frame-rate-field", "#session-preference-field"]) {
      $(selector).hidden = !supported;
    }
    const videoMessage = video.failed
      ? "调整失败，请重试。"
      : video.pending
        ? "正在应用…"
        : video.saveFailed
          ? "保存失败，请重试"
          : "";
    const videoFeedback = $("#session-video-feedback");
    videoFeedback.textContent = videoMessage ? i18n.t(videoMessage) : "";
    videoFeedback.hidden = !videoMessage;
    if (!supported) return;
    const rates =
      Array.isArray(video.frameRates) && video.frameRates.length ? video.frameRates : [30, 60];
    const rateSelect = $("#session-frame-rate");
    if (rateSelect.options.length !== rates.length) {
      rateSelect.replaceChildren();
      for (const rate of rates) rateSelect.add(new Option(rate + " fps", String(rate)));
    }
    $("#session-quality").value = String(video.quality);
    rateSelect.value = String(video.frameRate);
    $("#session-preference").value = String(video.preference);
    for (const selector of ["#session-quality", "#session-frame-rate", "#session-preference"]) {
      $(selector).disabled = Boolean(video.pending);
    }
  }

  const FILE_STATE_LABELS = {
    idle: "",
    preparing: "正在准备",
    transferring: "正在传输",
    queued: "等待中",
    completed: "传输完成",
    failed: "传输失败",
    cancelled: "已取消",
  };

  let fileBrowserPath = "";
  let fileBrowserParent = "";
  let fileBrowserListId = null;
  let fileBrowserGeneration = 0;
  let fileOperation = null;

  function fileStateLabel(state) {
    const key = FILE_STATE_LABELS[state];
    return key ? i18n.t(key) : state;
  }

  function fileSize(bytes) {
    const units = ["B", "KB", "MB", "GB", "TB"];
    let value = Number(bytes) || 0;
    let unit = 0;
    while (value >= 1024 && unit < units.length - 1) {
      value /= 1024;
      unit += 1;
    }
    return (unit ? value.toFixed(1) : String(value)) + " " + units[unit];
  }

  function joinRemotePath(base, name) {
    const separator = base.includes("\\") ? "\\" : "/";
    return base.endsWith(separator) ? base + name : base + separator + name;
  }

  async function cancelListing() {
    const requestId = fileBrowserListId;
    fileBrowserListId = null;
    if (requestId === null) return;
    try {
      await invoke("session_file_browser", {
        request: { operation: "list_cancel", request_id: requestId },
      });
    } catch (error) {
      // The listing is already gone.
    }
  }

  async function readListing(path) {
    const generation = ++fileBrowserGeneration;
    const status = $("#file-browser-status");
    await cancelListing();
    try {
      const started = await invoke("session_file_browser", {
        request: { operation: "list", path },
      });
      fileBrowserListId = started.request_id;
      let reply = null;
      for (let attempt = 0; attempt < 50; attempt++) {
        await new Promise((resolve) => setTimeout(resolve, 100));
        if (generation !== fileBrowserGeneration) return;
        const current = await invoke("session_file_browser", {
          request: { operation: "list_result", request_id: started.request_id },
        });
        if (current.state === "pending") continue;
        reply = current;
        break;
      }
      if (!reply) throw new Error("FILE_REQUEST_TIMEOUT");
      fileBrowserListId = null;
      if (reply.ok !== true) throw new Error(reply.error || "directory_unavailable");
      let entries = Array.isArray(reply.entries) ? reply.entries : [];
      while (reply.next_offset !== null && reply.next_offset !== undefined) {
        reply = await invoke("session_file_browser", {
          request: {
            operation: "list_result",
            request_id: started.request_id,
            offset: reply.next_offset,
          },
        });
        entries = entries.concat(Array.isArray(reply.entries) ? reply.entries : []);
      }
      reply.entries = entries;
      fileBrowserPath = reply.path || "";
      fileBrowserParent = reply.parent || "";
      status.hidden = true;
      renderListing(reply);
    } catch (error) {
      status.hidden = false;
      status.textContent = String(error);
    }
  }

  function renderListing(reply) {
    $("#file-browser-path").textContent = reply.path || "—";
    $("#file-browser-up").disabled = !reply.parent;
    $("#file-browser-upload").disabled = !fileBrowserPath || fileBrowserPath === "@roots";
    const list = $("#file-browser-list");
    list.replaceChildren();
    const entries = reply.entries || [];
    if (!entries.length) {
      const empty = document.createElement("p");
      empty.className = "muted";
      empty.textContent = i18n.t("空目录");
      list.append(empty);
      return;
    }
    for (const entry of entries) {
      const row = document.createElement("div");
      row.className = "file-browser-row";
      const name = document.createElement("button");
      name.className = "file-browser-name";
      name.type = "button";
      name.textContent = entry.directory ? entry.name + "/" : entry.name;
      if (entry.directory) {
        const target = entry.path || joinRemotePath(reply.path || "", entry.name);
        name.addEventListener("click", () => readListing(target));
      } else {
        name.disabled = true;
      }
      const meta = document.createElement("span");
      meta.className = "file-browser-meta";
      meta.textContent = [
        entry.directory ? "" : fileSize(entry.size),
        entry.modified || "",
      ]
        .filter(Boolean)
        .join(" · ");
      row.append(name, meta);
      if (!entry.directory) {
        const download = document.createElement("button");
        download.className = "ghost";
        download.type = "button";
        download.textContent = i18n.t("下载");
        download.addEventListener("click", () =>
          downloadEntry(entry.path || joinRemotePath(reply.path || "", entry.name))
        );
        row.append(download);
      }
      list.append(row);
    }
  }

  async function downloadEntry(path) {
    try {
      const destination = await invoke("plugin:dialog|open", {
        options: { directory: true, multiple: false, title: i18n.t("选择保存目录") },
      });
      if (typeof destination !== "string" || !destination) return;
      await startFileOperation("download", [path], destination);
    } catch (error) {
      toast(String(error), true);
    }
  }

  async function uploadFiles() {
    if (!fileBrowserPath || fileBrowserPath === "@roots") return;
    try {
      const selected = await invoke("plugin:dialog|open", {
        options: { directory: false, multiple: true, title: i18n.t("选择要上传的文件") },
      });
      const paths = Array.isArray(selected) ? selected : selected ? [selected] : [];
      if (!paths.length) return;
      await startFileOperation("upload", paths, fileBrowserPath);
    } catch (error) {
      toast(String(error), true);
    }
  }

  async function startFileOperation(operation, paths, destination) {
    const operationId = Date.now().toString(36) + Math.random().toString(36).slice(2);
    try {
      await invoke("session_file_browser", {
        request: { operation, operation_id: operationId, paths, destination },
      });
    } catch (error) {
      toast(String(error), true);
      return;
    }
    fileOperation = operationId;
    await pollOperation(operationId);
  }

  async function pollOperation(operationId) {
    try {
      while (fileOperation === operationId) {
        const snapshot = await invoke("session_file_browser", {
          request: { operation: "status", operation_id: operationId },
        });
        if (["completed", "failed", "cancelled"].includes(snapshot.state)) {
          if (fileOperation === operationId) fileOperation = null;
          renderOperation(snapshot);
          return;
        }
        renderOperation(snapshot);
        await new Promise((resolve) => setTimeout(resolve, 300));
      }
    } catch (error) {
      fileOperation = null;
      toast(String(error), true);
    }
  }

  function renderOperation(snapshot) {
    const status = $("#file-browser-status");
    const files = Array.isArray(snapshot.files) ? snapshot.files : [];
    status.hidden = false;
    status.textContent = [fileStateLabel(snapshot.state), String(files.length)]
      .filter(Boolean)
      .join(" · ");
    $("#file-browser-cancel").hidden = fileOperation === null;
    const list = $("#file-browser-transfers");
    list.replaceChildren();
    for (const file of files) {
      const row = document.createElement("div");
      row.className = "transfer-row";
      const meta = document.createElement("div");
      meta.className = "trusted-meta";
      const name = document.createElement("strong");
      name.textContent = file.name;
      const detail = document.createElement("span");
      detail.className = "muted";
      detail.textContent = [
        i18n.t(file.direction === "download" ? "下载" : "上传"),
        fileSize(file.bytes) + " / " + fileSize(file.total),
      ].join(" · ");
      meta.append(name, detail);
      const state = document.createElement("span");
      state.className = "transfer-status is-" + file.state;
      state.textContent = fileStateLabel(file.state);
      row.append(meta, state);
      list.append(row);
    }
  }

  async function cancelOperation() {
    if (!fileOperation) return;
    const operationId = fileOperation;
    fileOperation = null;
    try {
      renderOperation(
        await invoke("session_file_browser", {
          request: { operation: "cancel", operation_id: operationId },
        })
      );
    } catch (error) {
      toast(String(error), true);
    }
  }

  function renderFileSend(progress) {
    const status = $("#file-send-status");
    if (!progress || !progress.name || progress.status === "idle") {
      status.hidden = true;
      status.textContent = "";
      return;
    }
    status.hidden = false;
    if (progress.status === "completed") {
      status.textContent = i18n.t("已发送") + " " + progress.name;
    } else if (progress.status === "failed") {
      status.textContent = i18n.t("发送失败") + " " + progress.name;
    } else {
      const percent = Math.max(0, Math.round(progress.percent * 100));
      status.textContent =
        i18n.t("正在发送") + " " + percent + "% " + progress.name;
    }
  }

  async function sendDroppedFiles(event) {
    const payload = (event && event.payload) || {};
    const paths = Array.isArray(payload.paths) ? payload.paths : [];
    if (!paths.length || !lastSnapshot || lastSnapshot.signal !== "connected") return;
    if (payload.position) {
      const scale = window.devicePixelRatio || 1;
      const target = document.elementFromPoint(
        payload.position.x / scale,
        payload.position.y / scale
      );
      if (!target || target !== $("#remote-screen")) return;
    }
    try {
      if (!(await invoke("session_files", { paths }))) {
        toast(i18n.t("未连接"), true);
      }
    } catch (error) {
      toast(String(error), true);
    }
  }

  let frameChannel = null;
  let audioChannel = null;
  let audioContext = null;
  let audioTime = 0;
  const AUDIO_RATE = 48000;

  async function subscribeFrames() {
    const Channel = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.Channel;
    if (!Channel) return;
    const canvas = $("#remote-screen");
    frameChannel = new Channel();
    frameChannel.onmessage = (payload) => {
      const buffer = payload instanceof ArrayBuffer ? payload : new Uint8Array(payload).buffer;
      if (buffer.byteLength < 8) return;
      const view = new DataView(buffer);
      const width = view.getUint32(0, true);
      const height = view.getUint32(4, true);
      if (!width || !height) return;
      if (canvas.width !== width || canvas.height !== height) {
        canvas.width = width;
        canvas.height = height;
      }
      const pixels = new Uint8ClampedArray(buffer, 8);
      canvas.getContext("2d").putImageData(new ImageData(pixels, width, height), 0, 0);
    };
    await invoke("subscribe_frames", { channel: frameChannel });
  }

  async function subscribeAudio() {
    const Channel = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.Channel;
    if (!Channel) return;
    audioChannel = new Channel();
    audioChannel.onmessage = (payload) => {
      const buffer = payload instanceof ArrayBuffer ? payload : new Uint8Array(payload).buffer;
      playPcm(buffer);
    };
    await invoke("subscribe_audio", { channel: audioChannel });
  }

  // Remote audio is 48 kHz mono s16le; schedule chunks back to back.
  function playPcm(buffer) {
    const samples = new Int16Array(buffer);
    if (!samples.length) return;
    if (!audioContext || audioContext.state === "closed") {
      audioContext = new AudioContext({ sampleRate: AUDIO_RATE });
      audioTime = 0;
    }
    if (audioContext.state === "suspended") audioContext.resume();
    const audioBuffer = audioContext.createBuffer(1, samples.length, AUDIO_RATE);
    const channel = audioBuffer.getChannelData(0);
    for (let index = 0; index < samples.length; index += 1) {
      channel[index] = samples[index] / 32768;
    }
    const source = audioContext.createBufferSource();
    source.buffer = audioBuffer;
    source.connect(audioContext.destination);
    const now = audioContext.currentTime;
    if (audioTime < now + 0.02 || audioTime > now + 0.5) audioTime = now + 0.05;
    source.start(audioTime);
    audioTime += audioBuffer.duration;
  }

  async function connectSession() {
    const remoteId = $("#remote-id").value.trim();
    if (!remoteId) {
      toast(i18n.t("设备 ID"), true);
      return;
    }
    $("#session-connect").disabled = true;
    try {
      await subscribeFrames();
      await subscribeAudio();
      renderSession(await invoke("start_session", { remoteId }));
      await invoke("session_set_control", { enabled: $("#session-control").checked });
      await invoke("session_set_audio", { enabled: $("#session-audio").checked });
      $("#remote-screen").focus();
    } catch (error) {
      toast(String(error), true);
      $("#session-connect").disabled = false;
    }
  }

  function renderHost(snapshot) {
    const running = Boolean(snapshot && snapshot.running);
    $("#host-status").textContent = running
      ? i18n.t("已开启")
      : i18n.t("未连接");
    $("#host-start").disabled = running;
    $("#host-stop").disabled = !running;
    $("#host-controllers").textContent =
      snapshot && snapshot.controllers && snapshot.controllers.length
        ? snapshot.controllers.join(", ")
        : "—";
    $("#host-displays").textContent =
      snapshot && snapshot.displays ? String(snapshot.displays) : "—";
    if (snapshot && snapshot.error) toast(snapshot.error, true);
  }

  async function startHost() {
    $("#host-start").disabled = true;
    try {
      renderHost(await invoke("start_host", { fps: 60 }));
    } catch (error) {
      toast(String(error), true);
      $("#host-start").disabled = false;
    }
  }

  async function stopSession() {
    try {
      await invoke("session_set_control", { enabled: false });
      await invoke("session_set_audio", { enabled: false });
      await invoke("stop_session");
      frameChannel = null;
      audioTime = 0;
      if (audioContext) audioContext.suspend();
      await loadRecentConnections();
      await loadGallery();
      $("#remote-screen").getContext("2d").clearRect(0, 0, 1e5, 1e5);
    } catch (error) {
      toast(String(error), true);
    }
  }

  function mouseFlag(button, down) {
    if (button === 0) return down ? 1 : 2;
    if (button === 2) return down ? 3 : 4;
    return down ? 5 : 6;
  }

  function pointerPosition(event) {
    const bounds = $("#remote-screen").getBoundingClientRect();
    return {
      x: Math.min(1, Math.max(0, (event.clientX - bounds.left) / bounds.width)),
      y: Math.min(1, Math.max(0, (event.clientY - bounds.top) / bounds.height)),
    };
  }

  async function sendPointer(event, flag, wheel) {
    const { x, y } = pointerPosition(event);
    try {
      await invoke("session_pointer", { x, y, flag, wheel });
    } catch (error) {
      console.warn(error);
    }
  }

  // Slint reports wheel notches as 60 logical pixels; the host accumulator
  // turns them into whole notches at the device's gain. Horizontal travel is
  // positive to the left, matching every host platform's native wheel sign.
  function wheelPixels(event, vertical) {
    const raw = vertical ? -event.deltaY : -event.deltaX;
    if (!raw) return 0;
    if (event.deltaMode === 1) return raw * 60;
    if (event.deltaMode === 2) return raw * 600;
    // A mouse notch arrives as 100–120 px in pixel mode.
    return Math.abs(raw) >= 100 ? Math.sign(raw) * 60 : raw;
  }

  function showIdentity(identity) {
    const deviceId = identity && identity.device_id ? String(identity.device_id) : "—";
    $("#device-id").textContent = deviceId;
    $("#copy-id").disabled = deviceId === "—";
    $("#device-count").textContent = "";
  }

  function renderTrustedDevices(devices) {
    const list = $("#trusted-list");
    list.replaceChildren();
    $("#trusted-count").textContent = devices.length ? String(devices.length) : "";
    if (!devices.length) {
      const empty = document.createElement("p");
      empty.className = "muted";
      empty.textContent = i18n.t("暂无可信设备");
      list.append(empty);
      return;
    }
    devices.forEach((device) => {
      const row = document.createElement("div");
      row.className = "trusted-row";

      const meta = document.createElement("div");
      meta.className = "trusted-meta";
      const name = document.createElement("strong");
      name.textContent = device.name || device.deviceId;
      const id = document.createElement("span");
      id.className = "muted";
      id.textContent = device.deviceId;
      const fingerprint = document.createElement("code");
      fingerprint.className = "fingerprint";
      fingerprint.hidden = true;
      fingerprint.textContent = device.fingerprint;
      meta.append(name, id, fingerprint);

      const actions = document.createElement("div");
      actions.className = "trusted-actions";
      const showFingerprint = document.createElement("button");
      showFingerprint.className = "ghost";
      showFingerprint.type = "button";
      showFingerprint.textContent = i18n.t("查看指纹");
      showFingerprint.addEventListener("click", () => {
        fingerprint.hidden = !fingerprint.hidden;
        showFingerprint.textContent = i18n.t(fingerprint.hidden ? "查看指纹" : "收起指纹");
      });
      const remove = document.createElement("button");
      remove.className = "ghost";
      remove.type = "button";
      remove.textContent = i18n.t("移除信任");
      remove.addEventListener("click", async () => {
        if (!window.confirm(i18n.t("移除信任") + "?")) return;
        try {
          await invoke("remove_trusted_device", { publicKey: device.publicKey });
          await loadTrustedDevices();
        } catch (error) {
          toast(i18n.t("操作失败") + " " + error, true);
        }
      });
      actions.append(showFingerprint, remove);
      row.append(meta, actions);
      list.append(row);
    });
  }

  async function loadTrustedDevices() {
    try {
      renderTrustedDevices(await invoke("trusted_devices"));
    } catch (error) {
      const list = $("#trusted-list");
      list.replaceChildren();
      const failed = document.createElement("p");
      failed.className = "muted";
      failed.textContent = String(error);
      list.append(failed);
    }
  }

  function renderRecentConnections(connections) {
    const list = $("#recent-list");
    list.replaceChildren();
    $("#device-count").textContent = connections.length ? String(connections.length) : "";
    if (!connections.length) {
      const empty = document.createElement("p");
      empty.className = "muted";
      empty.textContent = i18n.t("连接过的设备会显示在这里，方便下次快速访问。");
      list.append(empty);
      return;
    }
    connections.forEach((connection) => {
      const row = document.createElement("div");
      row.className = "recent-row";

      const preview = document.createElement("div");
      preview.className = "recent-preview";
      if (connection.preview) {
        const image = document.createElement("img");
        image.src = "data:image/png;base64," + connection.preview;
        image.alt = "";
        preview.append(image);
      }

      const meta = document.createElement("div");
      meta.className = "trusted-meta";
      const name = document.createElement("strong");
      name.textContent = connection.hostName || connection.remoteId;
      const id = document.createElement("span");
      id.className = "muted";
      id.textContent = connection.remoteId;
      const detail = document.createElement("span");
      detail.className = "muted";
      const connectedAt = connection.connectedAt
        ? new Date(connection.connectedAt * 1000).toLocaleString()
        : "";
      detail.textContent = [connection.platform, connectedAt].filter(Boolean).join(" · ");
      meta.append(name, id, detail);
      if (connection.online === true || connection.online === false) {
        const presence = document.createElement("span");
        presence.className = "presence" + (connection.online ? " is-online" : "");
        presence.textContent = i18n.t(connection.online ? "在线" : "离线");
        meta.append(presence);
      }

      const actions = document.createElement("div");
      actions.className = "trusted-actions";
      const connect = document.createElement("button");
      connect.className = "ghost";
      connect.type = "button";
      connect.textContent = i18n.t("连接");
      connect.addEventListener("click", () => {
        $("#remote-id").value = connection.remoteId;
        connectSession();
      });
      const remove = document.createElement("button");
      remove.className = "ghost";
      remove.type = "button";
      remove.textContent = i18n.t("删除");
      remove.addEventListener("click", async () => {
        if (!window.confirm(i18n.t("删除") + "?")) return;
        try {
          await invoke("remove_recent_connection", { remoteId: connection.remoteId });
          await loadRecentConnections();
        } catch (error) {
          toast(i18n.t("操作失败") + " " + error, true);
        }
      });
      actions.append(connect, remove);

      row.append(preview, meta, actions);
      list.append(row);
    });
  }

  function transferStatus(file) {
    if (file.status === "completed") return i18n.t("已完成");
    if (file.status === "failed") return i18n.t("失败");
    if (file.status === "cancelled") return i18n.t("已取消");
    const percent = file.total
      ? Math.min(100, Math.floor((file.received / file.total) * 100))
      : 0;
    return i18n.t("正在接收") + " " + percent + "%";
  }

  function renderFileTransfers(files) {
    const list = $("#file-transfer-list");
    list.replaceChildren();
    $("#file-transfer-count").textContent = files.length ? String(files.length) : "";
    if (!files.length) {
      const empty = document.createElement("p");
      empty.className = "muted";
      empty.textContent = i18n.t("暂无接收的文件");
      list.append(empty);
      return;
    }
    files.forEach((file) => {
      const row = document.createElement("div");
      row.className = "transfer-row";
      const meta = document.createElement("div");
      meta.className = "trusted-meta";
      const name = document.createElement("strong");
      name.textContent = file.name;
      const remote = document.createElement("span");
      remote.className = "muted";
      remote.textContent = file.remote;
      meta.append(name, remote);
      const status = document.createElement("span");
      status.className = "transfer-status is-" + file.status;
      status.textContent = transferStatus(file);
      row.append(meta, status);
      list.append(row);
    });
  }

  async function loadRecentConnections() {
    try {
      renderRecentConnections(await invoke("recent_connections"));
    } catch (error) {
      const list = $("#recent-list");
      list.replaceChildren();
      const failed = document.createElement("p");
      failed.className = "muted";
      failed.textContent = String(error);
      list.append(failed);
    }
  }

  let gallery = null;
  let galleryGroup = "*";
  let galleryEditingDevice = "";
  let galleryCapacitySyncing = false;
  let galleryPageClamping = false;
  const galleryCredentials = new Map();
  const GALLERY_FRAME_RATES = [0, 15, 30, 60, 120, 144];
  const GALLERY_BANDWIDTHS = [2, 5, 10, 20, 50, 100];

  function galleryMemberMap(snapshot) {
    const members = new Map();
    const groups = new Map();
    for (const member of snapshot.members || []) {
      if (!members.has(member.id)) members.set(member.id, member);
      if (!groups.has(member.id)) groups.set(member.id, new Set());
      if (member.group) groups.get(member.id).add(member.group);
    }
    return { members, groups };
  }

  function galleryVisibleIds(snapshot, groups) {
    const ids = Array.isArray(snapshot.wallIds) ? snapshot.wallIds : [];
    if (galleryGroup === "*") return ids;
    return ids.filter((id) => {
      const assigned = groups.get(id) || new Set();
      return galleryGroup === "" ? assigned.size === 0 : assigned.has(galleryGroup);
    });
  }

  function galleryGeometry() {
    const wall = $("#gallery-wall");
    const gap = parseFloat(getComputedStyle(wall).rowGap) || 12;
    const cardWidth = 216;
    const cardHeight = Math.round((cardWidth * 9) / 16) + 130;
    const columns = Math.max(1, Math.floor((wall.clientWidth + gap) / (cardWidth + gap)));
    const rows = Math.max(1, Math.floor((wall.clientHeight + gap) / (cardHeight + gap)));
    return Math.min(48, columns * rows);
  }

  let gallerySequence = 0;
  let galleryApplied = 0;

  // Renders only the newest gallery command result; a slow capacity or page
  // reply must not overwrite a later add, remove or group change.
  function galleryInvoke(command, args) {
    const sequence = ++gallerySequence;
    return invoke(command, args).then((snapshot) => {
      if (sequence > galleryApplied) {
        galleryApplied = sequence;
        renderGallery(snapshot);
      }
      return snapshot;
    });
  }

  function syncGalleryCapacity(count) {
    if (!gallery || galleryCapacitySyncing) return;
    const capacity = galleryGeometry();
    if (capacity === gallery.capacity) return;
    galleryCapacitySyncing = true;
    galleryInvoke("gallery_capacity", { capacity, count })
      .catch((error) => toast(String(error), true))
      .finally(() => {
        galleryCapacitySyncing = false;
      });
  }

  function galleryGroupOptions(snapshot) {
    const select = $("#gallery-group");
    const options = [["*", i18n.t("全部设备")], ["", i18n.t("未分组")]].concat(
      (snapshot.groups || []).map((name) => [name, name])
    );
    if (!options.some(([value]) => value === galleryGroup)) galleryGroup = "*";
    select.replaceChildren(...options.map(([value, label]) => new Option(label, value)));
    select.value = galleryGroup;
    $("#gallery-group-options").replaceChildren(
      ...(snapshot.groups || []).map((name) => new Option(name, name))
    );
  }

  function fillGalleryStream(snapshot) {
    const resolutions = [
      i18n.t("跟随设备设置"),
      "320 × 180",
      "640 × 360",
      "1280 × 720",
      "1920 × 1080",
      "2560 × 1440",
      "3840 × 2160",
      i18n.t("原始分辨率"),
    ];
    $("#gallery-resolution").replaceChildren(
      ...resolutions.map((label, index) => new Option(label, String(index)))
    );
    $("#gallery-resolution").value = String(snapshot.streamResolution);
    $("#gallery-frame-rate").replaceChildren(
      new Option(i18n.t("跟随设备设置"), "0"),
      ...GALLERY_FRAME_RATES.slice(1).map((rate, index) => new Option(rate + " FPS", String(index + 1)))
    );
    $("#gallery-frame-rate").value = String(
      Math.max(0, GALLERY_FRAME_RATES.indexOf(snapshot.streamFrameRate))
    );
    $("#gallery-bandwidth").replaceChildren(
      ...GALLERY_BANDWIDTHS.map((rate, index) => new Option(rate + " Mbps", String(index)))
    );
    $("#gallery-bandwidth").value = String(
      Math.max(0, GALLERY_BANDWIDTHS.indexOf(snapshot.streamBandwidthMbps))
    );
  }

  function galleryCard(id, member, assigned, selected, visibleIds) {
    const card = document.createElement("div");
    card.className = "gallery-card" + (selected ? " is-selected" : "");
    card.draggable = true;
    card.dataset.id = id;

    const top = document.createElement("div");
    top.className = "gallery-card-top";
    const check = document.createElement("input");
    check.type = "checkbox";
    check.checked = selected;
    check.addEventListener("change", () => {
      galleryInvoke("gallery_select", { remoteId: id, selected: check.checked }).catch((error) =>
        toast(String(error), true)
      );
    });
    top.append(check);
    if (member && (member.online === true || member.online === false)) {
      const presence = document.createElement("span");
      presence.className = "presence" + (member.online ? " is-online" : "");
      presence.textContent = i18n.t(member.online ? "在线" : "离线");
      top.append(presence);
    }
    card.append(top);

    const preview = document.createElement("div");
    preview.className = "gallery-preview";
    if (member && member.preview) {
      const image = document.createElement("img");
      image.src = "data:image/png;base64," + member.preview;
      image.alt = "";
      image.draggable = false;
      preview.append(image);
    } else {
      preview.textContent = i18n.t("未连接");
    }
    card.append(preview);

    const meta = document.createElement("div");
    meta.className = "gallery-meta";
    const name = document.createElement("strong");
    name.textContent = (member && member.hostName) || id;
    const code = document.createElement("span");
    code.className = "muted";
    code.textContent = id;
    const group = document.createElement("span");
    group.className = "muted";
    group.textContent = [...assigned].join(", ") || i18n.t("未分组");
    meta.append(name, code, group);
    card.append(meta);

    const actions = document.createElement("div");
    actions.className = "gallery-card-actions";
    const connect = document.createElement("button");
    connect.className = "ghost";
    connect.type = "button";
    connect.textContent = i18n.t("连接");
    connect.disabled = !/^\d{9}$/.test(id);
    connect.addEventListener("click", () => connectGalleryDevice(id));
    const edit = document.createElement("button");
    edit.className = "ghost";
    edit.type = "button";
    edit.textContent = i18n.t("修改分组");
    edit.addEventListener("click", () => openGalleryGroup(id, assigned));
    const remove = document.createElement("button");
    remove.className = "ghost";
    remove.type = "button";
    remove.textContent = i18n.t("删除");
    remove.addEventListener("click", () => removeGalleryDevice(id));
    actions.append(connect, edit, remove);
    card.append(actions);

    card.addEventListener("dragstart", (event) => {
      event.dataTransfer.setData("text/plain", id);
      event.dataTransfer.effectAllowed = "move";
    });
    card.addEventListener("dragover", (event) => event.preventDefault());
    card.addEventListener("drop", (event) => {
      event.preventDefault();
      const source = event.dataTransfer.getData("text/plain");
      if (!source || source === id) return;
      galleryInvoke("gallery_swap", { source, target: id, visibleIds }).catch((error) =>
        toast(String(error), true)
      );
    });
    return card;
  }

  function renderGallery(snapshot) {
    if (!snapshot) return;
    gallery = snapshot;
    const { members, groups } = galleryMemberMap(snapshot);
    const visible = galleryVisibleIds(snapshot, groups);
    galleryGroupOptions(snapshot);
    const capacity = Math.max(1, snapshot.capacity);
    const pages = Math.max(1, Math.ceil(visible.length / capacity));
    if (snapshot.page > pages - 1 && !galleryPageClamping) {
      galleryPageClamping = true;
      galleryInvoke("gallery_page", { page: pages - 1 })
        .catch((error) => toast(String(error), true))
        .finally(() => {
          galleryPageClamping = false;
        });
      return;
    }
    const pageIds = visible.slice(snapshot.page * capacity, (snapshot.page + 1) * capacity);
    const selected = new Set(snapshot.selected || []);
    $("#gallery-count").textContent = selected.size
      ? visible.length + " · " + selected.size
      : String(visible.length);

    const wall = $("#gallery-wall");
    wall.replaceChildren();
    if (!pageIds.length) {
      const empty = document.createElement("p");
      empty.className = "muted gallery-empty";
      empty.textContent =
        galleryGroup === "*" || galleryGroup === ""
          ? i18n.t("添加设备，建立你的桌面墙")
          : i18n.t("该分组暂无近期连接");
      wall.append(empty);
    }
    for (const id of pageIds) {
      wall.append(
        galleryCard(id, members.get(id), groups.get(id) || new Set(), selected.has(id), visible)
      );
    }

    $("#gallery-page").textContent = snapshot.page + 1 + " / " + pages;
    $("#gallery-prev").disabled = snapshot.page <= 0;
    $("#gallery-next").disabled = snapshot.page >= pages - 1;
    const allSelected = visible.length > 0 && visible.every((id) => selected.has(id));
    $("#gallery-select-all").textContent = i18n.t(allSelected ? "取消全选" : "全选");
    const renameable = galleryGroup !== "*" && galleryGroup !== "";
    $("#gallery-rename-group").disabled = !renameable;
    $("#gallery-delete-group").disabled = !renameable;
    fillGalleryStream(snapshot);
    syncGalleryCapacity(visible.length);
  }

  async function loadGallery() {
    try {
      await galleryInvoke("gallery_snapshot");
    } catch (error) {
      toast(String(error), true);
    }
  }

  function connectGalleryDevice(id) {
    $("#remote-id").value = id + (galleryCredentials.has(id) ? "@" + galleryCredentials.get(id) : "");
    selectView("connect");
    connectSession();
  }

  async function removeGalleryDevice(id) {
    const inGroup = galleryGroup !== "*" && galleryGroup !== "";
    if (!window.confirm(i18n.t(inGroup ? "从当前分组移除此设备？" : "删除") + "?")) return;
    try {
      await (inGroup
        ? galleryInvoke("gallery_remove", { remoteId: id, group: galleryGroup })
        : galleryInvoke("gallery_forget", { remoteId: id }));
    } catch (error) {
      toast(String(error), true);
    }
  }

  async function openGalleryAdd() {
    $("#gallery-add-id").value = "";
    $("#gallery-add-password").value = "";
    $("#gallery-add-group").value = "";
    const list = $("#gallery-recent");
    list.replaceChildren();
    try {
      const connections = await invoke("recent_connections");
      const onWall = new Set((gallery && gallery.wallIds) || []);
      if (!connections.length) {
        const empty = document.createElement("p");
        empty.className = "muted";
        empty.textContent = i18n.t("连接过的设备会显示在这里，方便下次快速访问。");
        list.append(empty);
      }
      for (const connection of connections) {
        const label = document.createElement("label");
        label.className = "gallery-pick-row";
        const check = document.createElement("input");
        check.type = "checkbox";
        check.value = connection.remoteId;
        check.disabled = onWall.has(connection.remoteId);
        const text = document.createElement("span");
        text.textContent =
          (connection.hostName || connection.remoteId) + " · " + connection.remoteId;
        label.append(check, text);
        list.append(label);
      }
    } catch (error) {
      toast(String(error), true);
    }
    $("#gallery-add-dialog").showModal();
    $("#gallery-add-id").focus();
  }

  async function confirmGalleryAdd() {
    const raw = $("#gallery-add-id").value.trim();
    const credential = $("#gallery-add-password").value;
    const group = $("#gallery-add-group").value.trim();
    const picked = [...document.querySelectorAll("#gallery-recent input:checked")].map(
      (input) => input.value
    );
    if (!raw && !picked.length) {
      toast(i18n.t("设备 ID"), true);
      return;
    }
    try {
      if (raw) {
        const id = /^\d{9}$/.test(raw) ? raw : await invoke("gallery_register_endpoint", { endpoint: raw });
        await galleryInvoke("gallery_add", { remoteId: id, group });
        if (credential) galleryCredentials.set(id, credential);
      }
      if (picked.length) {
        await galleryInvoke("gallery_add_many", { remoteIds: picked, group });
      }
      $("#gallery-add-dialog").close();
    } catch (error) {
      toast(String(error), true);
    }
  }

  function openGalleryGroup(id, assigned) {
    galleryEditingDevice = id;
    $("#gallery-group-device").textContent = id;
    const list = $("#gallery-group-list");
    list.replaceChildren();
    for (const name of (gallery && gallery.groups) || []) {
      const label = document.createElement("label");
      label.className = "gallery-pick-row";
      const check = document.createElement("input");
      check.type = "checkbox";
      check.value = name;
      check.checked = assigned.has(name);
      const text = document.createElement("span");
      text.textContent = name;
      label.append(check, text);
      list.append(label);
    }
    if (!list.childElementCount) {
      const empty = document.createElement("p");
      empty.className = "muted";
      empty.textContent = i18n.t("未分组");
      list.append(empty);
    }
    $("#gallery-group-new").value = "";
    $("#gallery-group-dialog").showModal();
  }

  async function saveGalleryGroup() {
    if (!galleryEditingDevice) return;
    const names = [...document.querySelectorAll("#gallery-group-list input:checked")].map(
      (input) => input.value
    );
    const extra = $("#gallery-group-new").value.trim();
    if (extra) names.push(extra);
    try {
      await galleryInvoke("gallery_set_groups", {
        remoteId: galleryEditingDevice,
        groups: names,
        extraReserved: [],
      });
      $("#gallery-group-dialog").close();
    } catch (error) {
      toast(String(error), true);
    }
  }

  function openGalleryRename() {
    if (galleryGroup === "*" || galleryGroup === "") return;
    $("#gallery-rename-input").value = galleryGroup;
    $("#gallery-rename-dialog").showModal();
    $("#gallery-rename-input").focus();
  }

  async function saveGalleryRename() {
    if (galleryGroup === "*" || galleryGroup === "") return;
    const name = $("#gallery-rename-input").value.trim();
    try {
      await galleryInvoke("gallery_rename_group", {
        oldName: galleryGroup,
        newName: name,
        extraReserved: [],
      });
      galleryGroup = name;
      renderGallery(gallery);
      $("#gallery-rename-dialog").close();
    } catch (error) {
      toast(String(error), true);
    }
  }

  async function deleteGalleryGroup() {
    if (galleryGroup === "*" || galleryGroup === "") return;
    if (!window.confirm(i18n.t("删除分组") + " " + galleryGroup + "?")) return;
    const name = galleryGroup;
    try {
      galleryGroup = "*";
      await galleryInvoke("gallery_delete_group", { name });
    } catch (error) {
      toast(String(error), true);
    }
  }

  function galleryStreamChanged() {
    galleryInvoke("gallery_stream", {
      resolution: Number($("#gallery-resolution").value),
      frameRate: Number($("#gallery-frame-rate").value),
      bandwidth: Number($("#gallery-bandwidth").value),
    }).catch((error) => toast(String(error), true));
  }

  function gallerySelectAll() {
    if (!gallery) return;
    const { groups } = galleryMemberMap(gallery);
    const visible = galleryVisibleIds(gallery, groups);
    const selected = new Set(gallery.selected || []);
    const allSelected = visible.length > 0 && visible.every((id) => selected.has(id));
    galleryInvoke("gallery_select_all", { remoteIds: visible, selected: !allSelected }).catch(
      (error) => toast(String(error), true)
    );
  }

  function galleryChangePage(delta) {
    if (!gallery) return;
    galleryInvoke("gallery_page", { page: Math.max(0, gallery.page + delta) }).catch((error) =>
      toast(String(error), true)
    );
  }

  let announcementState = null;
  let announcementSelection = null;

  // Same gate as the Rust open_url command; keeps stray text as text.
  function webUrl(url) {
    const match = /^https?:\/\/([^/?#]+)/i.exec(url || "");
    return Boolean(match) && !match[1].endsWith("@") && !/[\u0000- \u007f\\<>"]/.test(url);
  }

  function trimUrl(url) {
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

  // shortcut: label links end at the first ")", no balanced-paren URLs.
  const LINK_PATTERN =
    /\[([^\[\]\r\n]+)\]\((https?:\/\/[^\s<>"'`\\{}\[\]，。；：！？、（）【】《》「」『』“”‘’]+)\)|(https?:\/\/[^\s<>"'`\\{}\[\]，。；：！？、（）【】《》「」『』“”‘’]+)/gi;

  function linkify(text) {
    const fragment = document.createDocumentFragment();
    let last = 0;
    let match;
    LINK_PATTERN.lastIndex = 0;
    while ((match = LINK_PATTERN.exec(text))) {
      if (match.index > last) {
        fragment.append(document.createTextNode(text.slice(last, match.index)));
      }
      let label;
      let url;
      let trailing = "";
      if (match[1] !== undefined) {
        label = match[1];
        url = match[2];
      } else {
        const trimmed = trimUrl(match[3]);
        label = trimmed;
        url = trimmed;
        trailing = match[3].slice(trimmed.length);
      }
      if (webUrl(url)) {
        const link = document.createElement("a");
        link.href = "#";
        link.textContent = label;
        link.addEventListener("click", (event) => {
          event.preventDefault();
          invoke("open_url", { url }).catch(() => {});
        });
        fragment.append(link, document.createTextNode(trailing));
      } else {
        fragment.append(document.createTextNode(match[0]));
      }
      last = match.index + match[0].length;
    }
    if (last < text.length) {
      fragment.append(document.createTextNode(text.slice(last)));
    }
    return fragment;
  }

  async function dismissAnnouncement(item) {
    if (!window.confirm(i18n.t("删除这条公告？"))) return;
    try {
      if (announcementSelection && announcementSelection.id === item.id) announcementSelection = null;
      renderAnnouncements(
        await invoke("announcement_dismiss", { id: item.id, revision: item.revision })
      );
    } catch (error) {
      toast(i18n.t("无法删除这条公告，请重试。"), true);
    }
  }

  function selectAnnouncement(item) {
    const same =
      announcementSelection &&
      announcementSelection.id === item.id &&
      announcementSelection.revision === item.revision;
    announcementSelection = same ? null : { id: item.id, revision: item.revision };
    if (!same && !item.read) {
      invoke("announcement_read", { id: item.id, revision: item.revision })
        .then(renderAnnouncements)
        .catch((error) => toast(String(error), true));
    } else if (announcementState) {
      renderAnnouncements(announcementState);
    }
  }

  function announcementRow(item, selected) {
    const row = document.createElement("div");
    row.className = "announcement-row" + (selected ? " is-selected" : "");

    const line = document.createElement("div");
    line.className = "announcement-line";
    const head = document.createElement("button");
    head.type = "button";
    head.className = "announcement-head" + (item.read ? "" : " is-unread");
    const dot = document.createElement("span");
    dot.className = "announcement-dot";
    dot.hidden = Boolean(item.read);
    const title = document.createElement("strong");
    title.textContent = item.title || "";
    const date = document.createElement("span");
    date.className = "muted";
    date.textContent = item.updated_at
      ? new Date(item.updated_at * 1000).toLocaleString()
      : "";
    head.append(dot, title, date);
    head.addEventListener("click", () => selectAnnouncement(item));

    const remove = document.createElement("button");
    remove.className = "ghost";
    remove.type = "button";
    remove.textContent = i18n.t("删除公告");
    remove.addEventListener("click", (event) => {
      event.stopPropagation();
      dismissAnnouncement(item);
    });
    line.append(head, remove);
    row.append(line);

    if (selected) {
      const body = document.createElement("div");
      body.className = "announcement-body";
      if (item.body) {
        body.append(linkify(item.body));
      } else {
        body.textContent = announcementState && announcementState.loading ? i18n.t("加载中…") : "";
      }
      row.append(body);
    }
    return row;
  }

  function renderAnnouncements(snapshot) {
    if (!snapshot) return;
    announcementState = snapshot;
    const list = $("#announcement-list");
    list.replaceChildren();

    const badge = $("#announcement-unread");
    badge.hidden = !snapshot.unread;
    badge.textContent = snapshot.unread > 99 ? "99+" : String(snapshot.unread || "");

    const status = $("#announcement-status");
    const messages = [];
    if (snapshot.failed) messages.push(i18n.t("公告加载失败，请重试。"));
    if (snapshot.readSaveFailed || snapshot.deleteFailed) {
      messages.push(i18n.t("已读或删除状态保存失败，请重试"));
    }
    status.hidden = messages.length === 0;
    status.textContent = messages.join(" ");

    const items = snapshot.items || [];
    if (
      announcementSelection &&
      !items.some(
        (item) =>
          item.id === announcementSelection.id && item.revision === announcementSelection.revision
      )
    ) {
      announcementSelection = null;
    }
    if (!items.length) {
      const empty = document.createElement("p");
      empty.className = "muted";
      if (snapshot.loading) empty.textContent = i18n.t("加载中…");
      else if (!snapshot.loaded) empty.textContent = i18n.t("连接服务器后可获取最新公告。");
      else empty.textContent = i18n.t("暂无公告");
      list.append(empty);
    } else {
      items.forEach((item) => {
        const selected =
          announcementSelection &&
          announcementSelection.id === item.id &&
          announcementSelection.revision === item.revision;
        list.append(announcementRow(item, selected));
      });
    }

    const more = $("#announcement-more");
    more.hidden = !(snapshot.loaded && items.length < snapshot.total);
    more.disabled = Boolean(snapshot.loading);
    $("#announcement-read-all").disabled = !snapshot.unread;
  }

  async function refreshAnnouncements(command) {
    try {
      renderAnnouncements(await invoke(command || "announcement_refresh"));
    } catch (error) {
      toast(String(error), true);
    }
  }

  function showBuild(info) {
    $("#version").textContent = "v" + info.version;
    $("#about-version").textContent = info.version;
    $("#about-revision").textContent =
      info.cacrremoteRevision + " (" + info.cacrremoteState + ")";
    $("#about-minirtc").textContent = info.minirtcRevision + " (" + info.minirtcState + ")";
  }

  async function exportDiagnostics() {
    try {
      const defaultPath = await invoke("diagnostic_file_name");
      const destination = await invoke("plugin:dialog|save", {
        options: { defaultPath },
      });
      if (!destination) return;
      try {
        await invoke("export_diagnostics", { destination });
        toast(i18n.t("诊断日志已导出，请将 ZIP 附到 GitHub Issue。"));
      } catch (error) {
        toast(
          i18n.t(
            String(error) === "no_logs"
              ? "没有找到可导出的日志。"
              : String(error) === "read_failed"
                ? "无法读取日志，请稍后重试。"
                : "无法保存诊断包，请选择其他位置重试。"
          ),
          true
        );
      }
    } catch (error) {
      toast(String(error), true);
    }
  }

  let updateEnvelope = "";
  let updateUrl = "";
  let updateTimer = null;

  function stopUpdatePoll() {
    if (updateTimer !== null) {
      clearInterval(updateTimer);
      updateTimer = null;
    }
  }

  function startUpdatePoll() {
    stopUpdatePoll();
    updateTimer = setInterval(async () => {
      try {
        renderUpdateState(await invoke("update_state"));
      } catch {
        stopUpdatePoll();
      }
    }, 500);
  }

  function renderUpdateState(state) {
    const status = $("#update-status");
    $("#cancel-update").hidden = !["downloading", "preparing"].includes(state.state);
    if (state.state === "downloading") {
      status.textContent = i18n.t("正在下载更新") + " " + state.progress + "%";
    } else if (state.state === "preparing") {
      status.textContent = i18n.t("正在准备更新…");
    } else if (state.state === "ready") {
      status.textContent = i18n.t("正在安装…");
      stopUpdatePoll();
    } else if (state.state === "failed") {
      status.textContent = state.error || i18n.t("更新失败，请稍后重试。");
      stopUpdatePoll();
    }
    if (!["downloading", "preparing"].includes(state.state)) $("#cancel-update").hidden = true;
  }

  function describeUpdate(result) {
    const status = $("#update-status");
    updateEnvelope = "";
    updateUrl = "";
    $("#install-update").hidden = true;
    $("#update-download").hidden = true;
    if (result.status === "available") {
      updateEnvelope = result.envelope || "";
      updateUrl = result.downloadUrl || "";
      status.textContent =
        i18n.t("发现新版本 {0}").replace("{0}", "v" + result.version) +
        (result.releaseName ? " · " + result.releaseName : "");
      $("#install-update").hidden = !updateEnvelope;
      $("#update-download").hidden = !!updateEnvelope || !updateUrl;
    } else if (result.status === "up-to-date") {
      status.textContent = i18n.t("已是最新版本") + " (v" + result.currentVersion + ")";
    } else {
      status.textContent = i18n.t("检查更新失败，请稍后重试。");
    }
  }

  async function checkUpdate() {
    $("#update-status").textContent = i18n.t("正在检查更新…");
    $("#install-update").hidden = true;
    $("#update-download").hidden = true;
    try {
      describeUpdate(await invoke("update_check"));
    } catch (error) {
      $("#update-status").textContent = String(error);
    }
  }

  async function installUpdate() {
    if (!updateEnvelope) return;
    try {
      if (!(await invoke("update_start", { envelope: updateEnvelope }))) {
        toast(i18n.t("此安装不支持应用内更新，请从发布页下载。"), true);
        return;
      }
      $("#install-update").hidden = true;
      renderUpdateState(await invoke("update_state"));
      startUpdatePoll();
    } catch (error) {
      toast(String(error), true);
    }
  }

  async function cancelUpdate() {
    try {
      await invoke("update_cancel");
      const state = await invoke("update_state");
      renderUpdateState(state);
      if (state.state === "idle") {
        $("#update-status").textContent = i18n.t("更新已取消");
      }
    } catch (error) {
      toast(String(error), true);
    }
  }

  function toast(message, isError) {
    const element = $("#toast");
    element.textContent = message;
    element.classList.toggle("is-error", Boolean(isError));
    element.classList.add("is-visible");
    window.clearTimeout(toast.timer);
    toast.timer = window.setTimeout(() => element.classList.remove("is-visible"), 2600);
  }

  function selectView(name) {
    document.querySelectorAll(".view").forEach((view) => {
      view.classList.toggle("is-active", view.id === "view-" + name);
    });
    document.querySelectorAll(".tab").forEach((tab) => {
      tab.classList.toggle("is-active", tab.dataset.view === name);
    });
  }

  async function saveSettings(next, successMessage) {
    try {
      await invoke("save_settings", { settings: next });
      settings = next;
      populateForm();
      showConnectionState();
      $("#save-status").textContent = successMessage || i18n.t("已保存并生效。");
      if (successMessage) toast(successMessage);
      return true;
    } catch (error) {
      const message = i18n.t("保存设置失败，原设置保持不变。请检查日志。");
      $("#save-status").textContent = message + " " + error;
      toast(message, true);
      return false;
    }
  }

  async function start() {
    document.querySelectorAll(".tab").forEach((tab) => {
      tab.addEventListener("click", () => {
        selectView(tab.dataset.view);
        if (tab.dataset.view === "gallery") loadGallery();
      });
    });

    $("#settings-form").addEventListener("submit", async (event) => {
      event.preventDefault();
      const next = gatherForm();
      if (next.signalServerPort < 1 || next.signalServerPort > 65535) {
        toast(i18n.t("请输入 1–65535 范围内的信令端口。"), true);
        return;
      }
      await saveSettings(next);
    });

    $("#session-connect").addEventListener("click", connectSession);
    $("#session-stop").addEventListener("click", stopSession);
    $("#session-files").addEventListener("click", () => {
      if (fileOperation === null) $("#file-browser-transfers").replaceChildren();
      $("#file-browser").showModal();
      readListing("");
    });
    $("#file-browser-up").addEventListener("click", () => readListing(fileBrowserParent));
    $("#file-browser-refresh").addEventListener("click", () => readListing(fileBrowserPath));
    $("#file-browser-upload").addEventListener("click", uploadFiles);
    $("#file-browser-cancel").addEventListener("click", cancelOperation);
    $("#file-browser-close").addEventListener("click", () => $("#file-browser").close());
    $("#file-browser").addEventListener("close", () => {
      fileBrowserGeneration += 1;
      cancelListing();
      $("#file-browser-list").replaceChildren();
      $("#file-browser-status").hidden = true;
    });
    $("#file-save-path-browse").addEventListener("click", async () => {
      try {
        const selected = await invoke("plugin:dialog|open", {
          options: { directory: true, multiple: false, title: i18n.t("选择保存目录") },
        });
        if (typeof selected === "string" && selected) $("#file-save-path").value = selected;
      } catch (error) {
        toast(String(error), true);
      }
    });
    $("#host-start").addEventListener("click", startHost);
    $("#export-diagnostics").addEventListener("click", exportDiagnostics);
    $("#check-update").addEventListener("click", checkUpdate);
    $("#install-update").addEventListener("click", installUpdate);
    $("#cancel-update").addEventListener("click", cancelUpdate);
    $("#update-download").addEventListener("click", () => {
      if (updateUrl) invoke("open_url", { url: updateUrl });
    });
    $("#host-stop").addEventListener("click", async () => {
      await invoke("stop_host");
      renderHost(await invoke("host_snapshot"));
    });

    $("#gallery-add").addEventListener("click", openGalleryAdd);
    $("#gallery-add-cancel").addEventListener("click", () => $("#gallery-add-dialog").close());
    $("#gallery-add-confirm").addEventListener("click", confirmGalleryAdd);
    $("#gallery-group-cancel").addEventListener("click", () => $("#gallery-group-dialog").close());
    $("#gallery-group-save").addEventListener("click", saveGalleryGroup);
    $("#gallery-rename-cancel").addEventListener("click", () => $("#gallery-rename-dialog").close());
    $("#gallery-rename-save").addEventListener("click", saveGalleryRename);
    $("#gallery-select-all").addEventListener("click", gallerySelectAll);
    $("#gallery-prev").addEventListener("click", () => galleryChangePage(-1));
    $("#gallery-next").addEventListener("click", () => galleryChangePage(1));
    $("#gallery-group").addEventListener("change", (event) => {
      galleryGroup = event.target.value;
      renderGallery(gallery);
    });
    $("#gallery-rename-group").addEventListener("click", openGalleryRename);
    $("#gallery-delete-group").addEventListener("click", deleteGalleryGroup);
    for (const selector of ["#gallery-resolution", "#gallery-frame-rate", "#gallery-bandwidth"]) {
      $(selector).addEventListener("change", galleryStreamChanged);
    }
    window.addEventListener("resize", () => {
      if (!gallery) return;
      syncGalleryCapacity(galleryVisibleIds(gallery, galleryMemberMap(gallery).groups).length);
    });

    $("#announcement-refresh").addEventListener("click", () =>
      refreshAnnouncements("announcement_refresh")
    );
    $("#announcement-read-all").addEventListener("click", () =>
      refreshAnnouncements("announcement_read_all")
    );
    $("#announcement-more").addEventListener("click", () =>
      refreshAnnouncements("announcement_load_more")
    );
    $("#announcement-list").addEventListener(
      "scroll",
      (event) => {
        const list = event.target;
        const more = $("#announcement-more");
        if (
          !more.hidden &&
          !more.disabled &&
          list.scrollHeight - list.scrollTop - list.clientHeight < 80
        ) {
          refreshAnnouncements("announcement_load_more");
        }
      },
      { passive: true }
    );

    const screen = $("#remote-screen");
    screen.addEventListener("pointermove", (event) => sendPointer(event, 0, 0));
    screen.addEventListener("pointerdown", (event) => {
      screen.setPointerCapture(event.pointerId);
      sendPointer(event, mouseFlag(event.button, true), 0);
    });
    screen.addEventListener("pointerup", (event) =>
      sendPointer(event, mouseFlag(event.button, false), 0)
    );
    screen.addEventListener(
      "wheel",
      (event) => {
        event.preventDefault();
        const { x, y } = pointerPosition(event);
        for (const [vertical, delta] of [
          [true, wheelPixels(event, true)],
          [false, wheelPixels(event, false)],
        ]) {
          if (delta) {
            invoke("session_wheel", { x, y, vertical, delta }).catch((error) =>
              console.warn(error)
            );
          }
        }
      },
      { passive: false }
    );
    screen.addEventListener("keydown", (event) => {
      const key = event.keyCode;
      if (!key || key > 255) return;
      event.preventDefault();
      invoke("session_key", { key, down: true }).catch(() => {});
    });
    screen.addEventListener("keyup", (event) => {
      const key = event.keyCode;
      if (!key || key > 255) return;
      event.preventDefault();
      invoke("session_key", { key, down: false }).catch(() => {});
    });
    $("#session-control").addEventListener("change", (event) => {
      invoke("session_set_control", { enabled: event.target.checked }).catch((error) =>
        toast(String(error), true)
      );
      if (event.target.checked) screen.focus();
    });

    $("#session-audio").addEventListener("change", (event) => {
      invoke("session_set_audio", { enabled: event.target.checked }).catch((error) =>
        toast(String(error), true)
      );
      if (event.target.checked && audioContext) audioContext.resume();
    });

    $("#session-privacy").addEventListener("click", () => {
      invoke("session_toggle_privacy", { relock: false }).catch((error) =>
        toast(String(error), true)
      );
    });

    $("#session-privacy-unlock-dismiss").addEventListener("click", () => {
      invoke("session_dismiss_privacy_unlock").catch(() => {});
    });

    $("#session-privacy-unlock-lock").addEventListener("click", () => {
      invoke("session_toggle_privacy", { relock: true }).catch((error) =>
        toast(String(error), true)
      );
    });

    $("#session-wheel").addEventListener("input", (event) => {
      $("#session-wheel-value").textContent = event.target.value + "%";
    });

    $("#session-wheel").addEventListener("change", async (event) => {
      const value = Number(event.target.value);
      try {
        await invoke("save_wheel_sensitivity", { percent: value });
        wheelSensitivity = value;
      } catch (error) {
        event.target.value = String(wheelSensitivity);
        $("#session-wheel-value").textContent = wheelSensitivity + "%";
        toast(String(error), true);
      }
    });

    $("#session-swap").addEventListener("change", async (event) => {
      if (!settings) return;
      const saved = await saveSettings({ ...settings, swapMacosCtrlCmd: event.target.checked });
      if (!saved) event.target.checked = settings.swapMacosCtrlCmd;
    });

    $("#session-display").addEventListener("change", (event) => {
      invoke("session_select_display", { index: Number(event.target.value) }).catch(
        (error) => toast(String(error), true)
      );
    });

    $("#session-resolution").addEventListener("change", (event) => {
      const modes =
        (lastSnapshot && lastSnapshot.displayResolution && lastSnapshot.displayResolution.modes) || [];
      const mode = modes[Number(event.target.value)];
      if (!mode || !lastSnapshot) return;
      invoke("session_resolution", {
        display: lastSnapshot.display,
        width: mode.width,
        height: mode.height,
      }).catch((error) => toast(String(error), true));
    });

    for (const selector of ["#session-quality", "#session-frame-rate", "#session-preference"]) {
      $(selector).addEventListener("change", () => {
        invoke("session_video_settings", {
          quality: Number($("#session-quality").value),
          frameRate: Number($("#session-frame-rate").value),
          preference: Number($("#session-preference").value),
        }).catch((error) => toast(String(error), true));
      });
    }

    $("#copy-id").addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText($("#device-id").textContent);
        toast(i18n.t("已复制到剪贴板"));
      } catch (error) {
        toast(String(error), true);
      }
    });

    $("#language").addEventListener("change", async () => {
      const value = Number($("#language").value);
      const index = value === 10 ? -1 : value > 10 ? value - 1 : value;
      if (index < 0) i18n.followSystem();
      else i18n.setLanguage(index);
      renderSession(lastSnapshot);
      renderGallery(gallery);
      if (!settings) return;
      const next = { ...settings, languageSetting: value };
      if (await saveSettings(next)) buildLanguageOptions(value);
    });

    if (!invoke) {
      toast("Tauri API unavailable", true);
      return;
    }

    try {
      i18n.load(await invoke("localization_catalog"));
      i18n.followSystem();
      const [loadedSettings, identity, localIdentity, info, snapshot, host, announcementsSnapshot, transfersSnapshot, fileProgress, gallerySnapshot] =
        await Promise.all([
          invoke("settings"),
          invoke("identity"),
          invoke("local_identity"),
          invoke("build_info"),
          invoke("session_snapshot"),
          invoke("host_snapshot"),
          invoke("announcements"),
          invoke("file_transfers"),
          invoke("session_file_progress"),
          invoke("gallery_snapshot"),
        ]);
      settings = loadedSettings;
      const languageIndex =
        settings.languageSetting === 10
          ? -1
          : settings.languageSetting > 10
            ? settings.languageSetting - 1
            : settings.languageSetting;
      if (languageIndex >= 0) i18n.setLanguage(languageIndex);
      else i18n.followSystem();
      populateForm();
      if (settings.languageSetting === 10) $("#language").value = "10";
      showConnectionState();
      showIdentity(
        localIdentity && localIdentity.registered
          ? { device_id: localIdentity.deviceId }
          : identity
      );
      renderSession(snapshot);
      renderFileSend(fileProgress);
      renderHost(host);
      renderAnnouncements(announcementsSnapshot);
      renderFileTransfers(transfersSnapshot);
      galleryApplied = ++gallerySequence;
      renderGallery(gallerySnapshot);
      invoke("update_state").then(renderUpdateState).catch(() => {});
      if (listen) {
        await listen("session", (event) => renderSession(event.payload));
        await listen("host", (event) => renderHost(event.payload));
        await listen("announcements", (event) => renderAnnouncements(event.payload));
        await listen("presence", () => {
          loadRecentConnections();
          loadGallery();
        });
        await listen("file-transfer", (event) => renderFileTransfers(event.payload));
        await listen("file-send", (event) => renderFileSend(event.payload));
        await listen("open-settings", () => selectView("settings"));
        await listen("settings-changed", async () => {
          try {
            settings = await invoke("settings");
            populateForm();
            showConnectionState();
          } catch (error) {
            toast(String(error), true);
          }
        });
        await listen("tauri://drag-drop", sendDroppedFiles);
      }
      showBuild(info);
      await loadTrustedDevices();
      await loadRecentConnections();
      i18n.apply();
    } catch (error) {
      toast(String(error), true);
    }
  }

  window.addEventListener("DOMContentLoaded", start);
})();