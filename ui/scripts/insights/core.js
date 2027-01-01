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
  if (v >= 999_500) return `${(v / 1_000_000).toFixed(1)}M`;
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
    || workState === "net_retry"
    || workState === "error_retrying"
    || workState === "possibly_stalled"
    || workState === "stalled"
    || workState === "rate_limited";
}

function stateLedClass(workState, fallbackActive = false) {
  if (
    workState === "waiting_input"
    || workState === "waiting_approval"
    || workState === "net_retry"
    || workState === "error_retrying"
    || workState === "possibly_stalled"
  ) {
    return "wait";
  }
  if (workState === "stalled" || workState === "rate_limited") {
    return "warn";
  }
  if (workState === "running") return "run";
  if (workState === "just_done") return "done";
  if (workState === "idle" || workState === "aborted") return "idle";
  return fallbackActive ? "run" : "idle";
}

function statePillClass(workState) {
  if (
    workState === "waiting_input"
    || workState === "waiting_approval"
    || workState === "net_retry"
    || workState === "error_retrying"
    || workState === "possibly_stalled"
  ) {
    return "wait";
  }
  if (workState === "stalled" || workState === "rate_limited") {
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

function getPoolQuotaMetrics(poolId, nowMs = Date.now()) {
  const src = latestSnap?.sources?.find((s) => s.id === poolId);
  const hasCur = Boolean(src && src.has_data && src.cur !== null && src.cur !== undefined);
  const hasWk = Boolean(src && src.has_weekly && src.has_data && src.wk !== null && src.wk !== undefined);
  const rawCurTs = Number(src?.cur_reset_ts);
  const rawWkTs = Number(src?.wk_reset_ts);
  const curResetTs = Number.isFinite(rawCurTs) && rawCurTs > 0 ? rawCurTs : null;
  const wkResetTs = Number.isFinite(rawWkTs) && rawWkTs > 0 ? rawWkTs : null;
  return {
    cur: hasCur ? Number(src.cur) : null,
    curExh: Boolean(src?.cur_exhausted),
    curResetTs,
    curReset: window.LQCommon.formatResetCountdown(curResetTs, src?.cur_reset, nowMs),
    wk: hasWk ? Number(src.wk) : null,
    wkExh: Boolean(src?.wk_exhausted),
    wkResetTs,
    wkReset: window.LQCommon.formatResetCountdown(wkResetTs, src?.wk_reset, nowMs),
  };
}

function refreshInsightsLiveCountdowns(nowMs = Date.now()) {
  if (!latestSnap) return;
  document.querySelectorAll("[data-live-reset-pool]").forEach((el) => {
    const poolId = el.getAttribute("data-live-reset-pool");
    if (!poolId) return;
    const qm = getPoolQuotaMetrics(poolId, nowMs);
    const titleKind = el.getAttribute("data-live-reset-title");
    if (titleKind === "cur") {
      el.title = `5h 重置 ${qm.curReset}`;
    } else if (titleKind === "wk") {
      el.title = `7d 重置 ${qm.wkReset}`;
    }
    const textKind = el.getAttribute("data-live-reset-text");
    if (textKind === "cur") {
      el.textContent = `重置 ${qm.curReset}`;
    } else if (textKind === "wk") {
      el.textContent = `重置 ${qm.wkReset}`;
    }
    if (el.hasAttribute("data-live-reset-soonest")) {
      el.textContent = window.LQCommon.pickSoonestResetWindow(qm, poolId, nowMs).text;
    }
  });
}

setInterval(() => {
  if (typeof document !== "undefined" && document.hidden) return;
  refreshInsightsLiveCountdowns();
}, 15000);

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
      lbl: isGemOnly || (gemEstTotal && !d.total_tokens) ? "估算 Token" : gemEstTotal ? "实测 Token" : "总 Token",
      val: fmtTok(d?.total_tokens || gemEstTotal),
      cls: "",
      tip: gemCardTip,
      sub: isGemOnly || (gemEstTotal && !d.total_tokens)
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
  if (activePool === "codex") {
    cards[2] = { lbl: "模型调用", val: Number(d.turns).toLocaleString(), cls: "",
      sub: `${d.turn_count == null ? "" : d.turn_count + " 轮 · "}${d.task_count} 个主任务 · ${d.pool_badges.codex.running_count ? d.pool_badges.codex.running_count+" 运行中" : d.pool_badges.codex.just_done_count ? "已完成" : "空闲"}` };
    const missing = d.models.reduce((sum,m)=>sum+(m.unpriced||0),0);
    if (missing && missing === d.turns) cards[3].val = "缺价";
    cards[3].sub = missing ? `${missing} 次缺价 · 只计已定价调用` : "按 API 公开价折算";
    if (latestCodexLocal?.skipped) cards[2].sub += " · 部分不可读";
  } else if (activePool === "all" && d.pool_badges?.codex) {
    cards[2].sub = `${d.turns} 条用量记录 · ${d.task_count} 个任务`;
    const missing = d.models.reduce((n, m) => n + (m.unpriced || 0), 0);
    cards[3].sub = missing ? `${missing} 次缺价未计入 · 仅计已定价调用` : "仅按已定价调用折算";
    if (missing && !d.equiv_usd && missing === d.turns) cards[3].val = "缺价";
  }
  if (isGemOnly && !d?.equiv_usd) {
    cards[3].val = "未提供";
    cards[3].sub = "仅估算可见文本，费用未计入";
  }
  grid.innerHTML = cards.map((c) => `
    <div class="kpi-card"${c.tip || ""}>
      <div class="kpi-lbl">${c.lbl}</div>
      <div class="kpi-val ${c.cls}">${c.val}</div>
      <div class="kpi-sub" title="${esc(c.sub)}">${c.sub}</div>
    </div>
  `).join("");
}

function syncWinTabsState() {
  const isCodex = activePool === "codex";
  const available = w => isCodex ? codexCycleStart(w) != null : !["all", "wb", "gem"].includes(activePool);
  if (activeWin.startsWith("cycle_") && !available(activeWin)) activeWin = activeWin.slice(6);
  const sep = document.querySelector("#winTabs .seg-sep");
  if (sep) sep.style.display = !available("cycle_5h") && !available("cycle_7d") ? "none" : "";
  document.querySelectorAll("#winTabs .seg-btn").forEach((b) => {
    const w = b.dataset.win;
    if (w === "cycle_5h" || w === "cycle_7d") {
      b.disabled = !available(w);
      b.style.display = b.disabled ? "none" : "";
      b.title = b.disabled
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
  if (typeof window !== "undefined" && window.LQTooltip?.positionChartTooltip) {
    return window.LQTooltip.positionChartTooltip(ttEl, anchorX, anchorY, containerW, containerH);
  }
  return { left: 4, top: 4 };
}



function renderActiveTab(d) {
  if (activePool==="all" && isAnalysis(activeTab)) restoreAllTab();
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
    hint.textContent = "展开查看明细 · 未命中、缓存命中与输出";
    if (privBtn) privBtn.style.display = "none";
    if (activePool === "codex") hint.textContent = "展开查看调用明细 · 推理已计入输出";
    renderModelsTab(d);
  } else if (activeTab === "estimate") {
    hint.textContent = activePool === "wb"
      ? "积分池三项费率、实测倍率与各档位可用 Token 上限"
      : (activePool === "gem"
          ? "基于云端对话与思考文本估算"
          : "按周期估算满池容量与每百万 Token 消耗");
    if (privBtn) privBtn.style.display = "none";
    renderEstimateTab(d);
  } else {
    hint.textContent = activePool === "wb"
      ? "每日每模型实测倍率折线与官方标称对比 · 防隐性涨价监控"
      : (activePool === "gem"
          ? ""
          : "按天对比满池容量 · 点击图例可切换曲线");
    if (privBtn) privBtn.style.display = "none";
    if (activePool === "codex") {
      renderCodexHistory(d);
    } else renderHistoryTab(d);
  }
  updateBackTopButton();
}

function applyUnifiedRender() {
  if (activePool === "codex") syncWinTabsState();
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
    if (reqPool === "codex" || reqPool === "all") await refreshCodexLocal();
    if (activePool !== reqPool) return;
    if (reqPool === "codex") {
      applyUnifiedRender();
      return;
    }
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



/* ==================== 事件绑定 ==================== */
const analysisPicker = document.getElementById("analysisPicker");
let allReturnTab = "flow";
let lastAnalysisPool = "";
try { lastAnalysisPool = localStorage.getItem("lq.insights.lastAnalysisPool") || ""; } catch {}
const isAnalysis = tab => tab === "history" || tab === "estimate";
function updateTab(tab) {
  activeTab=tab;
  document.querySelectorAll("#subTabs [data-tab]").forEach(b=>b.classList.toggle("active",b.dataset.tab===tab));
  if (activePool==="all" && !isAnalysis(tab)) allReturnTab=tab;
  if (isAnalysis(tab) && activePool!=="all" && enabledAnalysisButtons().some(b=>b.dataset.pool===activePool) && lastAnalysisPool!==activePool) {
    lastAnalysisPool=activePool;
    try { localStorage.setItem("lq.insights.lastAnalysisPool",activePool); } catch {}
  }
}
function restoreAllTab() {
  analysisPicker.hidden=true;
  if (isAnalysis(activeTab)) updateTab(allReturnTab);
  syncWinTabsState();
}
function enabledAnalysisButtons() {
  const flags={ag_gem:"show_ag_gemini",ag_cg:"show_ag_cg",codex:"show_codex",wb:"show_workbuddy",gem:"show_gemini"};
  return [...document.querySelectorAll("#poolTabs [data-pool]")].filter(b=>{
    const k=b.dataset.pool;
    if (!flags[k] || b.style.display==="none" || b.disabled) return false;
    if (k==="gem") return latestConfig?.gemini_sync_enabled || latestConfig?.show_gemini!==false;
    if (latestConfig?.[flags[k]]===false) return false;
    return k==="wb" || !latestSnap || latestSnap.sources?.some(s=>s.id===k);
  });
}
function openAnalysis(tab, pool) {
  analysisPicker.hidden=true;
  if (!enabledAnalysisButtons().some(b=>b.dataset.pool===pool)) return showToast("该来源已停用，请重新选择");
  saveMountedScrollPositions();
  selectInsightsPool(pool,true);
  updateTab(tab);
  document.getElementById("bottomBody").replaceChildren();
  if (pool==="codex") applyUnifiedRender();
  refreshInsights();
}
function chooseAnalysisPool(btn) {
  const choices=enabledAnalysisButtons();
  if (!choices.length) return showToast("暂无可分析的额度池，请先启用数据源");
  const last=choices.find(b=>b.dataset.pool===lastAnalysisPool);
  if (last || choices.length===1) return openAnalysis(btn.dataset.tab,(last||choices[0]).dataset.pool);
  if (!analysisPicker.hidden && analysisPicker.dataset.tab===btn.dataset.tab) {
    analysisPicker.hidden=true;
    return;
  }
  analysisPicker.dataset.tab=btn.dataset.tab;
  analysisPicker.replaceChildren(...choices.map(src=>{
    const option=document.createElement("button");
    option.type="button";
    option.dataset.choice=src.dataset.pool;
    option.innerHTML=src.innerHTML;
    option.onclick=()=>openAnalysis(btn.dataset.tab,src.dataset.pool);
    return option;
  }));
  analysisPicker.hidden=false;
  const rect=btn.getBoundingClientRect();
  analysisPicker.style.left=Math.max(8,Math.min(rect.left,innerWidth-analysisPicker.offsetWidth-8))+"px";
  analysisPicker.style.top=(rect.bottom+analysisPicker.offsetHeight+8<innerHeight ? rect.bottom+5 : Math.max(8,rect.top-analysisPicker.offsetHeight-5))+"px";
  analysisPicker.querySelector("button").focus({preventScroll:true});
}
document.addEventListener("pointerdown",e=>{
  if (!e.target.closest("#analysisPicker,#subTabs")) analysisPicker.hidden=true;
});

function selectInsightsPool(pool, boot = false) {
  const btn = Array.from(document.querySelectorAll("#poolTabs [data-pool]"))
    .find(b => b.dataset.pool === pool && b.style.display !== "none");
  if (!btn) return;
  if (!boot && activePool === "codex" && pool === activePool) return;
  if (activePool === "codex" || btn.dataset.pool === "codex" || isAnalysis(activeTab)) {
    saveMountedScrollPositions();
    unpinAllChartTooltips();
    document.getElementById("bottomBody").replaceChildren();
  }
  if (activePool==="all" && !isAnalysis(activeTab)) allReturnTab=activeTab;
  activePool = btn.dataset.pool;
  analysisPicker.hidden=true;
  if (activePool==="all") restoreAllTab();
  else if(isAnalysis(activeTab)) updateTab(activeTab);
  if (activePool === "codex") stopFlowFiberAnim();
  syncCodexView();
  flowPoolHighlight = "all";
  focusedSessionId = "";
  selectedInstanceId = "";
  document.querySelectorAll("#poolTabs .seg-btn").forEach((b) => b.classList.toggle("active", b.dataset.pool === activePool));
  syncWinTabsState();
  if (boot) return;
  if (activePool === "codex") applyUnifiedRender();
  refreshInsights();
}

document.getElementById("poolTabs").addEventListener("click", (e) => {
  const btn = e.target.closest("[data-pool]");
  if (btn) selectInsightsPool(btn.dataset.pool);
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
  if (activePool==="all" && isAnalysis(btn.dataset.tab)) return chooseAnalysisPool(btn);
  analysisPicker.hidden=true;
  updateTab(btn.dataset.tab);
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
    const format = btn.dataset.fmt;
    let path;
    if (btn.hasAttribute("data-filtered")) {
      const all = latestUnified?.models || [];
      const rows = (activeTab==="models" ? filterModelRows(all) : all).map(m=>({
        pool:m.pool||m.source||activePool,model:m.model_id||m.display_name||"—",records:m.turns||0,
        input:m.input_tokens||0,cached:m.pool==="gem"?null:m.cache_read_tokens??null,output:m.output_tokens||0,
        reasoning:m.reasoning_tokens??null,reasoning_records:m.reasoning_count||0,
        api_usd:m.pool==="gem"||m.unpriced===m.turns?null:m.equiv_usd??null,
        unpriced:m.unpriced||0,credits:m.pool==="wb"?m.credits??null:null,
      }));
      if (!rows.length) return showToast("当前筛选没有模型记录");
      path = await invoke("export_filtered_models",{period:latestUnified.window||activeWin,format,rows});
    } else path = await invoke("export_telemetry_data", { format });
    if (path) showToast(`已导出：${path}`);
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
document.getElementById("qwenRegionTabs")?.addEventListener("click", async (e) => {
  const btn = e.target.closest("[data-qwenreg]");
  if (!btn) return;
  const region = btn.dataset.qwenreg || "beijing";
  if (window.__TAURI__) {
    try {
      const updated = await invoke("set_qwen_pricing_region", { region });
      if (updated) {
        latestPricing = updated;
        renderPricingModal(updated);
      }
    } catch (err) {
      showToast(typeof err === "string" ? err : "切换地域失败");
    }
  } else if (latestPricing) {
    latestPricing = { ...latestPricing, qwen_region: region };
    renderPricingModal(latestPricing);
  }
});

document.getElementById("btnSyncPricing").addEventListener("click", async () => {
  const btn = document.getElementById("btnSyncPricing");
  btn.disabled = true;
  btn.textContent = "同步中...";
  try {
    const pricing = await invoke("sync_pricing_now");
    latestPricing = pricing;
    updateRatesAttentionBadge(pricing, false);
    renderPricingModal(pricing);
    const list = Array.isArray(pricing?.official_sources) ? pricing.official_sources : [];
    const healed = list.filter((s) => s && s.ok && s.healed_via).map((s) => s.name || s.provider);
    const badAddr = list.filter((s) => s && !s.ok && s.status_kind === "not_found").map((s) => s.name || s.provider);
    const badParse = list.filter((s) => s && !s.ok && s.status_kind === "empty_parse").map((s) => s.name || s.provider);
    const netErr = list.filter((s) => s && !s.ok && s.status_kind === "network_error").map((s) => s.name || s.provider);
    const parts = [];
    if (healed.length > 0) parts.push(`${healed.join("、")} 已自动迁址`);
    if (badAddr.length > 0) parts.push(`${badAddr.join("、")} 地址失效`);
    if (badParse.length > 0) parts.push(`${badParse.join("、")} 页面疑似改版`);
    if (netErr.length > 0) parts.push(`${netErr.join("、")} 临时断网`);
    showToast(parts.length > 0 ? `已同步（${parts.join("；")}）` : "已同步最新费率");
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
    if (document.getElementById("ruleDialog")?.open) return;
    if (!analysisPicker.hidden) { analysisPicker.hidden=true; document.querySelector(`#subTabs [data-tab="${analysisPicker.dataset.tab}"]`)?.focus(); return; }
    if (document.getElementById("forecastDialog").open) return;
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
      latestConfig={...latestConfig,...cfg};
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
      syncCodexTab();
      if (activePool === "codex" && !isWindowHidden) {
        refreshInsights();
        return;
      }
    }
    if (!isWindowHidden) scheduleRefreshInsights(300);
  });
  listen("work-status-updated", (e) => {
    const changed = codexWorkChanged(latestWorkSummary?.by_source?.codex, e.payload?.by_source?.codex);
    latestWorkSummary = e.payload || null;
    const hidden = isWindowHidden || (typeof document !== "undefined" && document.hidden);
    if (hidden) return;
    if (changed && ["codex", "all"].includes(activePool)) {
      refreshInsights();
      return;
    }
    scheduleRefreshInsights(350);
  });
  listen("telemetry-updated", () => {
    if (!isWindowHidden) scheduleRefreshInsights(250);
  });
  listen("pricing-updated", (e) => {
    if (e.payload) {
      latestPricing = e.payload;
      updateRatesAttentionBadge(e.payload, true);
      if (e.payload.fx_rates) setCurrencyState(undefined, e.payload.fx_rates);
      if (rateModal?.classList.contains("open")) renderPricingModal(e.payload);
      if (latestUnified) applyUnifiedRender();
    }
  });
  let wbDoneExpiryTimer = 0;
  function scheduleWbDoneExpiry(wbSum) {
    if (wbDoneExpiryTimer) {
      clearTimeout(wbDoneExpiryTimer);
      wbDoneExpiryTimer = 0;
    }
    const until = Number(wbSum?.done_until || 0);
    const delayMs = Math.ceil(until * 1000 - Date.now()) + 150;
    if (until > 0 && delayMs > 0 && delayMs < 120000) {
      wbDoneExpiryTimer = setTimeout(() => {
        wbDoneExpiryTimer = 0;
        if (!isWindowHidden && (activePool === "wb" || (activePool === "all" && wbTabEnabled))) {
          applyUnifiedRender();
        }
      }, delayMs);
    }
  }
  listen("workbuddy-updated", (e) => {
    if (!e.payload) return;
    latestWbSummary = e.payload;
    scheduleWbDoneExpiry(latestWbSummary);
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

  async function loadInsightsBootData(requestedPool) {
    const reqPool = requestedPool || activePool;
    const [cfgRes, snapRes, insRes, workRes, wbRes, wbBillRes, gemSyncRes, priceRes] = await Promise.allSettled([
      invoke("get_config"),
      invoke("get_quota_snapshot"),
      (reqPool === "wb" || reqPool === "gem" || reqPool === "codex")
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
      scheduleWbDoneExpiry(latestWbSummary);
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
      syncCodexTab();
      if (requestedPool) selectInsightsPool(requestedPool, true);
      await refreshCodexLocal();
    }
    if (activePool !== reqPool && !["wb", "gem", "codex"].includes(activePool)) {
      await refreshInsights();
      return;
    }
    if (insRes.status === "fulfilled" && insRes.value && activePool === reqPool) {
      latestInsights = insRes.value;
    }
    if (latestInsights || latestWbSummary || latestGemSync || activePool === "codex" || latestCodexLocal) {
      applyUnifiedRender();
    }
  }

  listenWin("window-hidden", () => {
    isWindowHidden = true;
    analysisPicker.hidden=true;
    document.getElementById("forecastDialog").close();
    reopenSeq++;
    rateModal?.classList.remove("open");
    exportPop?.classList.remove("open");
    unpinAllChartTooltips?.();
    stopInsightsTimers();
    glass?.pause();
  });

  const VALID_POOL_KEYS = new Set(
    (window.LQCommon?.listProviders?.(p => p.has_insights) || []).map(p => p.id).length
      ? window.LQCommon.listProviders(p => p.has_insights).map(p => p.id)
      : ["ag_gem", "ag_cg", "wb", "codex", "gem"],
  );
  let pendingSelectPool = "";

  listenWin("insights-select-pool", (e) => {
    const pool = String(e.payload || "").trim();
    if (!VALID_POOL_KEYS.has(pool)) return;
    if (isWindowHidden) {
      pendingSelectPool = pool;
      return;
    }
    pendingSelectPool = "";
    selectInsightsPool(pool);
  });

  listenWin("window-reopen", async () => {
    const seq = ++reopenSeq;
    isWindowHidden = false;
    codexReadAt = 0;
    const reqPool = pendingSelectPool || undefined;
    pendingSelectPool = "";
    await loadInsightsBootData(reqPool);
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

  // The tab renderers load after core.js. A fast cached response can otherwise
  // arrive before the requested pool has a renderer on first open.
  document.addEventListener("DOMContentLoaded", async () => {
    await loadInsightsBootData(window.__LQ_INITIAL_POOL__);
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
  }, { once: true });
}
