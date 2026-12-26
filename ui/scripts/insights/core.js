const {
  invoke,
  getWin,
  listen,
  listenWin,
  bindScreenshotHotkey,
  bindThemeSync,
  isLightTheme,
  getModelColor,
  resolveCurrencyForPool,
  setCurrencyState,
  getCurrencyState,
  currencySymbol,
  convertUsd,
  cnyToUsd,
  formatMoney,
  classifyModelVendor,
  VENDOR_ORDER,
} = window.LQCommon;

const isPrewarmBoot = new URLSearchParams(location.search).has("prewarm")
  || new URLSearchParams(location.search).get("hidden") === "1";
let isWindowHidden = isPrewarmBoot;
let reopenSeq = 0;
let refreshPollTimer = 0;
let liveSecsTimer = 0;

const shellEl = document.getElementById("shell");
const glass = window.LiquidGlass.create({
  canvas: document.getElementById("bgCanvas"),
  dragTarget: shellEl,
  enableSpringEar: false,
  autoStart: false,
  tintRange: [0.16, 0.46],
  getModeInt: () => 0,
  shouldStartDrag: (e) => !e.target.closest("button, input, select, label, a, .scroll-y, .task-card, .pool-card, .inst-card, .task-group-hdr, .modal-card, .cap-chart-svg-wrap, .chart-wrap, .chart-tooltip"),
});

let screenshotHotkey = "Ctrl+Shift+S";
let currentMaterial = "liquid_glass";

let activePool = "all";
let activeWin = "5h";
let activeGran = "auto";
let activeTab = "flow";
let flowPoolHighlight = "all";
let selectedSessionId = "";
let focusedSessionId = "";
let selectedInstanceId = "";
const collapsedGroups = new Set();
let hideTitles = false;
let modelVendorFilter = "all";
let modelFilterText = "";
let hideLowModels = false;
let capSpanDays = 30;
let capVisible = {};
let wbRateVisible = {};
let wbShowNominalRef = true;
let capAllViewMode = "ag";
let estFocusPool = "ag_gem";
let wbBatchesDrawerOpen = false;
let rateVendorFilter = "all";
let rateFilterText = "";
let rateModalSubTab = "api";
let rateFxBaseCur = "USD";
let wbHistorySubTab = "mult";
let latestConfig = null;
let flowFiberRaf = 0;
let refreshDebounceTimer = 0;
const tabScrollCache = { flow_task: 0, flow_dc: 0, models: 0, estimate: 0, history: 0 };
const COMPOSITE_FORMULA_TEXT = "测算基准（缓存命中率 95% · 输出占比 1%）：每 1M Token 综合消耗 = 99% × (5% × 未命中 + 95% × 缓存命中) + 1% × 输出（未命中 = 全新计费输入，缓存命中 = 复用历史上下文，输出 = 模型生成回复）";

function saveMountedScrollPositions() {
  const taskEl = document.getElementById("taskScroll");
  if (taskEl) tabScrollCache.flow_task = taskEl.scrollTop || 0;
  const dcEl = document.getElementById("dcNodes");
  if (dcEl) tabScrollCache.flow_dc = dcEl.scrollTop || 0;
  const modBox = document.querySelector("#bottomBody .table-box.scroll-y");
  if (modBox) tabScrollCache.models = modBox.scrollTop || 0;
  const estTable = document.querySelector("#bottomBody .est-sec .table-box.scroll-y");
  if (estTable) tabScrollCache.estimate = estTable.scrollTop || 0;
  const histBox = document.querySelector("#bottomBody .cap-wrap.scroll-y");
  if (histBox) tabScrollCache.history = histBox.scrollTop || 0;
}

function restoreTabScroll(tabKey) {
  if (tabKey === "flow") {
    const taskEl = document.getElementById("taskScroll");
    if (taskEl && tabScrollCache.flow_task > 0) taskEl.scrollTop = tabScrollCache.flow_task;
    const dcEl = document.getElementById("dcNodes");
    if (dcEl && tabScrollCache.flow_dc > 0) dcEl.scrollTop = tabScrollCache.flow_dc;
  } else if (tabKey === "models") {
    const modBox = document.querySelector("#bottomBody .table-box.scroll-y");
    if (modBox && tabScrollCache.models > 0) modBox.scrollTop = tabScrollCache.models;
  } else if (tabKey === "estimate") {
    const estTable = document.querySelector("#bottomBody .est-sec .table-box.scroll-y");
    if (estTable && tabScrollCache.estimate > 0) estTable.scrollTop = tabScrollCache.estimate;
  } else if (tabKey === "history") {
    const histBox = document.querySelector("#bottomBody .cap-wrap.scroll-y");
    if (histBox && tabScrollCache.history > 0) histBox.scrollTop = tabScrollCache.history;
  }
  updateBackTopButton();
}

function getVisibleScrollContainers() {
  const root = document.getElementById("bottomBody");
  if (!root) return [];
  return Array.from(root.querySelectorAll(".scroll-y"));
}

function updateBackTopButton() {
  const btn = document.getElementById("btnBackTop");
  if (!btn) return;
  const containers = getVisibleScrollContainers();
  const shouldShow = containers.some((el) => (el.scrollTop || 0) > 180);
  btn.classList.toggle("show", shouldShow);
}

function scrollActiveTabToTop() {
  const containers = getVisibleScrollContainers();
  containers.forEach((el) => {
    if ((el.scrollTop || 0) <= 0) return;
    if (typeof el.scrollTo === "function") {
      try {
        el.scrollTo({ top: 0, behavior: "smooth" });
      } catch (_) {
        el.scrollTop = 0;
      }
    } else {
      el.scrollTop = 0;
    }
  });
  if (activeTab === "flow") {
    tabScrollCache.flow_task = 0;
    tabScrollCache.flow_dc = 0;
  } else if (activeTab === "models") {
    tabScrollCache.models = 0;
  } else if (activeTab === "estimate") {
    tabScrollCache.estimate = 0;
  } else if (activeTab === "history") {
    tabScrollCache.history = 0;
  }
  updateBackTopButton();
}

function esc(str) {
  return String(str ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function stopFlowFiberAnim() {
  if (flowFiberRaf) {
    cancelAnimationFrame(flowFiberRaf);
    flowFiberRaf = 0;
  }
}

let latestInsights = null;
let latestUnified = null;
let latestSnap = null;
let latestPricing = null;
let latestWorkSummary = null;
let latestWbSummary = null;
let latestGemSync = null;
let latestWbBilling = null;
let wbTabEnabled = false;
const expandedModels = new Set();
const expandedModelLimits = new Map();

function showToast(msg) {
  const el = document.getElementById("toastMsg");
  el.textContent = msg;
  el.classList.add("show");
  clearTimeout(el._t);
  el._t = setTimeout(() => el.classList.remove("show"), 2600);
}

function fmtTok(n) {
  const v = Number(n || 0);
  if (v >= 1_000_000_000) return `${(v / 1_000_000_000).toFixed(2)}B`;
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(1)}M`;
  if (v >= 1_000) return `${Math.round(v / 1_000)}K`;
  return `${Math.round(v)}`;
}

function fmtDur(secs) {
  const s = Math.max(0, Math.round(Number(secs || 0)));
  if (s === 0) return "0m";
  if (s < 60) return "<1m";
  const mins = Math.floor(s / 60);
  if (mins < 60) return `${mins}m`;
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  return `${h}h${m > 0 ? ` ${m}m` : ""}`;
}

function fmtTsTime(ts) {
  if (!ts) return "—";
  const d = new Date(ts * 1000);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

let ctxWaveUid = 0;

function renderCtxBarHtml(barCls, fillCls, pct, isRunning) {
  const wPct = Math.max(0, Math.min(100, Number(pct || 0)));
  const warnCls = wPct >= 80 ? "warn" : "";
  if (!isRunning) {
    return `<div class="${barCls}"><div class="${fillCls} ${warnCls}" style="width:${wPct}%"></div></div>`;
  }
  const uid = ++ctxWaveUid;
  const nowSec = performance.now() / 1000;
  const mainDelay = `-${(nowSec % 1.5).toFixed(3)}s`;
  const rippleDelay = `-${(nowSec % 2.3).toFixed(3)}s`;
  return `
    <div class="${barCls} is-live">
      <div class="ctx-wave-clip ${warnCls}" style="width:${wPct}%">
        <svg class="ctx-wave-main" width="100%" height="7" aria-hidden="true" style="animation-delay:${mainDelay}">
          <defs>
            <pattern id="wm_${uid}" width="24" height="7" patternUnits="userSpaceOnUse">
              <path d="M-24 3.5 C-19.6 1.63 -16.4 1.63 -12 3.5 C-7.6 5.37 -4.4 5.37 0 3.5 C4.4 1.63 7.6 1.63 12 3.5 C16.4 5.37 19.6 5.37 24 3.5 C28.4 1.63 31.6 1.63 36 3.5 C40.4 5.37 43.6 5.37 48 3.5" fill="none" stroke="currentColor" stroke-width="2.0" stroke-linecap="round"/>
            </pattern>
          </defs>
          <rect width="100%" height="7" fill="url(#wm_${uid})"/>
        </svg>
        <svg class="ctx-wave-ripple" width="100%" height="7" aria-hidden="true" style="animation-delay:${rippleDelay}">
          <defs>
            <pattern id="wr_${uid}" width="24" height="7" patternUnits="userSpaceOnUse">
              <path d="M-24 3.5 C-19.6 5.37 -16.4 5.37 -12 3.5 C-7.6 1.63 -4.4 1.63 0 3.5 C4.4 5.37 7.6 5.37 12 3.5 C16.4 1.63 19.6 1.63 24 3.5 C28.4 5.37 31.6 5.37 36 3.5 C40.4 1.63 43.6 1.63 48 3.5" fill="none" stroke="rgba(255,255,255,0.50)" stroke-width="0.85" stroke-linecap="round"/>
            </pattern>
          </defs>
          <rect width="100%" height="7" fill="url(#wr_${uid})"/>
        </svg>
      </div>
    </div>
  `;
}

function renderStatePillHtml(extraCls, wState, label, rawSecs, showSecs) {
  const secs = Math.max(0, Math.floor(Number(rawSecs || 0)));
  const prefix = wState === "just_done" ? "✓ " : "";
  const txt = `${prefix}${label}${showSecs ? ` ${secs}s` : ""}`;
  const liveAttrs = showSecs
    ? ` data-live-secs="${secs}" data-live-label="${esc(label)}" data-live-prefix="${esc(prefix)}"`
    : "";
  return `<span class="tk-state-pill ${extraCls}"${liveAttrs}>${esc(txt)}</span>`;
}

function fmtRateTpm(tpm) {
  const v = Number(tpm || 0);
  if (!Number.isFinite(v) || v < 1) return "";
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(1)}M/m`;
  if (v >= 1_000) return `${Math.round(v / 1_000)}K/m`;
  return `${Math.round(v)}/m`;
}

function isBusyWorkState(workState) {
  return workState === "running"
    || workState === "waiting_input"
    || workState === "waiting_approval"
    || workState === "possibly_stalled"
    || workState === "stalled";
}

function stateLedClass(workState, fallbackActive = false) {
  if (workState === "waiting_input" || workState === "waiting_approval" || workState === "possibly_stalled") {
    return "wait";
  }
  if (workState === "stalled") {
    return "warn";
  }
  if (workState === "running") return "run";
  if (workState === "just_done" || workState === "idle") return "idle";
  return fallbackActive ? "run" : "idle";
}

function statePillClass(workState) {
  if (workState === "waiting_input" || workState === "waiting_approval" || workState === "possibly_stalled") {
    return "wait";
  }
  if (workState === "stalled") {
    return "warn";
  }
  if (workState === "running") return "run";
  if (workState === "just_done") return "done";
  return "";
}

function getTaskPools(s) {
  if (Array.isArray(s?.pools_used) && s.pools_used.length > 0) {
    return s.pools_used;
  }
  return s?.pool ? [s.pool] : [];
}

function getPoolQuotaMetrics(poolId) {
  const src = latestSnap?.sources?.find((s) => s.id === poolId);
  const hasCur = Boolean(src && src.has_data && src.cur !== null && src.cur !== undefined);
  const hasWk = Boolean(src && src.has_weekly && src.has_data && src.wk !== null && src.wk !== undefined);
  return {
    cur: hasCur ? Number(src.cur) : null,
    curExh: Boolean(src?.cur_exhausted),
    curReset: src?.cur_reset || "—",
    wk: hasWk ? Number(src.wk) : null,
    wkExh: Boolean(src?.wk_exhausted),
    wkReset: src?.wk_reset || "—",
  };
}

function poolQuotaTone(val, exh, fallbackCol) {
  if (val === null || val === undefined) return { bar: fallbackCol, txt: "var(--text-muted)" };
  if (exh) return { bar: "var(--c-bar-exh)", txt: "var(--c-exh-txt)" };
  if (val >= 90) return { bar: "var(--c-bar-crit)", txt: "var(--c-crit-txt)" };
  if (val >= 80) return { bar: "var(--c-bar-warn)", txt: "var(--c-warn-txt)" };
  return { bar: fallbackCol, txt: "var(--text-1)" };
}

function normalizeProjectFolder(raw) {
  const s = String(raw || "").trim().replace(/[\\/]+$/, "");
  if (!s) return "";
  const parts = s.split(/[\\/]/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : s;
}

function getActiveModelCostStr(usd, digits = 3) {
  const v = Number(usd || 0);
  if (!Number.isFinite(v) || v <= 0) return formatMoney(0, { zeroDecimals: digits });
  return formatMoney(v, { decimals: digits });
}

function renderKPIs(d) {
  const grid = document.getElementById("kpiGrid");
  const isWbOnly = activePool === "wb";
  const isGemOnly = activePool === "gem" || Boolean(d?.is_estimated);
  const wbCredits = Number(d?.wb_credits || 0);
  const taskUnit = (isWbOnly || isGemOnly) ? "会话" : "任务";
  const costSub = isGemOnly
    ? "估算口径 · 按公开单价折算"
    : (isWbOnly
      ? (wbCredits > 0 ? `消耗 ${fmtWbCredits(wbCredits)} 积分 · 按公开单价折算` : "按公开单价折算 · 本机记录")
      : (wbCredits > 0 ? `按公开单价折算 · 含 WB ${fmtWbCredits(wbCredits)} 积分` : "按公开单价折算"));
  const gemEstTotal = (activePool === "all" && latestGemSync)
    ? Math.max(0, Number(adaptGeminiSlice(latestGemSync, activeWin, activeGran)?.total_tokens || 0))
    : 0;
  const gemNote = gemEstTotal > 0 ? ` · 另含 Gemini 估算 ${fmtTok(gemEstTotal)}` : "";
  const gemCardTip = gemEstTotal > 0
    ? ` title="Gemini 等纯云端估算源无缓存命中数据，不计入总缓存命中率与费用计算"`
    : "";
  const cards = [
    {
      lbl: "总 Token",
      val: fmtTok(d?.total_tokens || 0),
      cls: "",
      tip: gemCardTip,
      sub: isGemOnly
        ? "估算口径 · 含可见思考"
        : `未命中 ${fmtTok(d?.input_tokens || 0)} · 输出 ${fmtTok(d?.output_tokens || 0)}${gemNote}`,
    },
    {
      lbl: "缓存命中率",
      val: (isGemOnly || d?.cache_hit_pct === null || d?.cache_hit_pct === undefined)
        ? "—"
        : `${Number(d?.cache_hit_pct || 0).toFixed(2)}%`,
      cls: (isGemOnly || d?.cache_hit_pct === null || d?.cache_hit_pct === undefined) ? "" : "ok",
      sub: (isGemOnly || d?.cache_hit_pct === null || d?.cache_hit_pct === undefined)
        ? "官方未上报缓存 · 估算口径"
        : `节省 ${fmtTok(d?.cache_read_tokens || 0)} 重复输入`,
    },
    {
      lbl: "活跃投入",
      val: fmtDur(d?.active_secs || 0),
      cls: "",
      sub: `${Number(d?.turns || 0).toLocaleString()} 轮对话 · ${d?.task_count || 0} ${taskUnit}`,
    },
    {
      lbl: "估算 API 价值",
      val: formatMoney(d?.equiv_usd || 0, activePool !== "all" ? { pool: activePool } : {}),
      cls: "",
      sub: costSub,
    },
  ];
  grid.innerHTML = cards.map((c) => `
    <div class="kpi-card"${c.tip || ""}>
      <div class="kpi-lbl">${c.lbl}</div>
      <div class="kpi-val ${c.cls}">${c.val}</div>
      <div class="kpi-sub">${c.sub}</div>
    </div>
  `).join("");
}

function syncWinTabsState() {
  const isAllPool = activePool === "all" || activePool === "wb";
  if (isAllPool) {
    if (activeWin === "cycle_5h") activeWin = "5h";
    else if (activeWin === "cycle_7d") activeWin = "7d";
  }
  document.querySelectorAll("#winTabs .seg-btn").forEach((b) => {
    const w = b.dataset.win;
    if (w === "cycle_5h" || w === "cycle_7d") {
      b.disabled = isAllPool;
      b.title = isAllPool
        ? "选择具体额度池后可用"
        : (w === "cycle_5h" ? "本轮 5h 重置至今" : "本轮 7d 重置至今");
    }
    b.classList.toggle("active", w === activeWin);
  });
}

function syncGranTabs(d) {
  syncWinTabsState();
  const showMonth = activeWin === "year" || activeWin === "all";
  document.getElementById("btnGranMonth").style.display = showMonth ? "" : "none";
  const curG = d?.granularity || "minute";
  document.querySelectorAll("#granTabs .seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.gran === curG);
  });

  const aligned = Boolean(d?.cycle_aligned) && (activeWin === "cycle_5h" || activeWin === "cycle_7d");
  const cycleHintEl = document.getElementById("vizCycleHint");
  if (cycleHintEl) {
    const labelByWin = {
      cycle_5h: aligned ? "本轮 5h 重置至今" : "近 5 小时",
      cycle_7d: aligned ? "本轮 7d 重置至今" : "近 7 天",
      "5h": "近 5 小时",
      today: "今日零点至今",
      "7d": "近 7 天",
      week: "近 7 天",
      month: "近 30 天",
      year: "今年至今",
      all: "全量历史",
    };
    cycleHintEl.textContent = labelByWin[activeWin] || "近 5 小时";
    cycleHintEl.classList.toggle("aligned", aligned);
  }
}

function buildMonotoneCubicPath(pts) {
  const n = pts.length;
  if (n === 0) return "";
  if (n === 1) return `M ${pts[0].x.toFixed(1)} ${pts[0].y.toFixed(1)}`;
  const m = new Array(n).fill(0);
  const dxArr = [];
  const slopeArr = [];
  for (let i = 0; i < n - 1; i++) {
    const dx = pts[i + 1].x - pts[i].x;
    const dy = pts[i + 1].y - pts[i].y;
    dxArr.push(dx);
    slopeArr.push(Math.abs(dx) > 1e-6 ? (dy / dx) : 0);
  }
  if (n === 2) {
    m[0] = slopeArr[0];
    m[1] = slopeArr[0];
  } else {
    m[0] = slopeArr[0];
    m[n - 1] = slopeArr[slopeArr.length - 1];
    for (let i = 1; i < n - 1; i++) {
      const d0 = slopeArr[i - 1];
      const d1 = slopeArr[i];
      if (d0 * d1 <= 0) {
        m[i] = 0;
      } else {
        const w1 = 2 * dxArr[i] + dxArr[i - 1];
        const w2 = dxArr[i] + 2 * dxArr[i - 1];
        m[i] = (w1 + w2) / (w1 / d0 + w2 / d1);
      }
    }
    for (let i = 0; i < slopeArr.length; i++) {
      const d = slopeArr[i];
      if (Math.abs(d) <= 1e-9) {
        m[i] = 0;
        m[i + 1] = 0;
      } else {
        const a = m[i] / d;
        const b = m[i + 1] / d;
        const r2 = a * a + b * b;
        if (r2 > 9.0) {
          const tau = 3.0 / Math.sqrt(r2);
          m[i] = tau * a * d;
          m[i + 1] = tau * b * d;
        }
      }
    }
  }
  let path = `M ${pts[0].x.toFixed(1)} ${pts[0].y.toFixed(1)}`;
  for (let i = 0; i < n - 1; i++) {
    const dx = dxArr[i];
    const cp1x = pts[i].x + dx / 3;
    const cp1y = pts[i].y + (m[i] * dx) / 3;
    const cp2x = pts[i + 1].x - dx / 3;
    const cp2y = pts[i + 1].y - (m[i + 1] * dx) / 3;
    path += ` C ${cp1x.toFixed(1)} ${cp1y.toFixed(1)}, ${cp2x.toFixed(1)} ${cp2y.toFixed(1)}, ${pts[i + 1].x.toFixed(1)} ${pts[i + 1].y.toFixed(1)}`;
  }
  return path;
}

function positionTooltipAvoidCursor(ttEl, anchorX, anchorY, containerW, containerH) {
  if (!ttEl) return { left: 4, top: 4 };
  const gap = 16;
  const pad = 4;
  const w = Math.max(1, Number(containerW || 0));
  const h = Math.max(1, Number(containerH || 0));
  const ttW = ttEl.offsetWidth || parseFloat(ttEl.style.minWidth) || 190;
  const ttH = ttEl.offsetHeight || 72;
  let left = anchorX > w * 0.52 ? (anchorX - ttW - gap) : (anchorX + gap);
  left = Math.max(pad, Math.min(Math.max(pad, w - ttW - pad), left));
  let top = Number.isFinite(anchorY) ? Math.round(anchorY - ttH * 0.35) : pad;
  top = Math.max(pad, Math.min(Math.max(pad, h - ttH - pad), top));
  ttEl.style.left = `${Math.round(left)}px`;
  ttEl.style.top = `${Math.round(top)}px`;
  return { left: Math.round(left), top: Math.round(top) };
}

/* ==================== WorkBuddy 积分池视图 ==================== */
const WB_OTHER_COLOR = "#8a93a6";

function fmtWbCredits(v) {
  const n = Number(v || 0);
  return Number.isFinite(n) ? n.toFixed(2) : "0.00";
}

function fmtUsdPerCredit(v) {
  const n = Number(v || 0);
  if (!Number.isFinite(n) || n <= 0) return "—";
  return formatMoney(n, { decimals: n >= 0.01 ? 4 : 6, jpyDecimals: n >= 0.01 ? 2 : 3 });
}

function fmtWbClock(ts) {
  const n = Number(ts || 0);
  if (!Number.isFinite(n) || n <= 0) return "—";
  const d = new Date(n * 1000);
  const p2 = (x) => String(x).padStart(2, "0");
  const now = new Date();
  const sameDay = d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
  const hm = `${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}`;
  return sameDay ? hm : `${p2(d.getMonth() + 1)}-${p2(d.getDate())} ${hm}`;
}

function fmtWbAxis(v) {
  const n = Number(v || 0);
  if (n >= 10000) return `${Math.round(n / 1000)}K`;
  if (n >= 100) return `${Math.round(n)}`;
  if (n >= 10) return n.toFixed(1);
  return n.toFixed(2);
}

function wbWindowCutoff(winKey) {
  const nowSec = Date.now() / 1000;
  const d = new Date();
  switch (winKey) {
    case "cycle_5h":
    case "5h":
      return nowSec - 5 * 3600;
    case "today":
      return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() / 1000;
    case "cycle_7d":
    case "7d":
    case "week":
      return nowSec - 7 * 86400;
    case "month":
      return nowSec - 30 * 86400;
    case "year":
      return new Date(d.getFullYear(), 0, 1).getTime() / 1000;
    default:
      return null;
  }
}

function wbResolveGranularity(winKey, granKey) {
  if (["minute", "hour", "day", "month"].includes(granKey)) return granKey;
  if (winKey === "cycle_5h" || winKey === "5h") return "minute";
  if (winKey === "today") return "hour";
  if (winKey === "cycle_7d" || winKey === "7d" || winKey === "week" || winKey === "month") return "day";
  return "month";
}

function wbBucketInfo(tsSec, gran, winKey) {
  const d = new Date(tsSec * 1000);
  const p2 = (x) => String(x).padStart(2, "0");
  let keySec;
  let label;
  let fullLabel;
  if (gran === "minute") {
    const step = (winKey === "cycle_5h" || winKey === "5h") ? 900 : 1800;
    keySec = Math.floor(tsSec / step) * step;
    const bd = new Date(keySec * 1000);
    label = `${p2(bd.getHours())}:${p2(bd.getMinutes())}`;
    fullLabel = `${p2(bd.getMonth() + 1)}-${p2(bd.getDate())} ${label}`;
  } else if (gran === "hour") {
    keySec = Math.floor(tsSec / 3600) * 3600;
    const bd = new Date(keySec * 1000);
    label = `${p2(bd.getHours())}:00`;
    fullLabel = `${p2(bd.getMonth() + 1)}-${p2(bd.getDate())} ${label}`;
  } else if (gran === "month") {
    keySec = Math.floor(new Date(d.getFullYear(), d.getMonth(), 1).getTime() / 1000);
    label = `${d.getFullYear()}-${p2(d.getMonth() + 1)}`;
    fullLabel = label;
  } else {
    keySec = Math.floor(new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() / 1000);
    label = `${p2(d.getMonth() + 1)}-${p2(d.getDate())}`;
    fullLabel = `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())}`;
  }
  return { keySec, label, fullLabel };
}

function computeClusterActiveSecs(requests) {
  const tsList = (Array.isArray(requests) ? requests : [])
    .map((r) => Number(r.ts || 0))
    .filter((t) => Number.isFinite(t) && t > 0)
    .sort((a, b) => a - b);
  if (tsList.length === 0) return 0;
  let active = 0;
  let span = 0;
  let count = 1;
  for (let i = 1; i < tsList.length; i++) {
    const dt = tsList[i] - tsList[i - 1];
    if (dt <= 300) {
      if (dt > 0) span += dt;
      count += 1;
    } else {
      active += (count === 1 || span <= 0) ? 30 : span;
      span = 0;
      count = 1;
    }
  }
  active += (count === 1 || span <= 0) ? 30 : span;
  return Math.round(active);
}

function adaptWbSlice(summary, winKey, granKey) {
  const s = summary || {};
  const cutoff = wbWindowCutoff(winKey);
  const gran = wbResolveGranularity(winKey, granKey);
  const allReqs = Array.isArray(s.requests) ? s.requests : [];
  const requests = allReqs.filter((r) => cutoff === null || Number(r.ts || 0) >= cutoff);
  const metaByModel = new Map();
  (Array.isArray(s.models) ? s.models : []).forEach((m) => metaByModel.set(m.model, m));

  const activeSidSet = new Set(Array.isArray(s.active_session_ids) ? s.active_session_ids.map(String) : []);
  const sessStates = (s.session_states && typeof s.session_states === "object") ? s.session_states : {};
  const sessMetaMap = (s.session_meta_map && typeof s.session_meta_map === "object") ? s.session_meta_map : {};
  const isWbSessionActive = (rawSid) => activeSidSet.has(rawSid)
    || String(sessStates[rawSid] || "").toLowerCase() === "working";

  let input = 0, cache = 0, output = 0, credits = 0, equivUsd = 0, dropCount = 0;
  const buckets = new Map();
  const sessMap = new Map();
  const modelMap = new Map();
  const turnDetails = [];

  for (const r of requests) {
    const ts = Number(r.ts || 0);
    const prompt = Number(r.prompt_tokens || 0);
    const hit = Math.min(Number(r.cache_hit_tokens || 0), prompt);
    const miss = Math.max(0, prompt - hit);
    const comp = Number(r.completion_tokens || 0);
    const cr = Number(r.credits || 0);
    const usd = Number(r.api_equiv_usd || 0);
    const steps = Number(r.steps || 0);
    const mid = r.model || "unknown";
    const meta = metaByModel.get(mid) || {};
    const disp = r.display_name || meta.display_name || mid;
    const isDrop = Boolean(r.is_cache_drop ?? (hit === 0 && miss >= 20000));
    const sid = r.session_id || "未归属会话";
    const shortId = sid.length > 12 ? `${sid.slice(0, 8)}…` : sid;

    input += miss;
    cache += hit;
    output += comp;
    credits += cr;
    equivUsd += usd;
    if (isDrop) dropCount += 1;

    const bi = wbBucketInfo(ts, gran, winKey);
    const bKey = (gran === "day" || gran === "month") ? bi.fullLabel : String(bi.keySec);
    let b = buckets.get(bKey);
    if (!b) {
      b = {
        ts: bi.keySec,
        label: bi.label,
        full_label: bi.fullLabel,
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        equiv_usd: 0,
        wb_credits: 0,
        turns: 0,
      };
      buckets.set(bKey, b);
    }
    b.input_tokens += miss;
    b.cache_read_tokens += hit;
    b.output_tokens += comp;
    b.total_tokens += miss + hit + comp;
    b.equiv_usd += usd;
    b.wb_credits += cr;
    b.turns += 1;

    let sa = sessMap.get(sid);
    if (!sa) {
      const saWorking = isWbSessionActive(sid);
      sa = {
        raw_sid: sid,
        session_id: `wb:${sid}`,
        short_id: shortId,
        title: (r.title || r.session_title || "").trim() || shortId,
        workspace_name: String(r.workspace_name || r.project_name || r.cwd || "").trim() || null,
        last_ts: 0,
        is_active: saWorking,
        pool: "wb",
        pools_used: ["wb"],
        source: "wb",
        work_state: saWorking ? "running" : "idle",
        action_label: saWorking ? "生成中" : "",
        state_secs: 0,
        subagent_count: 0,
        turns: 0,
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        credits: 0,
        equiv_usd: 0,
        context_tokens: 0,
        context_limit: 0,
        context_pct: 0,
        modelMap: new Map(),
      };
      sessMap.set(sid, sa);
    }
    if (!sa.workspace_name) {
      const ws = String(r.workspace_name || r.project_name || r.cwd || "").trim();
      if (ws) sa.workspace_name = ws;
    }
    if (sa.title === sa.short_id) {
      const rt = (r.title || r.session_title || "").trim();
      if (rt) sa.title = rt;
    }
    sa.last_ts = Math.max(sa.last_ts, ts);
    sa.turns += 1;
    sa.input_tokens += miss;
    sa.cache_read_tokens += hit;
    sa.output_tokens += comp;
    sa.total_tokens += miss + hit + comp;
    sa.credits += cr;
    sa.equiv_usd += usd;

    let sm = sa.modelMap.get(mid);
    if (!sm) {
      sm = {
        model_id: mid,
        display_name: disp,
        turns: 0,
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        credits: 0,
      };
      sa.modelMap.set(mid, sm);
    }
    sm.turns += 1;
    sm.input_tokens += miss;
    sm.cache_read_tokens += hit;
    sm.output_tokens += comp;
    sm.total_tokens += miss + hit + comp;
    sm.credits += cr;

    let ma = modelMap.get(mid);
    if (!ma) {
      ma = {
        source: "wb",
        pool: "wb",
        model_id: mid,
        display_name: disp,
        vendor: meta.vendor || "",
        turns: 0,
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        credits: 0,
        equiv_usd: 0,
        nominal_multiplier: r.nominal_multiplier ?? meta.nominal_multiplier ?? null,
        in_per_m: meta.in_per_m ?? null,
        cache_per_m: meta.cache_per_m ?? null,
        out_per_m: meta.out_per_m ?? null,
        composite_per_m: meta.composite_per_m ?? null,
        est_multiplier: meta.est_multiplier ?? null,
        multiplier_dev_pct: meta.multiplier_dev_pct ?? null,
        r_squared: meta.r_squared ?? null,
        display_r_squared: meta.display_r_squared ?? null,
        fit_confidence: meta.fit_confidence || "",
        fit_samples: meta.fit_samples || 0,
        fit_mode: meta.fit_mode || "",
        requests: meta.requests || 0,
        steps: 0,
      };
      modelMap.set(mid, ma);
    }
    ma.turns += 1;
    ma.input_tokens += miss;
    ma.cache_read_tokens += hit;
    ma.output_tokens += comp;
    ma.total_tokens += miss + hit + comp;
    ma.credits += cr;
    ma.equiv_usd += usd;
    ma.steps += steps;

    const hitDenR = miss + hit;
    turnDetails.push({
      ts,
      model_id: mid,
      pool: "wb",
      source: "wb",
      session_id: `wb:${sid}`,
      session_short: shortId,
      input_tokens: miss,
      cache_read_tokens: hit,
      output_tokens: comp,
      cache_hit_pct: hitDenR > 0 ? (hit / hitDenR) * 100 : Number(r.cache_hit_pct || 0),
      equiv_usd: usd,
      credits: cr,
      steps,
      routed_model: r.routed_model || null,
      is_cache_drop: isDrop,
      missing_detail: Boolean(r.missing_detail),
    });
  }

  const series = [...buckets.values()]
    .sort((a, b) => (gran === "day" || gran === "month")
      ? String(a.full_label).localeCompare(String(b.full_label))
      : (a.ts - b.ts))
    .map((b) => {
      const den = b.input_tokens + b.cache_read_tokens;
      return { ...b, cache_hit_pct: den > 0 ? (b.cache_read_tokens / den) * 100 : 0 };
    });

  const sessions = [...sessMap.values()].map((sa) => {
    const breakdown = [...sa.modelMap.values()]
      .sort((a, b) => (b.credits - a.credits) || (b.total_tokens - a.total_tokens))
      .map((sm) => {
        const den = sm.input_tokens + sm.cache_read_tokens;
        return { ...sm, cache_hit_pct: den > 0 ? (sm.cache_read_tokens / den) * 100 : 0 };
      });
    const topModel = breakdown[0];
    const den = sa.input_tokens + sa.cache_read_tokens;
    const isWorking = Boolean(sa.is_active || sa.work_state === "running");
    const sMeta = (sessMetaMap[sa.raw_sid] && typeof sessMetaMap[sa.raw_sid] === "object")
      ? sessMetaMap[sa.raw_sid]
      : null;
    const metaTitle = sMeta && typeof sMeta.title === "string" ? sMeta.title.trim() : "";
    const metaWs = sMeta && typeof sMeta.workspace_name === "string" ? sMeta.workspace_name.trim() : "";
    const finalTitle = metaTitle || sa.title;
    const finalWs = sa.workspace_name || metaWs || null;
    const ctxUsed = Number(sMeta?.context_used || 0);
    const ctxLimit = Number(sMeta?.context_limit || 0);
    const ctxPct = ctxLimit > 0 ? Math.min(100, (ctxUsed / ctxLimit) * 100) : 0;
    const thoughtLevel = String(sMeta?.thought_level || "").trim();
    const isInterrupted = !isWorking && Boolean(sMeta?.interrupted);
    return {
      session_id: sa.session_id,
      short_id: sa.short_id,
      title: finalTitle,
      workspace_name: finalWs,
      last_ts: sa.last_ts,
      is_active: isWorking,
      pool: "wb",
      pools_used: ["wb"],
      source: "wb",
      work_state: isWorking ? "running" : "idle",
      action_label: isWorking ? "生成中" : "",
      state_secs: 0,
      primary_model: topModel?.model_id || "",
      primary_display: topModel?.display_name || "—",
      thinking_level: thoughtLevel,
      thought_level: thoughtLevel,
      interrupted: isInterrupted,
      subagent_count: 0,
      turns: sa.turns,
      input_tokens: sa.input_tokens,
      cache_read_tokens: sa.cache_read_tokens,
      output_tokens: sa.output_tokens,
      total_tokens: sa.total_tokens,
      cache_hit_pct: den > 0 ? (sa.cache_read_tokens / den) * 100 : 0,
      credits: sa.credits,
      equiv_usd: sa.equiv_usd,
      context_tokens: ctxUsed,
      context_limit: ctxLimit,
      context_pct: ctxPct,
      breakdown,
      instances: [],
    };
  }).sort((a, b) => {
    const aBusy = isBusyWorkState(a.work_state) || a.is_active ? 1 : 0;
    const bBusy = isBusyWorkState(b.work_state) || b.is_active ? 1 : 0;
    if (aBusy !== bBusy) return bBusy - aBusy;
    return b.last_ts - a.last_ts;
  });

  const models = [...modelMap.values()].map((ma) => {
    const den = ma.input_tokens + ma.cache_read_tokens;
    return { ...ma, cache_hit_pct: den > 0 ? (ma.cache_read_tokens / den) * 100 : 0 };
  }).sort((a, b) => (b.credits - a.credits) || (b.total_tokens - a.total_tokens));

  turnDetails.sort((a, b) => b.ts - a.ts);
  const hitDen = input + cache;
  const activeSecs = (cutoff === null && Number(s.active_secs || 0) > 0)
    ? Number(s.active_secs)
    : computeClusterActiveSecs(requests);
  return {
    granularity: gran,
    has_data: requests.length > 0,
    input_tokens: input,
    cache_read_tokens: cache,
    output_tokens: output,
    total_tokens: input + cache + output,
    cache_hit_pct: hitDen > 0 ? (cache / hitDen) * 100 : 0,
    cache_drop_count: dropCount,
    turns: requests.length,
    active_secs: activeSecs,
    equiv_usd: equivUsd,
    wb_credits: credits,
    task_count: sessions.length,
    series,
    sessions,
    models,
    turn_details: turnDetails,
  };
}

function syncGemTabVisibility(enabled, totalTurns = 0, skipRefresh = false) {
  const btn = document.getElementById("poolBtnGem");
  const show = Boolean(enabled || Number(totalTurns || 0) > 0);
  if (btn) btn.style.display = show ? "" : "none";
  if (!show && activePool === "gem") {
    activePool = "all";
    document.querySelectorAll("#poolTabs .seg-btn").forEach((b) => {
      b.classList.toggle("active", b.dataset.pool === "all");
    });
    if (!skipRefresh) refreshInsights();
  }
}

function adaptGeminiSlice(gemSync, winKey, granKey) {
  const srcTurns = Array.isArray(gemSync?.turns) ? gemSync.turns : [];
  const gran = wbResolveGranularity(winKey, granKey);
  const nowSec = Date.now() / 1000;
  const nowDate = new Date();
  let cutoff = 0;
  if (winKey === "5h" || winKey === "cycle_5h") {
    cutoff = nowSec - 5 * 3600;
  } else if (winKey === "24h") {
    cutoff = nowSec - 24 * 3600;
  } else if (winKey === "today") {
    cutoff = Math.floor(new Date(nowDate.getFullYear(), nowDate.getMonth(), nowDate.getDate()).getTime() / 1000);
  } else if (winKey === "7d" || winKey === "cycle_7d" || winKey === "week") {
    cutoff = nowSec - 7 * 86400;
  } else if (winKey === "month" || winKey === "30d") {
    cutoff = nowSec - 30 * 86400;
  } else if (winKey === "year") {
    cutoff = Math.floor(new Date(nowDate.getFullYear(), 0, 1).getTime() / 1000);
  } else {
    cutoff = 0;
  }
  const filtered = srcTurns.filter((t) => Number(t?.ts || 0) >= cutoff);

  let input = 0;
  let output = 0;
  let equivUsd = 0;
  const bucketMap = new Map();
  const sessMap = new Map();
  const modelMap = new Map();
  const turnDetails = [];

  for (const t of filtered) {
    const ts = Number(t.ts || 0);
    const inTok = Math.max(0, Number(t.input_tokens || 0));
    const outTok = Math.max(0, Number(t.output_tokens || 0));
    const sid = String(t.session_id || "gem");
    const shortId = sid.slice(0, 8);
    const mid = String(t.model_id || "gemini-web");
    const dname = String(t.display_name || mid);
    const title = String(t.session_title || `会话 ${shortId}`);
    const usd = Number(t.equiv_usd || 0);

    input += inTok;
    output += outTok;
    equivUsd += usd;

    const bInfo = wbBucketInfo(ts, gran, winKey);
    const bKey = bInfo.keySec;
    let b = bucketMap.get(bKey);
    if (!b) {
      b = { label: bInfo.label, full_label: bInfo.fullLabel, ts: bInfo.keySec, input_tokens: 0, cache_read_tokens: 0, output_tokens: 0, total_tokens: 0, equiv_usd: 0, cache_hit_pct: 0 };
      bucketMap.set(bKey, b);
    }
    b.input_tokens += inTok;
    b.output_tokens += outTok;
    b.total_tokens += inTok + outTok;
    b.equiv_usd += usd;

    let sa = sessMap.get(sid);
    if (!sa) {
      sa = {
        session_id: `gem:${sid}`,
        short_id: shortId,
        title,
        pool: "gem",
        source: "gem",
        workspace_name: "",
        primary_model: mid,
        primary_display: (typeof resolveGeminiModelDisplay === "function" ? resolveGeminiModelDisplay(mid, dname).primary : dname),
        turns: 0,
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        cache_hit_pct: 0,
        equiv_usd: 0,
        last_ts: ts,
        modelMap: new Map(),
        breakdown: [],
        instances: [],
      };
      sessMap.set(sid, sa);
    }
    sa.turns += 1;
    sa.input_tokens += inTok;
    sa.output_tokens += outTok;
    sa.total_tokens += inTok + outTok;
    sa.equiv_usd += usd;
    if (ts > sa.last_ts) sa.last_ts = ts;
    let sb = sa.modelMap.get(mid);
    if (!sb) {
      sb = { model_id: mid, display_name: dname, turns: 0, input_tokens: 0, cache_read_tokens: 0, output_tokens: 0, total_tokens: 0, cache_hit_pct: 0 };
      sa.modelMap.set(mid, sb);
    }
    sb.turns += 1;
    sb.input_tokens += inTok;
    sb.output_tokens += outTok;
    sb.total_tokens += inTok + outTok;

    let ma = modelMap.get(mid);
    if (!ma) {
      ma = {
        model_id: mid,
        display_name: dname,
        pool: "gem",
        source: "gem",
        turns: 0,
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        cache_hit_pct: 0,
        equiv_usd: 0,
        steps: 0,
      };
      modelMap.set(mid, ma);
    }
    ma.turns += 1;
    ma.input_tokens += inTok;
    ma.output_tokens += outTok;
    ma.total_tokens += inTok + outTok;
    ma.equiv_usd += usd;
    ma.steps += Number(t.steps || 1);

    turnDetails.push({
      ts,
      model_id: mid,
      pool: "gem",
      source: "gem",
      session_id: `gem:${sid}`,
      session_short: shortId,
      input_tokens: inTok,
      cache_read_tokens: 0,
      output_tokens: outTok,
      cache_hit_pct: 0,
      equiv_usd: usd,
      steps: Number(t.steps || 1),
    });
  }

  turnDetails.sort((a, b) => b.ts - a.ts);
  const series = [...bucketMap.values()].sort((a, b) => a.ts - b.ts);
  const sessions = [...sessMap.values()].map((sa) => {
    sa.breakdown = [...sa.modelMap.values()].sort((a, b) => b.total_tokens - a.total_tokens);
    return sa;
  }).sort((a, b) => b.last_ts - a.last_ts);
  const models = [...modelMap.values()].sort((a, b) => b.total_tokens - a.total_tokens);

  return {
    pool: "gem",
    window: winKey,
    granularity: gran,
    has_data: filtered.length > 0,
    is_estimated: true,
    sync_clean: Boolean(gemSync?.sync_clean),
    input_tokens: input,
    cache_read_tokens: 0,
    output_tokens: output,
    total_tokens: input + output,
    cache_hit_pct: null,
    active_secs: 0,
    turns: filtered.length,
    task_count: sessions.length,
    equiv_usd: equivUsd,
    wb_credits: 0,
    pool_caps: {},
    pool_caps_weekly: {},
    pool_badges: {},
    series,
    sessions,
    models,
    turn_details: turnDetails,
  };
}

function resolveGeminiModelDisplay(modelId, rawDisplayName) {
  const raw = String(modelId || "").trim();
  const hexMatch = raw.toLowerCase().match(/^(?:gemini-web-)?([0-9a-f]{16})$/);
  const hex = hexMatch ? hexMatch[1] : "";
  const alias = hex ? String(latestConfig?.gemini_model_aliases?.[hex] || "").trim() : "";
  if (hex && alias) {
    return { hex, alias, primary: alias, secondary: hex };
  }
  if (hex) {
    return { hex, alias: "", primary: `Gemini (${hex})`, secondary: "" };
  }
  return { hex: "", alias: "", primary: String(rawDisplayName || raw || "Gemini Web"), secondary: "" };
}

function openGeminiAliasModal(modelId) {
  const info = resolveGeminiModelDisplay(modelId, modelId);
  if (!info.hex) return;
  let overlay = document.getElementById("gemAliasModal");
  if (!overlay) {
    overlay = document.createElement("div");
    overlay.id = "gemAliasModal";
    overlay.className = "modal-overlay";
    overlay.innerHTML = `
      <div class="modal-card" style="width:340px;max-width:92vw;padding:14px 16px;">
        <div style="font-size:12.5px;font-weight:600;margin-bottom:6px;">设置 Gemini 模型别名</div>
        <div id="gemAliasHex" style="font-family:var(--mono-font);font-size:10.5px;color:var(--text-3);margin-bottom:8px;"></div>
        <input type="text" id="gemAliasInput" class="search-input" style="width:100%;margin-bottom:8px;" placeholder="留空保存可恢复默认 ID" />
        <div style="display:flex;flex-wrap:wrap;gap:5px;margin-bottom:12px;">
          ${["Helium", "Neon", "Pro", "Flash"].map((lbl) => `<button type="button" class="tool-btn" data-gem-chip="${lbl}">${lbl}</button>`).join("")}
        </div>
        <div style="display:flex;justify-content:flex-end;gap:8px;">
          <button type="button" class="tool-btn" id="gemAliasCancel">取消</button>
          <button type="button" class="tool-btn" id="gemAliasSave" style="background:var(--pill-act-bg);border-color:var(--pill-act-bd);color:var(--text-1);">保存</button>
        </div>
      </div>
    `;
    document.body.appendChild(overlay);
    overlay.addEventListener("click", (e) => {
      if (e.target === overlay) overlay.classList.remove("open");
    });
    overlay.querySelector("#gemAliasCancel")?.addEventListener("click", () => overlay.classList.remove("open"));
    overlay.querySelectorAll("[data-gem-chip]").forEach((chip) => {
      chip.addEventListener("click", () => {
        const inp = overlay.querySelector("#gemAliasInput");
        if (inp) { inp.value = chip.dataset.gemChip; inp.focus(); }
      });
    });
  }
  const hexEl = overlay.querySelector("#gemAliasHex");
  const inpEl = overlay.querySelector("#gemAliasInput");
  const saveBtn = overlay.querySelector("#gemAliasSave");
  if (hexEl) hexEl.textContent = info.hex;
  if (inpEl) inpEl.value = info.alias || "";

  const doSave = async () => {
    const val = inpEl ? inpEl.value : "";
    try {
      const updated = await invoke("set_gemini_model_alias", { modelId: `gemini-web-${info.hex}`, alias: val });
      if (updated) latestConfig = updated;
      overlay.classList.remove("open");
      if (typeof applyUnifiedRender === "function") applyUnifiedRender();
    } catch (_) {}
  };
  if (saveBtn) saveBtn.onclick = doSave;
  if (inpEl) {
    inpEl.onkeydown = (e) => {
      if (e.key === "Enter") { e.preventDefault(); doSave(); }
      else if (e.key === "Escape") { e.preventDefault(); overlay.classList.remove("open"); }
    };
  }
  overlay.classList.add("open");
  inpEl?.focus();
}

function buildUnifiedInsights(agData, wbSummary, pool, winKey, granKey) {
  if (pool === "gem") {
    return adaptGeminiSlice(latestGemSync, winKey, granKey);
  }
  if (pool === "wb") {
    const wb = adaptWbSlice(wbSummary, winKey, granKey);
    return {
      pool: "wb",
      window: winKey,
      cycle_aligned: false,
      pool_caps: {},
      pool_caps_weekly: {},
      pool_badges: {},
      ...wb,
    };
  }
  const ag = agData || {};
  if (pool !== "all" || !wbTabEnabled) {
    return {
      ...ag,
      pool,
      wb_credits: 0,
      series: Array.isArray(ag.series) ? ag.series : [],
      sessions: Array.isArray(ag.sessions) ? ag.sessions : [],
      models: Array.isArray(ag.models) ? ag.models : [],
      turn_details: Array.isArray(ag.turn_details) ? ag.turn_details : [],
    };
  }

  const resolvedGran = ag.granularity || wbResolveGranularity(winKey, granKey);
  const wb = adaptWbSlice(wbSummary, winKey, resolvedGran);

  const input = Number(ag.input_tokens || 0) + wb.input_tokens;
  const cache = Number(ag.cache_read_tokens || 0) + wb.cache_read_tokens;
  const output = Number(ag.output_tokens || 0) + wb.output_tokens;
  const total = input + cache + output;
  const hitDen = input + cache;

  const bucketMap = new Map();
  const isDayOrMonth = resolvedGran === "day" || resolvedGran === "month";
  const addBucket = (src) => {
    const k = isDayOrMonth
      ? (src.full_label || src.label || "")
      : (Number(src.ts || 0) > 0 ? String(Math.round(Number(src.ts))) : (src.full_label || src.label || ""));
    if (!k) return;
    let b = bucketMap.get(k);
    if (!b) {
      b = {
        ts: Number(src.ts || 0),
        label: src.label || "",
        full_label: src.full_label || src.label || "",
        input_tokens: 0,
        cache_read_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        equiv_usd: 0,
        wb_credits: 0,
      };
      bucketMap.set(k, b);
    }
    if (!b.ts && src.ts) b.ts = Number(src.ts);
    b.input_tokens += Number(src.input_tokens || 0);
    b.cache_read_tokens += Number(src.cache_read_tokens || 0);
    b.output_tokens += Number(src.output_tokens || 0);
    b.total_tokens += Number(src.total_tokens || 0);
    b.equiv_usd += Number(src.equiv_usd || 0);
    b.wb_credits += Number(src.wb_credits || 0);
  };
  (Array.isArray(ag.series) ? ag.series : []).forEach(addBucket);
  wb.series.forEach(addBucket);

  const series = [...bucketMap.values()]
    .sort((a, b) => isDayOrMonth
      ? String(a.full_label || "").localeCompare(String(b.full_label || ""))
      : (a.ts - b.ts))
    .map((b) => {
      const den = b.input_tokens + b.cache_read_tokens;
      return { ...b, cache_hit_pct: den > 0 ? (b.cache_read_tokens / den) * 100 : 0 };
    });

  const sessions = [
    ...(Array.isArray(ag.sessions) ? ag.sessions : []),
    ...wb.sessions,
  ].sort((a, b) => {
    const aBusy = isBusyWorkState(a.work_state) || (!a.work_state && a.is_active) ? 1 : 0;
    const bBusy = isBusyWorkState(b.work_state) || (!b.work_state && b.is_active) ? 1 : 0;
    if (aBusy !== bBusy) return bBusy - aBusy;
    return Number(b.last_ts || 0) - Number(a.last_ts || 0);
  });

  const modelTotal = (m) => Number(m.total_tokens || (Number(m.input_tokens || 0) + Number(m.cache_read_tokens || 0) + Number(m.output_tokens || 0)));
  const gemModels = (latestGemSync && Number(latestGemSync.total_turns || 0) > 0)
    ? adaptGeminiSlice(latestGemSync, winKey, granKey).models
    : [];
  const models = [
    ...(Array.isArray(ag.models) ? ag.models : []),
    ...wb.models,
    ...gemModels,
  ].sort((a, b) => (Number(b.equiv_usd || 0) - Number(a.equiv_usd || 0)) || (modelTotal(b) - modelTotal(a)));

  const turnDetails = [
    ...(Array.isArray(ag.turn_details) ? ag.turn_details : []),
    ...wb.turn_details,
  ].sort((a, b) => Number(b.ts || 0) - Number(a.ts || 0));

  return {
    ...ag,
    pool: "all",
    window: ag.window || winKey,
    granularity: resolvedGran,
    cycle_aligned: false,
    has_data: Boolean(ag.has_data) || wb.has_data,
    input_tokens: input,
    cache_read_tokens: cache,
    output_tokens: output,
    total_tokens: total,
    cache_hit_pct: hitDen > 0 ? (cache / hitDen) * 100 : 0,
    cache_drop_count: Number(ag.cache_drop_count || 0) + wb.cache_drop_count,
    turns: Number(ag.turns || 0) + wb.turns,
    active_secs: Number(ag.active_secs || 0) + Number(wb.active_secs || 0),
    equiv_usd: Number(ag.equiv_usd || 0) + wb.equiv_usd,
    wb_credits: wb.wb_credits,
    task_count: Number(ag.task_count || 0) + wb.task_count,
    series,
    sessions,
    models,
    turn_details: turnDetails,
  };
}

function fmtWbShort(v) {
  const n = Number(v || 0);
  if (!Number.isFinite(n)) return "0";
  return Math.abs(n - Math.round(n)) < 0.05 ? String(Math.round(n)) : n.toFixed(1);
}

function wbBillingMd(ts) {
  if (!ts) return "";
  const d = new Date(ts * 1000);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n) => String(n).padStart(2, "0");
  return `${pad(d.getMonth() + 1)}/${pad(d.getDate())}`;
}

function wbBillingDate(ts) {
  if (!ts) return "";
  const d = new Date(ts * 1000);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n) => String(n).padStart(2, "0");
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function wbBillingDaysLeft(ts, isReset = false) {
  if (!ts) return "";
  const days = Math.ceil((ts * 1000 - Date.now()) / 86400000);
  if (days < 0) return isReset ? "即将刷新" : "已过期";
  if (days === 0) return isReset ? "今天刷新" : "今天到期";
  return `还剩 ${days} 天`;
}

function syncWbTabVisibility(enabled, skipRefresh = false) {
  const prev = wbTabEnabled;
  wbTabEnabled = Boolean(enabled);
  const tab = document.getElementById("poolTabWb");
  if (tab) tab.style.display = wbTabEnabled ? "" : "none";
  if (!wbTabEnabled && activePool === "wb") {
    activePool = "all";
    document.querySelectorAll("#poolTabs .seg-btn").forEach((b) => b.classList.toggle("active", b.dataset.pool === "all"));
    syncWinTabsState();
    refreshInsights();
    return;
  }
  if (!skipRefresh && prev !== wbTabEnabled && activePool === "all" && latestUnified) {
    scheduleRefreshInsights(50);
  }
}

function renderActiveTab(d) {
  saveMountedScrollPositions();
  const hint = document.getElementById("subHint");
  const privBtn = document.getElementById("btnPrivacyToggle");
  if (activeTab === "flow") {
    hint.textContent = activePool === "wb"
      ? "左池余额与积分 · 中栏会话 · 右侧模型拆解"
      : "左池筛选 · 中栏聚光聚焦 · 右侧实例分叉";
    if (privBtn) {
      privBtn.style.display = "inline-flex";
      privBtn.textContent = hideTitles ? "显示任务标题" : "隐藏任务标题";
    }
    renderFlowTab(d);
  } else if (activeTab === "models") {
    hint.textContent = "点击模型行左侧箭头展开逐轮明细（未命中 · 缓存命中 · 输出）";
    if (privBtn) privBtn.style.display = "none";
    renderModelsTab(d);
  } else if (activeTab === "estimate") {
    hint.textContent = activePool === "wb"
      ? "积分池三项费率、实测倍率与各档位可用 Token 上限"
      : (activePool === "gem"
          ? "基于云端对话与思考文本估算"
          : "基于三项独立回归的每 1M Token 消耗与 5h/7d 容量预估");
    if (privBtn) privBtn.style.display = "none";
    renderEstimateTab(d);
  } else {
    hint.textContent = activePool === "wb"
      ? "每日每模型实测倍率折线与官方标称对比 · 防隐性涨价监控"
      : (activePool === "gem"
          ? ""
          : "实测美元容量与模型等效容量按天走势");
    if (privBtn) privBtn.style.display = "none";
    renderHistoryTab(d);
  }
  updateBackTopButton();
}

function applyUnifiedRender() {
  const unified = buildUnifiedInsights(latestInsights, latestWbSummary, activePool, activeWin, activeGran);
  latestUnified = unified;
  renderKPIs(unified);
  renderRatioAndLineChart(unified);
  renderActiveTab(unified);
}

function scheduleRefreshInsights(delayMs = 400) {
  clearTimeout(refreshDebounceTimer);
  refreshDebounceTimer = setTimeout(() => {
    refreshDebounceTimer = 0;
    refreshInsights();
  }, delayMs);
}

let insightsInFlight = false;
let insightsPending = false;
let insightsReqSeq = 0;

async function refreshInsights() {
  if (!window.__TAURI__) return;
  if (insightsInFlight) {
    insightsPending = true;
    return;
  }
  insightsInFlight = true;
  const seq = ++insightsReqSeq;
  const reqPool = activePool;
  try {
    if (reqPool === "gem") {
      const gSync = await invoke("get_gemini_sync_summary").catch(() => null);
      if (seq !== insightsReqSeq || activePool !== "gem") return;
      if (gSync) {
        latestGemSync = gSync;
        syncGemTabVisibility(Boolean(latestConfig?.gemini_sync_enabled || gSync.enabled), gSync.total_turns, true);
      }
      applyUnifiedRender();
      return;
    }
    if (reqPool === "wb") {
      const [summary, billing] = await Promise.all([
        invoke("get_workbuddy_summary"),
        invoke("get_wb_billing").catch(() => null),
      ]);
      if (seq !== insightsReqSeq || activePool !== "wb") return;
      latestWbSummary = summary;
      if (billing) latestWbBilling = billing;
      applyUnifiedRender();
      return;
    }
    if (reqPool === "all" && wbTabEnabled) {
      const [insRes, wbRes, billRes] = await Promise.allSettled([
        invoke("get_insights_data", { pool: reqPool, window: activeWin, granularity: activeGran }),
        invoke("get_workbuddy_summary"),
        invoke("get_wb_billing"),
      ]);
      if (seq !== insightsReqSeq || activePool !== reqPool) return;
      if (insRes.status === "fulfilled" && insRes.value) latestInsights = insRes.value;
      if (wbRes.status === "fulfilled" && wbRes.value) latestWbSummary = wbRes.value;
      if (billRes.status === "fulfilled" && billRes.value) latestWbBilling = billRes.value;
      applyUnifiedRender();
      return;
    }
    const data = await invoke("get_insights_data", {
      pool: reqPool,
      window: activeWin,
      granularity: activeGran,
    });
    if (seq !== insightsReqSeq || activePool !== reqPool) return;
    latestInsights = data;
    applyUnifiedRender();
  } catch (_) {
  } finally {
    insightsInFlight = false;
    if (insightsPending) {
      insightsPending = false;
      refreshInsights();
    }
  }
}

function renderPricingModal(pricing) {
  if (!pricing) return;
  latestPricing = pricing;
  if (pricing.fx_rates) {
    setCurrencyState(undefined, pricing.fx_rates);
  }
  const curState = getCurrencyState();
  const activeRatePill = curState.currencyMode === "auto" ? "AUTO" : curState.currency;
  document.querySelectorAll("#rateCurrencyTabs .seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.ratecur === activeRatePill);
  });
  document.querySelectorAll("#rateModalSubTabs .seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.ratesub === rateModalSubTab);
  });
  document.querySelectorAll("#rateFxBaseTabs .seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.fxbase === rateFxBaseCur);
  });
  const apiPane = document.getElementById("rateApiPane");
  const packPane = document.getElementById("ratePackPane");
  const fxPane = document.getElementById("rateFxPane");
  if (apiPane) apiPane.style.display = rateModalSubTab === "api" ? "" : "none";
  if (packPane) packPane.style.display = rateModalSubTab === "packs" ? "" : "none";
  if (fxPane) fxPane.style.display = rateModalSubTab === "fx" ? "" : "none";

  const metaEl = document.getElementById("rateMetaTxt");
  if (metaEl) {
    if (rateModalSubTab === "fx") {
      const fxUpd = pricing.fx_updated_at > 0
        ? new Date(pricing.fx_updated_at * 1000).toLocaleString()
        : "内置兜底";
      metaEl.textContent = `${pricing.fx_source || "内置参考汇率"} · 更新于 ${fxUpd}`;
    } else if (rateModalSubTab === "packs") {
      const packsList = Array.isArray(pricing.credit_packs) ? pricing.credit_packs : [];
      const firstDate = packsList.map((p) => String(p.updated_at || "").trim()).find(Boolean) || "内置基准";
      metaEl.textContent = `平台官方积分包基准 · 核对于 ${firstDate}`;
    } else {
      const upd = pricing.updated_at > 0
        ? new Date(pricing.updated_at * 1000).toLocaleString()
        : "内置参考单价";
      const hasOfficialOk = Array.isArray(pricing.official_sources) && pricing.official_sources.some((s) => s && s.ok);
      const shortSrc = hasOfficialOk ? "官方优先" : "聚合参考";
      metaEl.textContent = `${shortSrc} · 更新于 ${upd}`;
      metaEl.title = `${pricing.source || "LiteLLM"} · 更新于 ${upd}`;
    }
  }
  const footLinks = document.getElementById("rateFootLinks");
  const footHint = document.getElementById("rateFootHint");
  if (footLinks) {
    if (rateModalSubTab === "packs") {
      const firstUrl = (Array.isArray(pricing.credit_packs) ? pricing.credit_packs : [])
        .map((p) => String(p.source_url || "").trim())
        .find(Boolean) || "https://www.workbuddy.ai/";
      footLinks.innerHTML = `<button type="button" class="tool-btn" data-ext-url="${esc(firstUrl)}">WorkBuddy 官方计费说明</button>`;
      if (footHint) footHint.textContent = "每平台仅列 1 行标准加量包";
    } else if (rateModalSubTab === "fx") {
      footLinks.innerHTML = `<button type="button" class="tool-btn" data-ext-url="https://www.exchangerate-api.com/">ExchangeRate-API (open.er-api.com)</button>`;
      if (footHint) footHint.textContent = "实时汇率失败时保留上次成功值";
    } else {
      const offList = Array.isArray(pricing.official_sources) && pricing.official_sources.length > 0
        ? pricing.official_sources
        : [{
            provider: "google",
            name: "Google AI Studio 官方定价",
            url: "https://aistudio.google.com/docs/pricing",
            ok: false,
            models_count: 0,
            fallback_note: "尚未同步 Google AI Studio 官方定价，当前使用后续聚合/内置参考价",
          }];
      const offButtons = offList.map((src) => {
        const shortName = String(src.name || "官方定价").replace(/\s*定价$/, "");
        const badge = src.ok
          ? `<span style="color:var(--c-ok-txt);margin-left:3px;">✓ ${Number(src.models_count || 0)}</span>`
          : `<span style="color:var(--c-warn-txt);margin-left:3px;" title="${esc(src.fallback_note || "官方定价获取失败，当前使用后续聚合/内置参考价")}">⚠ 降级</span>`;
        return `<button type="button" class="tool-btn" style="padding:2px 7px;white-space:nowrap;" data-ext-url="${esc(src.url || "https://aistudio.google.com/docs/pricing")}">${esc(shortName)}${badge}</button>`;
      });
      footLinks.innerHTML = [
        ...offButtons,
        `<button type="button" class="tool-btn" style="padding:2px 7px;white-space:nowrap;" data-ext-url="https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json">LiteLLM</button>`,
        `<button type="button" class="tool-btn" style="padding:2px 7px;white-space:nowrap;" data-ext-url="https://openrouter.ai/models">OpenRouter</button>`,
      ].join("");
      if (footHint) {
        footHint.textContent = "单位: $/1M Tokens · 官方优先";
        footHint.style.whiteSpace = "nowrap";
        footHint.style.flexShrink = "0";
      }
    }
  }

  const rawList = Array.isArray(pricing.prices) ? pricing.prices : [];
  const vendorOrder = VENDOR_ORDER;
  const vendorCounts = new Map();
  rawList.forEach((p) => {
    const v = classifyModelVendor(p.model_key, p.display_name);
    vendorCounts.set(v, (vendorCounts.get(v) || 0) + 1);
  });
  const presentVendors = vendorOrder.filter((v) => (vendorCounts.get(v) || 0) > 0);
  if (rateVendorFilter !== "all" && !presentVendors.includes(rateVendorFilter)) {
    rateVendorFilter = "all";
  }

  const vendorTabsEl = document.getElementById("rateVendorTabs");
  if (vendorTabsEl) {
    vendorTabsEl.innerHTML = [
      `<button type="button" class="seg-btn ${rateVendorFilter === "all" ? "active" : ""}" data-ratevendor="all">全部 (${rawList.length})</button>`,
      ...presentVendors.map((v) => `<button type="button" class="seg-btn ${rateVendorFilter === v ? "active" : ""}" data-ratevendor="${esc(v)}">${esc(v)} (${vendorCounts.get(v) || 0})</button>`),
    ].join("");
  }

  const q = rateFilterText.trim().toLowerCase();
  const list = rawList.filter((p) => {
    if (rateVendorFilter !== "all" && classifyModelVendor(p.model_key, p.display_name) !== rateVendorFilter) return false;
    if (q && !(p.display_name || "").toLowerCase().includes(q) && !(p.model_key || "").toLowerCase().includes(q)) return false;
    return true;
  });

  const tbody = document.getElementById("rateTbody");
  tbody.innerHTML = list.length === 0
    ? `<tr><td colspan="5" style="text-align:center;color:var(--text-muted);padding:18px;">暂无匹配的模型费率</td></tr>`
    : list.map((p) => {
      const vendor = classifyModelVendor(p.model_key, p.display_name);
      const isFree = p.pool === "free";
      const inp = Number(p.input_per_m || 0);
      const cr = Number(p.cache_read_per_m || 0);
      const out = Number(p.output_per_m || 0);
      const hasPrice = inp > 0 || out > 0;
      const cellOrEmpty = (val, dec) => {
        if (isFree) return `<span style="color:var(--c-ok-txt);">免费</span>`;
        if (!hasPrice) return `<span style="color:var(--text-muted);">暂无公开价</span>`;
        return formatMoney(val, { decimals: dec, jpyDecimals: dec >= 3 ? 2 : 1 });
      };
      return `
      <tr>
        <td title="${esc(p.model_key)}">${esc(p.display_name || p.model_key)}</td>
        <td>${esc(vendor)}</td>
        <td>${cellOrEmpty(inp, 2)}</td>
        <td>${cellOrEmpty(cr, 3)}</td>
        <td>${cellOrEmpty(out, 2)}</td>
      </tr>
    `;
    }).join("");

  const packTbody = document.getElementById("ratePackTbody");
  const packs = Array.isArray(pricing.credit_packs) ? pricing.credit_packs : [];
  if (packTbody) {
    packTbody.innerHTML = packs.length === 0
      ? `<tr><td colspan="6" style="text-align:center;color:var(--text-muted);padding:18px;">暂无积分包参考价</td></tr>`
      : packs.map((pk) => {
        const unitUsd = cnyToUsd(pk.unit_price_cny);
        const rulerTag = pk.is_default_ruler ? ` <span class="fit-badge high">默认标尺</span>` : "";
        return `
          <tr>
            <td>${esc(pk.platform || "WorkBuddy")}</td>
            <td>${esc(pk.name || "")}${rulerTag}</td>
            <td>${Number(pk.credits || 0).toLocaleString()}</td>
            <td>¥${Number(pk.price_cny || 0).toFixed(0)}</td>
            <td><b>${formatMoney(unitUsd, { decimals: 4, jpyDecimals: 2 })}</b>/积分</td>
            <td style="color:var(--text-muted);white-space:nowrap;" title="${esc(`${pk.note || ""}${pk.updated_at ? ` · 核对于 ${pk.updated_at}` : ""}`)}">${esc(pk.note || "")}</td>
          </tr>
        `;
      }).join("");
  }
  const fxTbody = document.getElementById("rateFxTbody");
  if (fxTbody) {
    const names = { USD: "美元 (USD)", CNY: "人民币 (CNY)", JPY: "日元 (JPY)" };
    const syms = { USD: "$", CNY: "¥", JPY: "JP¥" };
    const baseRate = Number(curState.fxRates[rateFxBaseCur] || (rateFxBaseCur === "CNY" ? 7.25 : rateFxBaseCur === "JPY" ? 155 : 1));
    const fmtFx = (code, val) => {
      const d = code === "JPY" ? (val < 1 ? 4 : 2) : (val < 0.05 ? 5 : 4);
      return `${syms[code]}${val.toFixed(d)}`;
    };
    const targets = ["USD", "CNY", "JPY"].filter((c) => c !== rateFxBaseCur);
    fxTbody.innerHTML = targets.map((t) => {
      const tRate = Number(curState.fxRates[t] || (t === "CNY" ? 7.25 : t === "JPY" ? 155 : 1));
      const fwd = tRate / baseRate;
      const rev = baseRate / tRate;
      return `
        <tr>
          <td>${names[t]}</td>
          <td><b>1 ${syms[rateFxBaseCur]} = ${fmtFx(t, fwd)}</b></td>
          <td style="color:var(--text-muted);">1 ${syms[t]} = ${fmtFx(rateFxBaseCur, rev)}</td>
        </tr>
      `;
    }).join("");
  }
  const fxNote = document.getElementById("fxMetaNote");
  if (fxNote) {
    const fxUpd = pricing.fx_updated_at > 0
      ? new Date(pricing.fx_updated_at * 1000).toLocaleString()
      : "内置兜底";
    fxNote.textContent = `汇率来源：${pricing.fx_source || "内置参考汇率"} · 最后成功获取：${fxUpd}（若同步失败将保留上次成功汇率）`;
  }
}

/* ==================== 事件绑定 ==================== */
document.getElementById("poolTabs").addEventListener("click", (e) => {
  const btn = e.target.closest("[data-pool]");
  if (!btn) return;
  activePool = btn.dataset.pool;
  flowPoolHighlight = "all";
  focusedSessionId = "";
  selectedInstanceId = "";
  document.querySelectorAll("#poolTabs .seg-btn").forEach((b) => b.classList.toggle("active", b.dataset.pool === activePool));
  syncWinTabsState();
  refreshInsights();
});

document.getElementById("winTabs").addEventListener("click", (e) => {
  const btn = e.target.closest("[data-win]");
  if (!btn || btn.disabled) return;
  activeWin = btn.dataset.win;
  activeGran = "auto";
  focusedSessionId = "";
  selectedInstanceId = "";
  syncWinTabsState();
  refreshInsights();
});
syncWinTabsState();

document.getElementById("granTabs").addEventListener("click", (e) => {
  const btn = e.target.closest("[data-gran]");
  if (!btn) return;
  activeGran = btn.dataset.gran;
  refreshInsights();
});

document.getElementById("subTabs").addEventListener("click", (e) => {
  const btn = e.target.closest("[data-tab]");
  if (!btn) return;
  saveMountedScrollPositions();
  activeTab = btn.dataset.tab;
  document.querySelectorAll("#subTabs .seg-btn").forEach((b) => b.classList.toggle("active", b.dataset.tab === activeTab));
  if (latestUnified) renderActiveTab(latestUnified);
});

document.getElementById("bottomBody")?.addEventListener("scroll", (e) => {
  const t = e.target;
  if (!t || !t.classList || !t.classList.contains("scroll-y")) return;
  if (t.id === "taskScroll") tabScrollCache.flow_task = t.scrollTop || 0;
  else if (t.id === "dcNodes") tabScrollCache.flow_dc = t.scrollTop || 0;
  else if (t.classList.contains("table-box")) tabScrollCache.models = t.scrollTop || 0;
  else if (t.classList.contains("est-wrap")) tabScrollCache.estimate = t.scrollTop || 0;
  else if (t.classList.contains("cap-wrap")) tabScrollCache.history = t.scrollTop || 0;
  updateBackTopButton();
}, { capture: true, passive: true });

document.getElementById("btnBackTop")?.addEventListener("click", (e) => {
  e.stopPropagation();
  scrollActiveTabToTop();
});

document.getElementById("btnPrivacyToggle").addEventListener("click", () => {
  hideTitles = !hideTitles;
  if (latestUnified && activeTab === "flow") renderActiveTab(latestUnified);
});

const exportPop = document.getElementById("exportPop");
document.getElementById("btnExportMenu").addEventListener("click", (e) => {
  e.stopPropagation();
  exportPop.classList.toggle("open");
});
exportPop.addEventListener("click", async (e) => {
  const btn = e.target.closest("[data-fmt]");
  if (!btn) return;
  exportPop.classList.remove("open");
  try {
    const path = await invoke("export_telemetry_data", { format: btn.dataset.fmt });
    showToast(`已导出：${path}`);
  } catch (err) {
    showToast(typeof err === "string" ? err : "导出失败");
  }
});
document.addEventListener("click", () => exportPop.classList.remove("open"));

const rateModal = document.getElementById("rateModal");
document.getElementById("btnRates").addEventListener("click", async () => {
  rateModal.classList.add("open");
  if (latestPricing) {
    renderPricingModal(latestPricing);
  }
  if (window.__TAURI__) {
    try {
      const fresh = await invoke("get_pricing_info");
      if (fresh) {
        latestPricing = fresh;
        if (rateModal.classList.contains("open")) {
          renderPricingModal(fresh);
        }
      }
    } catch (_) {}
  }
});
document.getElementById("btnCloseModal").addEventListener("click", () => rateModal.classList.remove("open"));
rateModal.addEventListener("click", (e) => {
  if (e.target === rateModal) rateModal.classList.remove("open");
});
document.getElementById("rateVendorTabs")?.addEventListener("click", (e) => {
  const btn = e.target.closest("[data-ratevendor]");
  if (!btn) return;
  rateVendorFilter = btn.dataset.ratevendor || "all";
  if (latestPricing) renderPricingModal(latestPricing);
});
document.getElementById("rateModalSubTabs")?.addEventListener("click", (e) => {
  const btn = e.target.closest("[data-ratesub]");
  if (!btn) return;
  rateModalSubTab = btn.dataset.ratesub || "api";
  if (latestPricing) renderPricingModal(latestPricing);
});
document.getElementById("rateCurrencyTabs")?.addEventListener("click", async (e) => {
  const btn = e.target.closest("[data-ratecur]");
  if (!btn) return;
  const pick = btn.dataset.ratecur || "AUTO";
  let patch;
  if (pick === "AUTO") {
    setCurrencyState(undefined, undefined, { currencyMode: "auto" });
    patch = { currency_mode: "auto" };
  } else {
    setCurrencyState(pick, undefined, { currencyMode: "unified" });
    patch = { currency: pick, currency_mode: "unified" };
  }
  if (latestPricing) renderPricingModal(latestPricing);
  if (latestUnified) applyUnifiedRender();
  if (window.__TAURI__ && latestConfig) {
    try {
      latestConfig = await invoke("save_config", { newConfig: { ...latestConfig, ...patch } });
    } catch (_) {}
  }
});
document.getElementById("rateFxBaseTabs")?.addEventListener("click", (e) => {
  const btn = e.target.closest("[data-fxbase]");
  if (!btn) return;
  rateFxBaseCur = btn.dataset.fxbase || "USD";
  if (latestPricing) renderPricingModal(latestPricing);
});
window.addEventListener("lq-currency-changed", () => {
  if (latestPricing && rateModal?.classList.contains("open")) renderPricingModal(latestPricing);
  if (latestUnified) applyUnifiedRender();
});
document.getElementById("rateSearchInp")?.addEventListener("input", (e) => {
  rateFilterText = e.target.value || "";
  if (latestPricing) renderPricingModal(latestPricing);
});

document.getElementById("btnSyncPricing").addEventListener("click", async () => {
  const btn = document.getElementById("btnSyncPricing");
  btn.disabled = true;
  btn.textContent = "同步中...";
  try {
    const pricing = await invoke("sync_pricing_now");
    renderPricingModal(pricing);
    const failedOfficial = (Array.isArray(pricing?.official_sources) ? pricing.official_sources : [])
      .filter((s) => s && !s.ok)
      .map((s) => s.name || s.provider)
      .filter(Boolean);
    showToast(
      failedOfficial.length > 0
        ? `已同步（${failedOfficial.join("、")} 获取失败，已降级）`
        : "已同步最新费率",
    );
    refreshInsights();
  } catch (err) {
    showToast(typeof err === "string" ? err : "同步失败");
  } finally {
    btn.disabled = false;
    btn.textContent = "同步最新费率";
  }
});

document.getElementById("rateModal")?.addEventListener("click", (e) => {
  const btn = e.target.closest("[data-ext-url]");
  if (!btn) return;
  const url = btn.dataset.extUrl;
  if (url && window.__TAURI__) {
    invoke("open_external_url", { url }).catch((err) => {
      showToast(typeof err === "string" ? err : "打开链接失败");
    });
  }
});

function hideInsightsWindow() {
  rateModal?.classList.remove("open");
  exportPop?.classList.remove("open");
  if (window.__TAURI__) {
    invoke("hide_popup_window", { label: "insights" }).catch(() => {
      getWin()?.hide().catch(() => {});
    });
  } else {
    getWin()?.hide().catch(() => {});
  }
}

document.getElementById("btnClose").addEventListener("click", (e) => {
  e.stopPropagation();
  hideInsightsWindow();
});

window.unpinAllChartTooltips = () => {
  if (typeof window.__unpinMainChartTooltip === "function") window.__unpinMainChartTooltip();
  if (typeof window.__unpinCapChartTooltip === "function") window.__unpinCapChartTooltip();
};

window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    if (rateModal.classList.contains("open")) {
      rateModal.classList.remove("open");
      return;
    }
    if (exportPop.classList.contains("open")) {
      exportPop.classList.remove("open");
      return;
    }
    if (document.querySelector(".chart-tooltip.pinned")) {
      window.unpinAllChartTooltips();
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    hideInsightsWindow();
  }
});

bindScreenshotHotkey({
  getHotkey: () => screenshotHotkey || "Ctrl+Shift+S",
  glass,
  onCaptured: () => showToast("洞察窗口画面已复制到剪贴板"),
});

function startInsightsTimers() {
  if (!refreshPollTimer) {
    refreshPollTimer = setInterval(() => {
      if (!isWindowHidden && document.visibilityState === "visible") {
        refreshInsights();
      }
    }, 10_000);
  }
  if (!liveSecsTimer) {
    liveSecsTimer = setInterval(() => {
      if (isWindowHidden || document.visibilityState !== "visible" || activeTab !== "flow") return;
      document.querySelectorAll("#bottomBody [data-live-secs]").forEach((el) => {
        const cur = Number(el.dataset.liveSecs || 0);
        const next = Number.isFinite(cur) ? cur + 1 : 1;
        el.dataset.liveSecs = String(next);
        const prefix = el.dataset.livePrefix || "";
        const label = el.dataset.liveLabel || "";
        el.textContent = `${prefix}${label} ${next}s`;
      });
    }, 1000);
  }
}

function stopInsightsTimers() {
  if (refreshPollTimer) {
    clearInterval(refreshPollTimer);
    refreshPollTimer = 0;
  }
  if (liveSecsTimer) {
    clearInterval(liveSecsTimer);
    liveSecsTimer = 0;
  }
  if (refreshDebounceTimer) {
    clearTimeout(refreshDebounceTimer);
    refreshDebounceTimer = 0;
  }
  stopFlowFiberAnim();
}

const rerenderChartsForTheme = () => {
  if (!latestUnified || isWindowHidden) return;
  renderRatioAndLineChart(latestUnified);
  renderActiveTab(latestUnified);
};

bindThemeSync({
  onConfig: (cfg) => {
    if (cfg?.screenshot_hotkey?.trim()) {
      screenshotHotkey = cfg.screenshot_hotkey.trim();
    }
    if (cfg?.window_material) {
      currentMaterial = window.applyWindowMaterial(cfg.window_material, glass);
    }
    if (cfg) {
      glass?.setColorScheme(cfg.color_scheme || "system");
      if (typeof cfg.show_workbuddy === "boolean") {
        syncWbTabVisibility(cfg.show_workbuddy);
      }
    }
    requestAnimationFrame(rerenderChartsForTheme);
  },
  onMaterial: (mat) => {
    currentMaterial = window.applyWindowMaterial(mat, glass);
    requestAnimationFrame(rerenderChartsForTheme);
  },
  onTheme: () => {
    requestAnimationFrame(rerenderChartsForTheme);
  },
});

if (window.__TAURI__) {
  listen("quota-updated", (e) => {
    if (e.payload) {
      latestSnap = e.payload;
    }
    if (!isWindowHidden) scheduleRefreshInsights(300);
  });
  listen("work-status-updated", (e) => {
    if (e.payload) latestWorkSummary = e.payload;
    if (!isWindowHidden) scheduleRefreshInsights(400);
  });
  listen("telemetry-updated", () => {
    if (!isWindowHidden) scheduleRefreshInsights(250);
  });
  listen("pricing-updated", (e) => {
    if (e.payload) {
      latestPricing = e.payload;
      if (e.payload.fx_rates) setCurrencyState(undefined, e.payload.fx_rates);
      if (rateModal?.classList.contains("open")) renderPricingModal(e.payload);
      if (latestUnified) applyUnifiedRender();
    }
  });
  listen("workbuddy-updated", (e) => {
    if (!e.payload) return;
    latestWbSummary = e.payload;
    if (!isWindowHidden && (activePool === "wb" || (activePool === "all" && wbTabEnabled))) {
      applyUnifiedRender();
    }
  });
  listen("wb-billing-updated", (e) => {
    if (!e.payload) return;
    latestWbBilling = e.payload;
    if (!isWindowHidden && (activePool === "wb" || (activePool === "all" && wbTabEnabled))) {
      applyUnifiedRender();
    }
  });
  listen("gemini-sync-updated", (e) => {
    if (!e.payload) return;
    latestGemSync = e.payload;
    syncGemTabVisibility(Boolean(latestConfig?.gemini_sync_enabled || e.payload.enabled), e.payload.total_turns, true);
    if (!isWindowHidden && (activePool === "gem" || activePool === "all")) {
      applyUnifiedRender();
    }
  });
  listen("config_updated", (e) => {
    if (!e.payload) return;
    latestConfig = e.payload;
    if (!isWindowHidden) applyUnifiedRender();
  });

  async function loadInsightsBootData() {
    const reqPool = activePool;
    const [cfgRes, snapRes, insRes, workRes, wbRes, wbBillRes, gemSyncRes, priceRes] = await Promise.allSettled([
      invoke("get_config"),
      invoke("get_quota_snapshot"),
      (reqPool === "wb" || reqPool === "gem")
        ? Promise.resolve(null)
        : invoke("get_insights_data", { pool: reqPool, window: activeWin, granularity: activeGran }),
      invoke("get_live_work_summary"),
      invoke("get_workbuddy_summary"),
      invoke("get_wb_billing"),
      invoke("get_gemini_sync_summary"),
      latestPricing ? Promise.resolve(latestPricing) : invoke("get_pricing_info"),
    ]);
    if (gemSyncRes.status === "fulfilled" && gemSyncRes.value) {
      latestGemSync = gemSyncRes.value;
    }
    if (priceRes.status === "fulfilled" && priceRes.value) {
      latestPricing = priceRes.value;
      if (priceRes.value.fx_rates) setCurrencyState(undefined, priceRes.value.fx_rates);
    }
    if (wbRes.status === "fulfilled" && wbRes.value) {
      latestWbSummary = wbRes.value;
    }
    if (wbBillRes.status === "fulfilled" && wbBillRes.value) {
      latestWbBilling = wbBillRes.value;
    }
    if (workRes.status === "fulfilled" && workRes.value) {
      latestWorkSummary = workRes.value;
    }
    if (cfgRes.status === "fulfilled" && cfgRes.value) {
      latestConfig = cfgRes.value;
      setCurrencyState(cfgRes.value.currency || "USD", undefined, {
        currencyMode: cfgRes.value.currency_mode || "auto",
        sourceCurrencies: cfgRes.value.source_currencies,
      });
      if (cfgRes.value.screenshot_hotkey?.trim()) {
        screenshotHotkey = cfgRes.value.screenshot_hotkey.trim();
      }
      if (cfgRes.value.window_material) {
        currentMaterial = window.applyWindowMaterial(cfgRes.value.window_material, glass);
      }
      glass?.setColorScheme(cfgRes.value.color_scheme || "system");
      syncWbTabVisibility(Boolean(cfgRes.value.show_workbuddy), true);
      syncGemTabVisibility(Boolean(cfgRes.value.gemini_sync_enabled), Number(latestGemSync?.total_turns || 0), true);
    }
    if (snapRes.status === "fulfilled" && snapRes.value) {
      latestSnap = snapRes.value;
    }
    if (insRes.status === "fulfilled" && insRes.value) {
      latestInsights = insRes.value;
    }
    if (latestInsights || latestWbSummary) {
      applyUnifiedRender();
    }
  }

  listenWin("window-hidden", () => {
    isWindowHidden = true;
    reopenSeq++;
    rateModal?.classList.remove("open");
    exportPop?.classList.remove("open");
    unpinAllChartTooltips?.();
    stopInsightsTimers();
    glass?.pause();
  });

  listenWin("window-reopen", async () => {
    const seq = ++reopenSeq;
    isWindowHidden = false;
    await loadInsightsBootData();
    if (isWindowHidden || seq !== reopenSeq) return;
    startInsightsTimers();
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    if (isWindowHidden || seq !== reopenSeq) return;
    try {
      await glass?.resume();
    } catch (_) {}
    if (isWindowHidden || seq !== reopenSeq) return;
    invoke("reveal_insights_window", { height: 640 }).catch(() => {
      getWin()?.show().catch(() => {});
    });
    requestAnimationFrame(rerenderChartsForTheme);
  });

  let resizeTimer = 0;
  let resizeRaf = 0;
  window.addEventListener("resize", () => {
    if (isWindowHidden) return;
    if (resizeTimer) clearTimeout(resizeTimer);
    resizeTimer = setTimeout(() => {
      resizeTimer = 0;
      if (isWindowHidden) return;
      if (resizeRaf) cancelAnimationFrame(resizeRaf);
      resizeRaf = requestAnimationFrame(() => {
        resizeRaf = 0;
        rerenderChartsForTheme();
      });
    }, 120);
  });

  (async () => {
    await loadInsightsBootData();
    if (isWindowHidden) {
      stopInsightsTimers();
      glass?.pause();
      return;
    }
    startInsightsTimers();
    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    if (isWindowHidden) {
      stopInsightsTimers();
      glass?.pause();
      return;
    }
    try {
      await glass?.resume();
    } catch (_) {}
    if (isWindowHidden) {
      stopInsightsTimers();
      glass?.pause();
      return;
    }
    await invoke("reveal_insights_window", { height: 640 }).catch(() => {});
    requestAnimationFrame(rerenderChartsForTheme);
  })();
}
