const { invoke, getWin, listen, listenWin, bindScreenshotHotkey, bindThemeSync } = window.LQCommon;

let currentConfig = {
  x: null,
  y: null,
  full_height: null,
  refresh_seconds: -1,
  studio_usage_interval_min: 5,
  alpha_pct: 92,
  theme: "charcoal",
  window_material: "liquid_glass",
  color_scheme: "system",
  currency: "USD",
  currency_mode: "auto",
  source_currencies: { ag_gem: "USD", ag_cg: "USD", gem: "USD", wb: "CNY" },
  keep_warm: true,
  locked: false,
  always_on_top: true,
  auto_start: false,
  last_mode: "full",
  show_gemini: true,
  show_ag_gemini: true,
  show_ag_cg: true,
  show_studio: false,
  show_codex: false,
  prefer_agy_cli: false,
  agy_cli_path: "",
  codex_cli_path: "",
  show_workbuddy: false,
  gemini_sync_enabled: false,
  sparkline_window: "5h",
  bubble_enabled: true,
  bubble_on_change: true,
  bubble_on_warn: true,
  bubble_on_countdown: true,
  bubble_on_reset: true,
  bubble_on_idle: true,
  screenshot_hotkey: "Ctrl+Shift+S",
};
let lastChannels = { gemini: "需登录", agy: "需登录", studio: "需登录", gemini_err: "", agy_err: "", studio_err: "" };
let lastSnap = null;
let loginState = ""; // "", "waiting", "calibrating"
let isSyncing = false;
let recordingHotkey = false;
const isPrewarmBoot = new URLSearchParams(location.search).has("prewarm")
  || new URLSearchParams(location.search).get("hidden") === "1";
let isWindowHidden = isPrewarmBoot;
let pollTimer = 0;
let reopenSeq = 0;

const shellEl = document.getElementById("shell");
const btnCloseEl = document.getElementById("btnClose");
const btnLoginEl = document.getElementById("btnOpenLogin");
const btnCalEl = document.getElementById("btnCalibrateAll");
const statusMsgEl = document.getElementById("statusMsg");
const btnHotkeyEl = document.getElementById("btnHotkey");
const bubblePillsEl = document.getElementById("bubblePills");

const glass = window.LiquidGlass.create({
  canvas: document.getElementById("bgCanvas"),
  dragTarget: shellEl,
  enableSpringEar: false,
  autoStart: false,
  getModeInt: () => 0,
  shouldStartDrag: (e) => !e.target.closest(".tab-btn, .mat-btn, .title-text, button, input, select, label, .switch, .slider, .pill-toggle"),
});

function switchSettingsTab(target) {
  if (target === "debug") {
    ensureDebugModuleLoaded();
  }
  document.querySelectorAll("#tabBar .tab-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.tab === target);
  });
  document.querySelectorAll(".tab-panel").forEach((p) => {
    p.classList.toggle("active", p.id === `tab-${target}`);
  });
}

document.querySelectorAll("#tabBar .tab-btn").forEach((btn) => {
  btn.addEventListener("click", () => {
    if (btn.dataset.tab === "sources" && sourcePage) showSourcePage("");
    switchSettingsTab(btn.dataset.tab);
  });
});

let debugTabVisible = false;
let debugModuleLoaded = false;
let debugModulePromise = null;
let titleClickCount = 0;
let titleClickResetTimer = 0;

function ensureDebugModuleLoaded() {
  if (debugModuleLoaded) return Promise.resolve();
  if (debugModulePromise) return debugModulePromise;
  debugModulePromise = new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = "scripts/settings/debug.js";
    script.onload = () => {
      debugModuleLoaded = true;
      resolve();
    };
    script.onerror = (err) => {
      debugModulePromise = null;
      reject(err);
    };
    document.body.appendChild(script);
  });
  return debugModulePromise;
}

function toggleDebugTab() {
  debugTabVisible = !debugTabVisible;
  const tabBar = document.getElementById("tabBar");
  const dbgBtn = document.getElementById("tabBtnDebug");
  if (dbgBtn) dbgBtn.style.display = debugTabVisible ? "inline-flex" : "none";
  if (tabBar) tabBar.classList.toggle("has-debug", debugTabVisible);
  if (debugTabVisible) {
    ensureDebugModuleLoaded();
    switchSettingsTab("debug");
  } else if (dbgBtn?.classList.contains("active")) {
    switchSettingsTab("general");
  }
}

(() => {
  const titleEl = document.getElementById("settingsTitleText");
  if (!titleEl) return;
  let titleDragSuppressed = false;

  titleEl.addEventListener("mousedown", (e) => {
    if (e.button !== 0) return;
    e.preventDefault();
    titleDragSuppressed = false;
    glass?.prepMonitorSnapshot?.();
    const x0 = e.screenX;
    const y0 = e.screenY;
    const onMove = (me) => {
      if (Math.hypot(me.screenX - x0, me.screenY - y0) >= 3) {
        cleanup();
        titleDragSuppressed = true;
        glass?.beginDrag?.();
      }
    };
    const cleanup = () => {
      window.removeEventListener("mousemove", onMove, true);
      window.removeEventListener("mouseup", cleanup, true);
      window.removeEventListener("blur", cleanup, true);
    };
    window.addEventListener("mousemove", onMove, true);
    window.addEventListener("mouseup", cleanup, true);
    window.addEventListener("blur", cleanup, true);
  });

  titleEl.addEventListener("click", (e) => {
    e.stopPropagation();
    if (titleDragSuppressed) {
      titleDragSuppressed = false;
      return;
    }
    titleClickCount += 1;
    if (titleClickResetTimer) clearTimeout(titleClickResetTimer);
    titleClickResetTimer = setTimeout(() => {
      titleClickCount = 0;
      titleClickResetTimer = 0;
    }, 2000);
    if (titleClickCount >= 5) {
      titleClickCount = 0;
      if (titleClickResetTimer) {
        clearTimeout(titleClickResetTimer);
        titleClickResetTimer = 0;
      }
      toggleDebugTab();
    }
  });
})();

function hideSettingsWindow() {
  if (recordingHotkey) {
    recordingHotkey = false;
    btnHotkeyEl.classList.remove("recording");
    btnHotkeyEl.textContent = currentConfig.screenshot_hotkey || "Ctrl+Shift+S";
  }
  if (window.__TAURI__) {
    invoke("hide_popup_window", { label: "settings" }).catch(() => {
      getWin()?.hide().catch(() => {});
    });
  } else {
    getWin()?.hide().catch(() => {});
  }
}

btnCloseEl.addEventListener("click", (e) => {
  e.stopPropagation();
  hideSettingsWindow();
});

// 单个平台只显示自身的错误或正在进行的操作，整批结果保留在刷新记录中。
let sourceAction = null;
window.__TAURI__?.app?.getVersion?.().then((v) => {
  const pill = document.getElementById("updateCurVer");
  if (pill && v) pill.textContent = "v" + String(v).replace(/^v/i, "");
}).catch(() => {});
let settingToastTimer;
function showSettingToast(message, kind) {
  const el = document.getElementById("settingToast");
  el.textContent = message;
  el.dataset.kind = kind;
  el.hidden = false;
  clearTimeout(settingToastTimer);
  settingToastTimer = setTimeout(()=>{el.hidden=true},kind==="err"?5200:3000);
}

function setStatusMsg(msg, kind = "", title = "") {
  sourceAction = msg ? { msg, kind, title } : null;
  renderGoogleStatus();
}

function renderGoogleStatus(error = "") {
  const message = sourceAction?.msg || formatFriendlyChannelError(error);
  const kind = sourceAction?.kind ?? (error ? "err" : "");
  if (statusMsgEl.textContent !== message) statusMsgEl.textContent = message;
  statusMsgEl.className = "status-msg " + kind;
  statusMsgEl.title = sourceAction?.title || error;
}

function isAuthFailureText(rawErr) {
  return /401|403|GetUserQuotaSummary|NEED_LOGIN|需登录|过期/i.test(String(rawErr || ""));
}

function formatFriendlyChannelError(rawErr) {
  const txt = String(rawErr || "").trim();
  if (!txt) return "";
  if (isAuthFailureText(txt)) {
    const parts = [];
    if (/Antigravity|GetUserQuotaSummary|\bagy\b/i.test(txt)) parts.push("Antigravity");
    if (/Gemini(?!\s*Web\s*ok)/i.test(txt) && !/Antigravity/i.test(txt)) parts.push("Gemini Web");
    if (/AI\s*Studio|studio/i.test(txt)) parts.push("AI Studio");
    const who = parts.length > 0 ? parts.join(" / ") : "账号";
    return `${who} 需要重新登录，请点击「登录 / 切换账号」。`;
  }
  return txt;
}

function applySnapshotMessage(snap, fallbackOk = "") {
  const msg = (snap?.message || "").trim();
  const batch = document.getElementById("batchStatus");
  const failed = snap?.status === "need_login" || /失败|错误|超时|未登录|NEED_LOGIN|HTTP\s*[45]|GetUserQuotaSummary/i.test(msg);
  batch.textContent = msg ? formatFriendlyChannelError(msg) : fallbackOk;
  batch.className = "status-msg " + (failed ? "err" : "info");
  if (loginState !== "waiting") sourceAction = null;
  renderPlatforms();
}

function applyBadge(el, state, errText = "") {
  const s = state || "需登录";
  const errStr = String(errText || "").trim();
  const isAuthCached = s === "缓存" && isAuthFailureText(errStr);
  const label = isAuthCached ? "需重登" : s;
  el.innerHTML = "";
  const sp = document.createElement("span");
  sp.textContent = label;
  el.appendChild(sp);
  el.className = "ch-badge";
  if (label === "已直连") el.classList.add("live");
  else if (label === "缓存") el.classList.add("cached");
  else if (label === "登录中..." || label === "校准中...") el.classList.add("active");
  else el.classList.add("warn");
  el.title = errStr ? `${formatFriendlyChannelError(errStr)}\n(${errStr})` : "";
}

function renderCliChannels() {
  const enabled = Boolean(currentConfig.show_codex);
  const label = enabled ? (lastChannels.codex || "待检测") : "未启用";
  const error = enabled ? lastChannels.codex_err : "";
  applyBadge(document.getElementById("chCodex"), label, error);
  document.getElementById("codexHint").textContent = !enabled
    ? "请返回平台列表启用 Codex。"
    : (error || "切换账号后，请点「重新检测并刷新」。");
  document.getElementById("agyCliHint").textContent = currentConfig.prefer_agy_cli
    ? (lastChannels.agy_cli_hint || "下次同步时检测 agy usage --json") : "";
}

function renderChannels() {
  renderCliChannels();
  applyBadge(document.getElementById("chGem"), lastChannels.gemini, lastChannels.gemini_err);
  applyBadge(document.getElementById("chAgy"), lastChannels.agy, lastChannels.agy_err);
  applyBadge(document.getElementById("chStudio"), lastChannels.studio, lastChannels.studio_err);
  renderPlatforms();
}

let wbBillingCache = null;
let wbLoginBusy = false;
let wbLoginState = "";

const WB_LOGIN_STAGE_META = {
  opening: { badge: "同步中", cls: "active", hint: "正在启动 WorkBuddy 登录窗口...", kind: "info" },
  waiting: { badge: "同步中", cls: "active", hint: "请在新打开的窗口完成 WorkBuddy 登录，成功后自动同步余额", kind: "info" },
  navigating: { badge: "同步中", cls: "active", hint: "检测到已登录 WorkBuddy，正在自动前往积分账单页...", kind: "info" },
  capturing: { badge: "同步中", cls: "active", hint: "已进入账单页，正在抓取积分余额与到期批次...", kind: "info" },
  calibrating: { badge: "同步中", cls: "active", hint: "已进入账单页，正在抓取积分余额与到期批次...", kind: "info" },
  verifying: { badge: "同步中", cls: "active", hint: "正在保存并校验 WorkBuddy 登录态...", kind: "info" },
};

function applyWbBadge(text, badgeCls = "") {
  const stEl = document.getElementById("wbAcctStatus");
  if (!stEl) return;
  stEl.innerHTML = "";
  const sp = document.createElement("span");
  sp.textContent = text || "未登录";
  stEl.appendChild(sp);
  stEl.className = badgeCls ? `ch-badge ${badgeCls}` : "ch-badge";
}

function setWbHint(msg, kind = "") {
  const hintEl = document.getElementById("wbAcctHint");
  if (!hintEl) return;
  hintEl.textContent = msg || "登录 WorkBuddy 网页账号后同步积分余额与各批次到期时间";
  hintEl.className = kind ? `status-msg ${kind}` : "status-msg";
}

function fmtWbDate(ts) {
  if (!ts) return "";
  const d = new Date(ts * 1000);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n) => String(n).padStart(2, "0");
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function wbExpireDayText(ts, isReset = false) {
  if (!ts) return "";
  const days = Math.ceil((ts * 1000 - Date.now()) / 86400000);
  if (days < 0) return isReset ? "即将刷新" : "已过期";
  if (days === 0) return isReset ? "今天刷新" : "今天到期";
  return `还剩 ${days} 天`;
}

function renderWbBilling() {
  const stEl = document.getElementById("wbAcctStatus");
  const hintEl = document.getElementById("wbAcctHint");
  const btnLogin = document.getElementById("btnWbLogin");
  const btnRefresh = document.getElementById("btnWbRefresh");
  if (!stEl || !hintEl) return;
  const b = wbBillingCache;
  if (wbLoginBusy) {
    const meta = WB_LOGIN_STAGE_META[wbLoginState] || WB_LOGIN_STAGE_META.waiting;
    applyWbBadge(meta.badge, meta.cls);
    setWbHint(meta.hint, meta.kind);
    if (btnLogin) btnLogin.disabled = true;
    if (btnRefresh) btnRefresh.disabled = true;
    renderPlatforms();
    return;
  }
  if (btnLogin) btnLogin.disabled = false;
  if (btnRefresh) btnRefresh.disabled = false;
  if (wbLoginState === "cancelled") {
    if (b && b.logged_in) {
      applyWbBadge("已直连", "live");
      setWbHint("已取消重新登录", "");
      if (btnLogin) {
        btnLogin.textContent = "重新登录 WorkBuddy";
        btnLogin.classList.remove("primary");
      }
    } else {
      applyWbBadge("未登录", "warn");
      setWbHint("已取消 WorkBuddy 登录", "");
      if (btnLogin) {
        btnLogin.textContent = "登录 WorkBuddy 账号";
        btnLogin.classList.add("primary");
      }
    }
    renderPlatforms();
    return;
  }
  if (!b || (!b.logged_in && !b.updated_at && !b.error)) {
    applyWbBadge("未登录", "warn");
    setWbHint("登录 WorkBuddy 网页账号后同步积分余额与各批次到期时间", "");
    if (btnLogin) {
      btnLogin.textContent = "登录 WorkBuddy 账号";
      btnLogin.classList.add("primary");
    }
    renderPlatforms();
    return;
  }
  if (!b.logged_in) {
    const err = String(b.error || "");
    applyWbBadge(err ? "已失效" : "未登录", "warn");
    setWbHint(err || "请点击「登录 WorkBuddy 账号」重新登录", err ? "err" : "");
    if (btnLogin) {
      btnLogin.textContent = "重新登录 WorkBuddy";
      btnLogin.classList.add("primary");
    }
    renderPlatforms();
    return;
  }
  if (b.error) {
    applyWbBadge("缓存", "cached");
    setWbHint(b.error, "err");
    renderPlatforms();
    return;
  }
  const rem = Number(b.remaining || 0);
  const near = b.nearest_expire_at ? `${fmtWbDate(b.nearest_expire_at)} ${wbExpireDayText(b.nearest_expire_at, Boolean(b.nearest_is_reset))}` : "";
  applyWbBadge("已直连", "live");
  const parts = [`余额 ${rem.toFixed(1)} 积分`];
  if (b.nearest_expire_at) parts.push(`${b.nearest_is_reset ? "最近刷新" : "最近到期"} ${near}`);
  setWbHint(parts.join(" · "), "ok");
  if (btnLogin) {
    btnLogin.textContent = "重新登录 WorkBuddy";
    btnLogin.classList.remove("primary");
  }
  renderPlatforms();
}

async function loadWbBilling() {
  try {
    wbBillingCache = await invoke("get_wb_billing");
  } catch (_) {}
  renderWbBilling();
}

function refreshActionButtons() {
  renderPlatforms();
}

function applyColorSchemeUI(scheme, mat) {
  const sc = ["system", "dark", "light"].includes(scheme) ? scheme : "system";
  const m = mat || currentConfig.window_material || "liquid_glass";
  const isGlass = m === "liquid_glass";
  document.querySelectorAll("#schemeSeg .mat-btn").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.scheme === sc);
  });
  document.getElementById("schemeSeg")?.classList.toggle("disabled", isGlass);
  document.getElementById("schemeHint")?.classList.toggle("show", isGlass);
  glass?.setColorScheme(sc);
}

function applyMaterialUI(mat) {
  const m = ["liquid_glass", "acrylic", "mica", "blur"].includes(mat) ? mat : "liquid_glass";
  document.querySelectorAll("#matSeg .mat-btn").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.mat === m);
  });
  const noteEl = document.getElementById("shotNote");
  if (noteEl) {
    noteEl.textContent = m === "liquid_glass"
      ? "当前为液态玻璃效果，外部截图工具可能无法截取透明画面，请使用上方快捷键一键截屏（主浮窗会自动连带气泡和详情一起截取，详情与设置窗也可单独截取）。"
      : "当前材质（亚克力 / 云母 / 磨砂玻璃）支持直接用 Win+Shift+S、微信、QQ 等外部工具截图，也可使用上方快捷键一键复制到剪贴板。";
  }
  glass?.setNativeBackdrop(m !== "liquid_glass", m);
  applyColorSchemeUI(currentConfig.color_scheme, m);
}

const REFRESH_HINTS = {
  "-1": "本机对话落盘 2.5s 定向同步反重力；前台使用 Gemini / AI Studio 时约 33–45 秒，平稳 2 分钟，离席 5 分钟后降为 10 分钟（全带随机抖动，归来或重置归零自动补刷）",
  "60": "每 1 分钟自动刷新全部已启用来源（自带约 ±6 秒随机抖动，避免机械规律请求）",
  "300": "每 5 分钟自动刷新全部已启用来源（自带约 ±30 秒随机抖动，兼顾时效与稳健）",
  "1200": "每 20 分钟低频刷新全部已启用来源（自带约 ±60 秒随机抖动，极致省流）",
  "0": "关闭自动网络刷新，仅在点击「立即刷新」时拉取；本机 Token 洞察仍实时记录",
};

function normalizeRefreshSecOption(raw) {
  const v = Number(raw);
  if (!Number.isFinite(v) || v < 0) return -1;
  if (v === 0) return 0;
  const choices = [60, 300, 1200];
  let best = choices[0];
  let bestDiff = Math.abs(v - best);
  for (const c of choices) {
    const d = Math.abs(v - c);
    if (d < bestDiff) {
      bestDiff = d;
      best = c;
    }
  }
  return best;
}

const SCHED_POOL_META = {
  gem: { label: "Gemini 网页", family: "W" },
  agy: { label: "Antigravity", family: "L" },
  studio: { label: "AI Studio", family: "W" },
  codex: { label: "Codex", family: "W" },
};
let lastSchedStatus = null;

function updateRefreshHint(secVal) {
  const hintEl = document.getElementById("refreshHint");
  if (!hintEl) return;
  const key = String(normalizeRefreshSecOption(secVal));
  hintEl.textContent = REFRESH_HINTS[key] || REFRESH_HINTS["-1"];
  renderRefreshSchedStatus(lastSchedStatus);
}

function fmtFixedInterval(sec) {
  const n = Number(sec);
  if (n === 60) return "1 分钟";
  if (n === 300) return "5 分钟";
  if (n === 1200) return "20 分钟";
  if (n > 0) return `${Math.max(1, Math.round(n / 60))} 分钟`;
  return "";
}

function fmtSchedClock(ts) {
  const n = Number(ts);
  if (!Number.isFinite(n) || n <= 0) return "";
  const d = new Date(n * 1000);
  const p2 = (x) => String(x).padStart(2, "0");
  return `${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}`;
}

function schedPoolStateText(st, meta, pool) {
  const fixedLabel = fmtFixedInterval(st.refresh_seconds);
  if (meta.family === "L") {
    switch (pool.state) {
      case "manual":
        return "仅手动 · 本机遥测仍实时记录";
      case "fixed":
        return `本地实时同步（新对话约 3–4 秒内）· 兜底每 ${fixedLabel}刷新`;
      case "fg_fast":
        return "本地实时同步（新对话约 3–4 秒内）· Antigravity 网页前台加速约 33–45 秒";
      case "hold":
        return "本地实时同步 · 网页停留保持约 2 分钟兜底";
      case "local_away":
        return "本地实时同步（新对话约 3–4 秒内）· 兜底约 10 分钟";
      default:
        return "本地实时同步（新对话约 3–4 秒内）· 兜底约 2 分钟";
    }
  }
  switch (pool.state) {
    case "manual":
      return "仅手动 · 不自动刷新";
    case "fixed":
      return `固定间隔 · 每 ${fixedLabel}刷新`;
    case "fast":
      return "前台加速中 · 约 33–45 秒刷新";
    case "hold":
      return "前台停留 · 保持约 2 分钟刷新";
    case "sticky":
      return "刚离开前台 · 约 90 秒内继续 33–45 秒刷新";
    case "away":
      return "离席 · 约 10 分钟刷新一次";
    default:
      return "平稳档 · 约 2 分钟刷新一次";
  }
}

function renderRefreshSchedStatus(st) {
  const el = document.getElementById("refreshSchedStatus");
  if (!el) return;
  if (!st || !Array.isArray(st.pools)) {
    el.style.display = "none";
    el.innerHTML = "";
    return;
  }
  const rows = [];
  for (const pool of st.pools) {
    const meta = SCHED_POOL_META[pool && pool.id];
    if (!meta) continue;
    const stateTxt = schedPoolStateText(st, meta, pool);
    if (!stateTxt) continue;
    const clock = fmtSchedClock(pool.last_refresh_ts);
    const lastTxt = clock ? `上次尝试 ${clock}` : "尚未刷新";
    rows.push(
      `<div class="sched-row"><span class="sched-pool">${meta.label}</span><span class="sched-last">${lastTxt}</span><span class="sched-state">${stateTxt}</span></div>`
    );
  }
  if (!rows.length) {
    el.style.display = "none";
    el.innerHTML = "";
    return;
  }
  el.innerHTML = rows.join("");
  el.style.display = "flex";
}

async function pollRefreshSchedStatus() {
  try {
    if (document.hidden) return;
    const st = await invoke("get_refresh_sched_status");
    if (st && typeof st === "object") {
      lastSchedStatus = st;
      renderRefreshSchedStatus(st);
      acceptProgress(st.progress);
    }
  } catch (_) {
    /* 忽略瞬时调用失败 */
  }
}

function startSchedPoll() {
  if (pollTimer) return;
  pollRefreshSchedStatus();
  pollTimer = setInterval(pollRefreshSchedStatus, 2000);
}

function stopSchedPoll() {
  if (pollTimer) {
    clearInterval(pollTimer);
    pollTimer = 0;
  }
}

function syncConfigControls(cfg) {
  if (!cfg) return;
  currentConfig = { ...currentConfig, ...cfg };

  document.getElementById("swAgGem").checked = Boolean(currentConfig.show_ag_gemini);
  document.getElementById("swAgCg").checked = Boolean(currentConfig.show_ag_cg);

  document.getElementById("swAgyCli").checked = Boolean(currentConfig.prefer_agy_cli);
  const agyPathWrap = document.getElementById("agyCliPathWrap");
  if (agyPathWrap) agyPathWrap.hidden = !currentConfig.prefer_agy_cli;
  const agyPathInp = document.getElementById("inpAgyCliPath");
  if (agyPathInp && document.activeElement !== agyPathInp) {
    agyPathInp.value = currentConfig.agy_cli_path || "";
  }
  const codexPathInp = document.getElementById("inpCodexCliPath");
  if (codexPathInp && document.activeElement !== codexPathInp) {
    codexPathInp.value = currentConfig.codex_cli_path || "";
  }
  renderCliChannels();
  const chkGemSync = document.getElementById("chkGeminiSync");
  if (chkGemSync) chkGemSync.checked = Boolean(currentConfig.gemini_sync_enabled);
  const btnGemSyncNow = document.getElementById("btnGemSyncNow");
  if (btnGemSyncNow) btnGemSyncNow.disabled = !currentConfig.gemini_sync_enabled;
  updateGeminiSyncUI(null);
  renderPlatforms();
  const normRefresh = normalizeRefreshSecOption(currentConfig.refresh_seconds ?? -1);
  document.getElementById("selRefreshSec").value = String(normRefresh);
  updateRefreshHint(normRefresh);

  document.getElementById("swAlwaysOnTop").checked = Boolean(currentConfig.always_on_top);
  document.getElementById("swAutoStart").checked = Boolean(currentConfig.auto_start);
  const swAutoUpd = document.getElementById("swAutoCheckUpdate");
  if (swAutoUpd) swAutoUpd.checked = currentConfig.auto_check_update !== false;
  applyMaterialUI(currentConfig.window_material);
  applyColorSchemeUI(currentConfig.color_scheme, currentConfig.window_material);
  const curList = (window.LQCommon?.SUPPORTED_CURRENCIES || [
    { code: "USD", label: "美元 ($)" },
    { code: "CNY", label: "人民币 (¥)" },
    { code: "JPY", label: "日元 (JP¥)" },
  ]);
  const optionsHtml = curList.map((c) => `<option value="${c.code}">${c.label}</option>`).join("");
  const curCode = curList.some((c) => c.code === String(currentConfig.currency || "USD").toUpperCase())
    ? String(currentConfig.currency || "USD").toUpperCase()
    : "USD";
  const curMode = String(currentConfig.currency_mode || "auto").toLowerCase() === "unified" ? "unified" : "auto";
  const srcCur = { ag_gem: "USD", ag_cg: "USD", gem: "USD", wb: "CNY", ...(currentConfig.source_currencies || {}) };
  document.querySelectorAll("#currencyModeSeg .mat-btn").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.curmode === curMode);
  });
  const uniBox = document.getElementById("currencyUnifiedBox");
  const autoBox = document.getElementById("currencyAutoBox");
  if (uniBox) uniBox.style.display = curMode === "unified" ? "" : "none";
  if (autoBox) autoBox.style.display = curMode === "auto" ? "flex" : "none";
  const selGlobal = document.getElementById("selGlobalCurrency");
  if (selGlobal) {
    if (!selGlobal.innerHTML) selGlobal.innerHTML = optionsHtml;
    selGlobal.value = curCode;
  }
  document.querySelectorAll("[data-srccur-sel]").forEach((sel) => {
    if (!sel.innerHTML) sel.innerHTML = optionsHtml;
    const key = sel.dataset.srccurSel;
    sel.value = String(srcCur[key] || "USD").toUpperCase();
  });
  const bEnabled = Boolean(currentConfig.bubble_enabled);
  document.getElementById("swBubbleEnabled").checked = bEnabled;
  bubblePillsEl.classList.toggle("disabled", !bEnabled);
  document.getElementById("swBubbleChange").checked = Boolean(currentConfig.bubble_on_change);
  document.getElementById("swBubbleWarn").checked = Boolean(currentConfig.bubble_on_warn);
  document.getElementById("swBubbleCountdown").checked = Boolean(currentConfig.bubble_on_countdown);
  document.getElementById("swBubbleReset").checked = Boolean(currentConfig.bubble_on_reset);
  document.getElementById("swBubbleIdle").checked = Boolean(currentConfig.bubble_on_idle);

  const hk = (currentConfig.screenshot_hotkey || "Ctrl+Shift+S").trim() || "Ctrl+Shift+S";
  if (!recordingHotkey) {
    btnHotkeyEl.textContent = hk;
  }
}

async function persistConfigPatch(patch) {
  currentConfig = { ...currentConfig, ...patch };
  try {
    const saved = await invoke("save_config", { newConfig: currentConfig });
    if (saved) syncConfigControls(saved);
  } catch (err) {
    sourceEl("sourceNotice").textContent = String(err || "保存配置失败");
    try { syncConfigControls(await invoke("get_config")); } catch (_) {}
  }
}

// 平台开关与详情中的独立选项
initPlatforms();
document.getElementById("swAgyCli").addEventListener("change", (e) => {
  const wrap = document.getElementById("agyCliPathWrap");
  if (wrap) wrap.hidden = !e.target.checked;
  persistConfigPatch({ prefer_agy_cli: e.target.checked });
});
function bindCliPathInput(id, field) {
  const inp = document.getElementById(id);
  if (!inp) return;
  const commit = () => {
    const next = inp.value.trim();
    if (next !== (currentConfig[field] || "")) {
      persistConfigPatch({ [field]: next });
    }
  };
  inp.addEventListener("change", commit);
  inp.addEventListener("blur", commit);
  inp.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      inp.blur();
    }
  });
}
bindCliPathInput("inpAgyCliPath", "agy_cli_path");
bindCliPathInput("inpCodexCliPath", "codex_cli_path");
document.getElementById("swAgGem").addEventListener("change", (e) => persistConfigPatch({ show_ag_gemini: e.target.checked }));
document.getElementById("swAgCg").addEventListener("change", (e) => persistConfigPatch({ show_ag_cg: e.target.checked }));
let lastGemSyncInfo = null;
let gemSyncToggleTimer = 0;

function updateGeminiSyncUI(syncInfo) {
  if (syncInfo && typeof syncInfo === "object") lastGemSyncInfo = syncInfo;
  const info = syncInfo || lastGemSyncInfo;
  const statusEl = document.getElementById("gemSyncStatus");
  const btnEl = document.getElementById("btnGemSyncNow");
  const enabled = Boolean(currentConfig.gemini_sync_enabled);
  const stage = syncProgress.active.gem_sync;
  if (btnEl) btnEl.disabled = !enabled || Boolean(stage || info?.syncing);
  if (!statusEl) return;
  if (!enabled) {
    statusEl.textContent = "未开启";
    return;
  }
  const nowSec = Date.now() / 1000;
  if (stage || info?.syncing) {
    statusEl.textContent = stage || "同步中…";
  } else if (Number(info?.backoff_until_ts || 0) > nowSec) {
    statusEl.textContent = "风控退避中";
  } else if (info) {
    statusEl.textContent = `近 30 天 · 已同步 ${Number(info.synced_conversations || 0)} 个会话 · ${Number(info.total_turns || 0)} 轮`;
  } else {
    statusEl.textContent = "等待同步";
  }
}

document.getElementById("chkGeminiSync")?.addEventListener("change", (e) => {
  const next = Boolean(e.target.checked);
  currentConfig.gemini_sync_enabled = next;
  updateGeminiSyncUI(lastGemSyncInfo);
  clearTimeout(gemSyncToggleTimer);
  gemSyncToggleTimer = setTimeout(() => {
    persistConfigPatch({ gemini_sync_enabled: next });
  }, 300);
});
document.getElementById("btnGemSyncNow")?.addEventListener("click", async (e) => {
  e.preventDefault();
  e.stopPropagation();
  const statusEl = document.getElementById("gemSyncStatus");
  if (statusEl) statusEl.textContent = "同步中...";
  try {
    const ok = await invoke("trigger_gemini_sync_now");
    if (!ok) updateGeminiSyncUI(lastGemSyncInfo);
  } catch (err) {
    updateGeminiSyncUI(lastGemSyncInfo);
    setStatusMsg(typeof err === "string" ? err : (err?.message || "触发同步失败"), "err");
  }
});

// 绑定周期下拉框
document.getElementById("selRefreshSec").addEventListener("change", (e) => {
  const val = Number(e.target.value);
  updateRefreshHint(val);
  persistConfigPatch({ refresh_seconds: val });
});

// 绑定桌面与提醒开关
document.getElementById("swAlwaysOnTop").addEventListener("change", (e) => {
  persistConfigPatch({ always_on_top: e.target.checked });
});
document.getElementById("swAutoStart").addEventListener("change", (e) => {
  persistConfigPatch({ auto_start: e.target.checked });
});
document.getElementById("swAutoCheckUpdate")?.addEventListener("change", (e) => {
  persistConfigPatch({ auto_check_update: e.target.checked });
});
document.querySelectorAll("#matSeg .mat-btn").forEach((btn) => {
  btn.addEventListener("click", () => {
    const mat = btn.dataset.mat || "liquid_glass";
    if (mat === currentConfig.window_material) return;
    applyMaterialUI(mat);
    persistConfigPatch({ window_material: mat });
  });
});
document.querySelectorAll("#schemeSeg .mat-btn").forEach((btn) => {
  btn.addEventListener("click", () => {
    const sc = btn.dataset.scheme || "system";
    if (sc === (currentConfig.color_scheme || "system")) return;
    applyColorSchemeUI(sc, currentConfig.window_material);
    persistConfigPatch({ color_scheme: sc });
  });
});
document.querySelectorAll("#currencyModeSeg .mat-btn").forEach((btn) => {
  btn.addEventListener("click", () => {
    const mode = btn.dataset.curmode === "unified" ? "unified" : "auto";
    if (mode === (currentConfig.currency_mode || "auto")) return;
    currentConfig.currency_mode = mode;
    syncConfigControls(currentConfig);
    persistConfigPatch({ currency_mode: mode });
  });
});
document.getElementById("selGlobalCurrency")?.addEventListener("change", (e) => {
  const cur = e.target.value || "USD";
  if (cur === (currentConfig.currency || "USD")) return;
  persistConfigPatch({ currency: cur });
});
document.querySelectorAll("[data-srccur-sel]").forEach((sel) => {
  sel.addEventListener("change", (e) => {
    const key = sel.dataset.srccurSel;
    const val = e.target.value || "USD";
    const nextSrc = { ag_gem: "USD", ag_cg: "USD", gem: "USD", wb: "CNY", ...(currentConfig.source_currencies || {}) };
    if (key === "ag_gem") {
      nextSrc.ag_gem = val;
      nextSrc.ag_cg = val;
      nextSrc.gem = val;
    } else {
      nextSrc[key] = val;
    }
    currentConfig.source_currencies = nextSrc;
    persistConfigPatch({ source_currencies: nextSrc });
  });
});
document.getElementById("swBubbleEnabled").addEventListener("change", (e) => {
  bubblePillsEl.classList.toggle("disabled", !e.target.checked);
  persistConfigPatch({ bubble_enabled: e.target.checked });
});
document.getElementById("swBubbleChange").addEventListener("change", (e) => persistConfigPatch({ bubble_on_change: e.target.checked }));
document.getElementById("swBubbleWarn").addEventListener("change", (e) => persistConfigPatch({ bubble_on_warn: e.target.checked }));
document.getElementById("swBubbleCountdown").addEventListener("change", (e) => persistConfigPatch({ bubble_on_countdown: e.target.checked }));
document.getElementById("swBubbleReset").addEventListener("change", (e) => persistConfigPatch({ bubble_on_reset: e.target.checked }));
document.getElementById("swBubbleIdle").addEventListener("change", (e) => persistConfigPatch({ bubble_on_idle: e.target.checked }));

document.getElementById("btnTestBubble").addEventListener("click", async () => {
  if (!window.__TAURI__) return;
  try {
    await invoke("test_bubble_cycle");
  } catch (err) {
    showSettingToast(typeof err === "string" ? err : (err?.message || "测试气泡触发失败"), "err");
  }
});

document.getElementById("btnEditBubbles").addEventListener("click", async () => {
  if (!window.__TAURI__) return;
  try {
    await invoke("open_bubbles_file");
    showSettingToast("已打开语录文件 bubbles.json，保存即自动热重载", "info");
  } catch (err) {
    showSettingToast(typeof err === "string" ? err : (err?.message || "打开语录文件失败"), "err");
  }
});

// 登录与校准按钮
document.getElementById("btnWbLogin")?.addEventListener("click", async () => {
  try {
    wbLoginBusy = true;
    wbLoginState = "opening";
    renderWbBilling();
    await invoke("open_wb_login");
  } catch (err) {
    wbLoginBusy = false;
    wbLoginState = "error";
    renderWbBilling();
    setWbHint(String(err || "启动登录窗口失败"), "err");
  }
});

btnLoginEl.addEventListener("click", async () => {
  if (!window.__TAURI__) return;
  try {
    const msg = await invoke("open_login_browser");
    loginState = "waiting";
    renderChannels();
    refreshActionButtons();
    setStatusMsg(msg || "请在打开的浏览器完成登录，登完后将自动原地同步并收窗", "info");
  } catch (err) {
    setStatusMsg(typeof err === "string" ? err : (err?.message || "打开登录浏览器失败"), "err");
  }
});

btnCalEl.addEventListener("click", async () => {
  if (!window.__TAURI__ || isSyncing) return;
  isSyncing = true;
  refreshActionButtons();
  setStatusMsg("正在从网页同步已启用的 Google 服务…", "info");
  try {
    const snap = await invoke("calibrate_all");
    lastSnap = snap || lastSnap;
    if (snap?.channels) {
      lastChannels = snap.channels;
      renderChannels();
    }
    applySnapshotMessage(snap, "网页同步完成");
  } catch (err) {
    setStatusMsg(typeof err === "string" ? err : (err?.message || "网页同步失败"), "err");
  } finally {
    isSyncing = false;
    refreshActionButtons();
  }
});

// 快捷键录制与设置窗内截图触发
function formatKeyEventCombo(e) {
  const rawKey = e.key;
  if (!rawKey || ["Control", "Shift", "Alt", "Meta"].includes(rawKey)) return null;
  let keyName = rawKey.length === 1 ? rawKey.toUpperCase() : rawKey;
  if (rawKey === " ") keyName = "Space";
  else if (/^f\d{1,2}$/i.test(rawKey)) keyName = rawKey.toUpperCase();
  const isFnKey = /^F\d{1,2}$/.test(keyName);
  const mods = [];
  if (e.ctrlKey) mods.push("Ctrl");
  if (e.altKey) mods.push("Alt");
  if (e.shiftKey) mods.push("Shift");
  if (e.metaKey) mods.push("Meta");
  if (!isFnKey && mods.length === 0) return null;
  return [...mods, keyName].join("+");
}

btnHotkeyEl.addEventListener("click", () => {
  recordingHotkey = !recordingHotkey;
  if (recordingHotkey) {
    btnHotkeyEl.classList.add("recording");
    btnHotkeyEl.textContent = "按下组合键...";
  } else {
    btnHotkeyEl.classList.remove("recording");
    btnHotkeyEl.textContent = currentConfig.screenshot_hotkey || "Ctrl+Shift+S";
  }
});

window.addEventListener("keydown", (e) => {
  if (e.ctrlKey && e.shiftKey && e.altKey && (e.key.toLowerCase() === "d" || e.code === "KeyD")) {
    e.preventDefault();
    e.stopPropagation();
    e.stopImmediatePropagation();
    toggleDebugTab();
    return;
  }
  if (recordingHotkey) {
    e.preventDefault();
    e.stopPropagation();
    e.stopImmediatePropagation();
    if (e.key === "Escape") {
      recordingHotkey = false;
      btnHotkeyEl.classList.remove("recording");
      btnHotkeyEl.textContent = currentConfig.screenshot_hotkey || "Ctrl+Shift+S";
      return;
    }
    const combo = formatKeyEventCombo(e);
    if (combo) {
      recordingHotkey = false;
      btnHotkeyEl.classList.remove("recording");
      btnHotkeyEl.textContent = combo;
      persistConfigPatch({ screenshot_hotkey: combo });
      showSettingToast(`截图快捷键已更新为 ${combo}`, "ok");
    }
    return;
  }
  if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    e.stopImmediatePropagation();
    hideSettingsWindow();
  }
});

bindScreenshotHotkey({
  getHotkey: () => currentConfig.screenshot_hotkey || "Ctrl+Shift+S",
  isRecording: () => recordingHotkey,
  glass,
  onCaptured: () => showSettingToast("设置窗口画面已复制到剪贴板", "ok"),
  onError: (err) => showSettingToast(typeof err === "string" ? err : "截图失败", "err"),
});

// 事件订阅
bindThemeSync({
  onConfig: (cfg) => {
    if (cfg) syncConfigControls(cfg);
  },
  onMaterial: (mat) => {
    currentConfig.window_material = mat;
    applyMaterialUI(mat);
  },
  onTheme: (detail) => {
    if (typeof dbgGlassProfileManual !== "undefined" && dbgGlassProfileManual) return;
    if (typeof dbgGlassEditMode !== "undefined") {
      const nextMode = detail?.lgLight ? "light" : "dark";
      if (nextMode !== dbgGlassEditMode) {
        dbgGlassEditMode = nextMode;
        writeGlassSliders(dbgGlassState[dbgGlassEditMode]);
      }
    }
  },
});

if (window.__TAURI__) {
  listen("sync-progress", e => acceptProgress(e.payload));
  listen("debug-mock-cleared", () => {
    if (typeof updateDbgBanner === "function") updateDbgBanner(false);
  });

  listen("quota-syncing", () => {
    isSyncing = true;
    refreshActionButtons();
  });

  listen("refresh-status", (e) => {
    const st = e.payload;
    if (st === "checking" && !loginState) {
      isSyncing = true;
      refreshActionButtons();
      setStatusMsg("");
    } else if (st === "done" && !loginState) {
      isSyncing = false;
      refreshActionButtons();
    }
  });

  listen("calibrate-progress", (e) => {
    const msg = typeof e.payload === "string" ? e.payload.trim() : "";
    if (msg && loginState === "calibrating") {
      setStatusMsg(msg, "info");
    }
  });

  listen("quota-updated", (e) => {
    isSyncing = false;
    const snap = e.payload;
    if (!isWindowHidden) pollRefreshSchedStatus();
    lastSnap = snap || lastSnap;
    if (snap?.channels) {
      lastChannels = snap.channels;
      renderChannels();
    }
    refreshActionButtons();
    if (loginState === "calibrating") {
      applySnapshotMessage(snap, "自动定标与同步完成");
    } else if (!loginState) {
      applySnapshotMessage(snap);
    }
  });

  listen("wb-billing-updated", (e) => {
    wbBillingCache = e.payload || null;
    wbLoginBusy = false;
    wbLoginState = "";
    renderWbBilling();
  });
  listen("gemini-sync-updated", (e) => {
    if (e.payload) updateGeminiSyncUI(e.payload);
  });
  invoke("get_gemini_sync_summary").then((s) => updateGeminiSyncUI(s)).catch(() => {});
  listen("wb-login-status", (e) => {
    const st = String(e.payload || "");
    if (st === "opening" || st === "waiting" || st === "navigating" || st === "capturing" || st === "calibrating" || st === "verifying") {
      wbLoginBusy = true;
      wbLoginState = st;
      renderWbBilling();
    } else if (st === "cancelled") {
      wbLoginBusy = false;
      wbLoginState = "cancelled";
      renderWbBilling();
    } else if (st === "error") {
      wbLoginBusy = false;
      wbLoginState = "error";
      renderWbBilling();
      if (!wbBillingCache?.error) {
        setWbHint("WorkBuddy 登录或抓取失败，请重试", "err");
      }
    } else {
      wbLoginBusy = false;
      wbLoginState = "";
      renderWbBilling();
    }
  });
  listen("login-status", (e) => {
    const st = e.payload;
    if (st === "opening") {
      loginState = "waiting";
      setStatusMsg("正在启动 Google 登录浏览器...", "info");
    } else if (st === "waiting") {
      loginState = "waiting";
      setStatusMsg("请在打开的浏览器完成登录，登完后将自动原地同步并收窗", "info");
    } else if (st === "calibrating") {
      loginState = "calibrating";
      isSyncing = true;
      setStatusMsg("检测到登录完成，正在自动定标与刷新...", "info");
    } else if (st === "cancelled") {
      loginState = "";
      isSyncing = false;
      setStatusMsg("已取消 Google 账号登录");
    } else if (st === "error") {
      loginState = "";
      isSyncing = false;
      setStatusMsg("启动 Google 登录浏览器失败，请重试", "err");
    } else if (st === "done") {
      loginState = "";
      isSyncing = false;
      applySnapshotMessage(lastSnap, "登录同步已完成");
    }
    renderChannels();
    refreshActionButtons();
  });

  async function reloadSettingsState() {
    const initCfg = invoke("get_config").then(syncConfigControls).catch(() => {});
    const initWb = loadWbBilling();
    const initSnap = invoke("get_quota_snapshot")
      .then((snap) => {
        lastSnap = snap || lastSnap;
        if (snap?.channels) {
          lastChannels = snap.channels;
          renderChannels();
        }
        if (snap?.status === "syncing") {
          isSyncing = true;
          refreshActionButtons();
          setStatusMsg("");
        } else {
          applySnapshotMessage(snap);
        }
      })
      .catch(() => {});
    const initGlassDbg = typeof applyDualGlassState === "function"
      ? invoke("get_debug_glass_tuning")
          ?.then((t) => {
            if (t && typeof applyDualGlassState === "function") applyDualGlassState(t);
          })
          .catch(() => {})
      : null;
    await Promise.race([
      Promise.allSettled([initCfg, initSnap, initWb, initGlassDbg].filter(Boolean)),
      new Promise((r) => setTimeout(r, 1200)),
    ]);
  }

  listenWin("window-hidden", () => {
    isWindowHidden = true;
    reopenSeq++;
    stopSchedPoll();
    glass?.pause();
    if (recordingHotkey) {
      recordingHotkey = false;
      btnHotkeyEl.classList.remove("recording");
      btnHotkeyEl.textContent = currentConfig.screenshot_hotkey || "Ctrl+Shift+S";
    }
  });

  listenWin("window-reopen", async () => {
    const seq = ++reopenSeq;
    isWindowHidden = false;
    await reloadSettingsState();
    if (isWindowHidden || seq !== reopenSeq) return;
    startSchedPoll();
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    if (isWindowHidden || seq !== reopenSeq) return;
    try {
      await glass?.resume();
    } catch (_) {}
    if (isWindowHidden || seq !== reopenSeq) return;
    invoke("reveal_settings_window", { height: 468 }).catch(() => {
      getWin()?.show().catch(() => {});
    });
  });

  (async () => {
    await reloadSettingsState();
    if (isWindowHidden) {
      stopSchedPoll();
      glass?.pause();
      return;
    }
    startSchedPoll();
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    if (isWindowHidden) {
      stopSchedPoll();
      glass?.pause();
      return;
    }
    try {
      await glass?.resume();
    } catch (_) {}
    if (isWindowHidden) {
      stopSchedPoll();
      glass?.pause();
      return;
    }
    invoke("reveal_settings_window", { height: 468 }).catch(() => {});
    checkPendingFocusUpdate();
  })();
}

// E5: 设置页「版本与更新」交互控制
let latestUpdateStatus = null;
let updateDownloading = false;

function focusUpdateCard() {
  const tabBtn = document.querySelector('[data-tab="general"]');
  if (tabBtn) tabBtn.click();
  const card = document.getElementById("updateCard");
  if (!card) return;
  card.scrollIntoView({ behavior: "smooth", block: "center" });
  card.classList.add("is-highlighted");
  setTimeout(() => card.classList.remove("is-highlighted"), 1200);
}

function checkPendingFocusUpdate() {
  if (!window.__TAURI__) return;
  invoke("take_settings_focus_update").then((should) => {
    if (should) focusUpdateCard();
  }).catch(() => {});
}

function fmtBytesMB(bytes) {
  const n = Number(bytes || 0);
  if (!Number.isFinite(n) || n <= 0) return "0 MB";
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

let updateConfirmOpen = false;
let updateActionError = "";

function formatShortUpdateError(raw) {
  const s = String(raw || "").trim();
  if (!s) return "更新失败，请重试";
  if (/已取消下载/.test(s)) return "";
  if (/timed out|超时/i.test(s)) return "下载超时，请重试";
  if (/下载校验文件失败|下载安装包失败|下载中断|error sending|connect|dns|network|tls|ssl|reset|unreachable|refused|eof/i.test(s)) {
    return "网络连接失败";
  }
  if (/校验不匹配|未解析到有效|非有效 Windows 可执行文件|缺少配套/.test(s)) return "安装包校验失败";
  if (/权限|写入|只读/i.test(s)) return "目录无写入权限";
  if (/白名单/.test(s)) return "下载地址校验未通过";
  return s.length > 18 ? `${s.slice(0, 17)}…` : s;
}

function syncUpdateSubpanels(status) {
  const actionsEl = document.getElementById("updateActions");
  const confirmBox = document.getElementById("updateConfirmBox");
  const progBox = document.getElementById("updateProgressBox");
  const hasUpdate = Boolean(status && status.has_update && status.latest_version);

  if (!hasUpdate) {
    updateConfirmOpen = false;
    if (actionsEl) actionsEl.hidden = true;
    if (confirmBox) confirmBox.hidden = true;
    if (progBox && !updateDownloading) progBox.hidden = true;
    return;
  }
  if (updateDownloading) {
    updateConfirmOpen = false;
    if (actionsEl) actionsEl.hidden = true;
    if (confirmBox) confirmBox.hidden = true;
    if (progBox) progBox.hidden = false;
    return;
  }
  if (updateConfirmOpen) {
    if (actionsEl) actionsEl.hidden = true;
    if (confirmBox) confirmBox.hidden = false;
    if (progBox) progBox.hidden = true;
    return;
  }
  if (actionsEl) actionsEl.hidden = false;
  if (confirmBox) confirmBox.hidden = true;
  if (progBox) progBox.hidden = true;
}

function renderUpdateUI(status) {
  latestUpdateStatus = status || null;
  const verPill = document.getElementById("updateCurVer");
  const statusEl = document.getElementById("updateStatusText");
  const detailsEl = document.getElementById("updateDetails");
  const newBadgeEl = document.getElementById("updateNewBadge");
  const releaseBtn = document.getElementById("btnOpenReleasePage");
  const pubEl = document.getElementById("updatePublishedAt");
  const warnEl = document.getElementById("updateWarnText");
  const startBtn = document.getElementById("btnStartUpdate");
  const snoozeBtn = document.getElementById("btnSnoozeUpdate");
  const ignoreBtn = document.getElementById("btnIgnoreUpdate");

  if (!status || !statusEl) return;
  const cur = String(status.current_version || "").replace(/^v/i, "");
  const latest = status.latest_version ? String(status.latest_version).replace(/^v/i, "") : "";
  if (verPill && cur) verPill.textContent = `v${cur}`;

  statusEl.classList.remove("is-err");
  statusEl.title = "";

  if (status.has_update && latest) {
    statusEl.textContent = status.ignored
      ? `已忽略 v${latest}`
      : status.snoozed
        ? `稍后提醒 v${latest}`
        : `发现 v${latest}`;
    if (detailsEl) detailsEl.hidden = false;
    if (newBadgeEl) newBadgeEl.textContent = `新版本 v${latest}`;
    if (releaseBtn) releaseBtn.title = `在 GitHub 查看 v${latest} 更新说明`;
    if (pubEl) {
      const errRaw = updateActionError || status.error || "";
      if (errRaw) {
        pubEl.textContent = formatShortUpdateError(errRaw);
        pubEl.title = errRaw;
        pubEl.classList.add("is-err");
      } else {
        pubEl.textContent = "";
        pubEl.title = "";
        pubEl.classList.remove("is-err");
      }
    }
    if (warnEl) {
      warnEl.hidden = Boolean(status.can_auto_update);
      warnEl.textContent = status.can_auto_update ? "" : (status.cannot_update_reason || "请点击上方版本链接前往发布页下载");
    }
    if (startBtn) {
      startBtn.hidden = !status.can_auto_update;
      startBtn.textContent = "立即更新";
      startBtn.title = `下载并更新至 v${latest}`;
    }
    if (snoozeBtn) {
      snoozeBtn.hidden = status.snoozed || status.ignored;
      snoozeBtn.title = "仅本次运行隐藏提醒，下次启动后再提醒";
    }
    if (ignoreBtn) {
      ignoreBtn.hidden = false;
      ignoreBtn.textContent = status.ignored ? "取消忽略" : "忽略此版本";
      ignoreBtn.title = status.ignored
        ? `恢复 v${latest} 的更新提醒`
        : `不再提醒 v${latest}，直到发布更新版本`;
    }
  } else {
    if (detailsEl) detailsEl.hidden = true;
    if (status.error) {
      statusEl.textContent = "检查失败";
      statusEl.title = status.error;
      statusEl.classList.add("is-err");
    } else if (status.checked_at > 0) {
      statusEl.textContent = "已是最新";
    } else if (status.post_updated) {
      statusEl.textContent = "已更新";
    } else {
      statusEl.textContent = "";
    }
  }
  syncUpdateSubpanels(status);
}

document.getElementById("btnCheckUpdate")?.addEventListener("click", async () => {
  if (!window.__TAURI__) return;
  updateActionError = "";
  const btn = document.getElementById("btnCheckUpdate");
  const statusEl = document.getElementById("updateStatusText");
  if (btn) btn.disabled = true;
  if (statusEl) {
    statusEl.classList.remove("is-err");
    statusEl.title = "";
    statusEl.textContent = "检查中…";
  }
  try {
    const res = await invoke("check_update", { manual: true });
    renderUpdateUI(res);
  } catch (e) {
    if (statusEl) {
      statusEl.textContent = "检查失败";
      statusEl.title = String(e || "");
      statusEl.classList.add("is-err");
    }
  } finally {
    if (btn) btn.disabled = false;
  }
});

document.getElementById("btnStartUpdate")?.addEventListener("click", () => {
  updateActionError = "";
  updateConfirmOpen = true;
  syncUpdateSubpanels(latestUpdateStatus);
});

document.getElementById("btnCancelConfirmUpdate")?.addEventListener("click", () => {
  updateConfirmOpen = false;
  syncUpdateSubpanels(latestUpdateStatus);
});

document.getElementById("btnConfirmUpdate")?.addEventListener("click", async () => {
  if (!window.__TAURI__ || updateDownloading) return;
  updateDownloading = true;
  updateConfirmOpen = false;
  updateActionError = "";
  const fill = document.getElementById("updateProgFill");
  const txt = document.getElementById("updateProgText");
  if (fill) fill.style.width = "0%";
  if (txt) txt.textContent = "正在准备下载…";
  syncUpdateSubpanels(latestUpdateStatus);
  try {
    await invoke("download_and_apply_update");
  } catch (err) {
    updateDownloading = false;
    const raw = String(err || "更新失败");
    if (!/已取消下载/.test(raw)) {
      updateActionError = raw;
    }
    renderUpdateUI(latestUpdateStatus);
  }
});

document.getElementById("btnCancelDownload")?.addEventListener("click", () => {
  if (window.__TAURI__) invoke("cancel_update_download").catch(() => {});
});

document.getElementById("btnSnoozeUpdate")?.addEventListener("click", async () => {
  const ver = latestUpdateStatus?.latest_version;
  if (!window.__TAURI__ || !ver) return;
  const res = await invoke("snooze_update_version", { version: ver }).catch(() => null);
  if (res) renderUpdateUI(res);
});

document.getElementById("btnIgnoreUpdate")?.addEventListener("click", async () => {
  const ver = latestUpdateStatus?.latest_version;
  if (!window.__TAURI__ || !ver) return;
  const target = latestUpdateStatus?.ignored ? "" : ver;
  const res = await invoke("ignore_update_version", { version: target }).catch(() => null);
  if (res) renderUpdateUI(res);
});

document.getElementById("btnOpenRepoPage")?.addEventListener("click", () => {
  if (window.__TAURI__) {
    invoke("open_external_url", { url: "https://github.com/xx523853176/LiquidQuota" }).catch(() => {});
  }
});

document.getElementById("btnOpenReleasePage")?.addEventListener("click", () => {
  const url = latestUpdateStatus?.release_url || "https://github.com/xx523853176/LiquidQuota/releases/latest";
  if (window.__TAURI__) {
    invoke("open_external_url", { url }).catch(() => {});
  }
});

if (window.__TAURI__) {
  listen("update-status-changed", (e) => renderUpdateUI(e.payload));
  listen("update-progress", (e) => {
    const p = e.payload || {};
    const fill = document.getElementById("updateProgFill");
    const txt = document.getElementById("updateProgText");
    const progBox = document.getElementById("updateProgressBox");
    if (progBox) progBox.hidden = false;
    if (fill) fill.style.width = `${Math.max(0, Math.min(100, Number(p.percent || 0)))}%`;
    if (txt) {
      const sizeStr = p.total > 0 ? ` (${fmtBytesMB(p.downloaded)} / ${fmtBytesMB(p.total)})` : "";
      txt.textContent = `${p.message || "正在更新…"}${sizeStr}`;
    }
  });
  listenWin("settings-focus-update", () => focusUpdateCard());
  invoke("get_update_status").then(renderUpdateUI).catch(() => {});
  checkPendingFocusUpdate();
}
