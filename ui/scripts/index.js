const { invoke, getWin, listen, listenWin, bindScreenshotHotkey, bindThemeSync, MONO_LOGOS, setLogo } = window.LQCommon;
window.LQCommon.syncProviderRegistry?.();

let SOURCES = [];
let sourceConfig = null;
const sourceFlags = {
  gem: "show_gemini", ag_gem: "show_ag_gemini", ag_cg: "show_ag_cg",
  studio: "show_studio", codex: "show_codex",
};
let overallPeak = null;
let overallPeakExhausted = false;
let overallPeakSourceId = "";
let overallPeakSourceShort = "";
let peakHistory = [];
let peakLastDelta = "5h —";
let sparklineWindow = "5h";
let serverNowTs = 0;
let pinnedSourceId = null;
let lastStatus = "cached";
let lastStatusLabel = "CACHED";
let lastStatusMsg = "";
let isSyncing = false;
let manualRefreshPending = false;
let renderedSourceKey = "";
const previewMode = (() => {
  const m = new URLSearchParams(location.search).get("preview_mode");
  return (m === "full" || m === "dock-right" || m === "dock-left" || m === "notch") ? m : "";
})();
let currentViewMode = previewMode || "full";
let currentMaterial = "liquid_glass";
let currentColorScheme = "system";
let currentShowWb = false;
let wbSummaryCache = null;
let wbBillingCache = null;
let wbMiniLastText = "";
let screenshotHotkey = "Ctrl+Shift+S";
let loginPhase = ""; // "", "waiting", "calibrating"
let copiedTimer = 0;
let handledUpdateInEvent = false;
let activePointerOp = null;
let peakAnimCur = null;
let peakAnimRaf = 0;
let peakSubJumpTimer = 0;
let peakSubJumpUntil = 0;
let peakSubNormalState = { text: "5h —", cls: "peak-sub", title: "" };
let lastPrimaryKey = "";
const lastSourceValMap = new Map();
let liveWorkSummary = null;

const shellEl = document.getElementById("shell");
const glass = window.LiquidGlass.create({
  canvas: document.getElementById("bgCanvas"),
  dragTarget: shellEl,
  enableSpringEar: true,
  getModeInt: () => getViewModeInt(),
  getViewModeName: () => currentViewMode,
  // The main window uses one movement threshold for both its background and rows.
  shouldStartDrag: () => false,
  startDragging: () => previewMode ? getWin()?.startDragging() : invoke("start_main_drag"),
});

function cssColor(varName) {
  return getComputedStyle(document.body).getPropertyValue(varName).trim();
}

function srcAccent(s) {
  return cssColor(s.css_var) || "#5B9BFF";
}

const isExhausted = (v, exhaustedFlag = false) => Boolean(exhaustedFlag) && v !== null && v !== undefined;

function normalizeSparkWin(w) {
  return (w === "24h" || w === "7d" || w === "weekly") ? "weekly" : "5h";
}

function barColor(v, fallback, exhausted = false) {
  if (v === null || v === undefined) return fallback;
  if (isExhausted(v, exhausted)) return "var(--c-bar-exh)";
  if (v >= 90) return "var(--c-bar-crit)";
  if (v >= 80) return "var(--c-bar-warn)";
  return fallback;
}

function getSourcePeak(s) {
  if (!s || !s.has_data) return null;
  if (s.cur === null && s.wk === null) return null;
  return Math.max(s.cur ?? 0, s.wk ?? 0);
}

function getOverallPeak() {
  if (overallPeak !== null && overallPeak !== undefined) return overallPeak;
  let mx = null;
  for (const s of SOURCES) {
    if (s.id === "studio") continue;
    const sp = getSourcePeak(s);
    if (sp !== null) mx = mx === null ? sp : Math.max(mx, sp);
  }
  if (mx !== null) return mx;
  for (const s of SOURCES) {
    const sp = getSourcePeak(s);
    if (sp !== null) mx = mx === null ? sp : Math.max(mx, sp);
  }
  return mx;
}

function animatePeakNumber(targetVal, exhausted, col) {
  const peakEl = document.getElementById("peakVal");
  if (!peakEl) return;
  if (peakAnimRaf) {
    cancelAnimationFrame(peakAnimRaf);
    peakAnimRaf = 0;
  }
  if (targetVal === null || targetVal === undefined || Number.isNaN(targetVal)) {
    peakAnimCur = null;
    peakEl.style.color = "var(--text-3)";
    peakEl.textContent = "—";
    return;
  }
  const dest = Number(targetVal);
  peakEl.style.color = col || (exhausted ? "var(--c-exh-txt)" : "var(--text-1)");
  if (peakAnimCur === null || Math.abs(dest - peakAnimCur) < 0.05) {
    peakAnimCur = dest;
    peakEl.textContent = `${dest.toFixed(1)}%`;
    return;
  }
  const from = peakAnimCur;
  const startTs = performance.now();
  const dur = 360;
  function step(now) {
    const p = Math.min(1, (now - startTs) / dur);
    const ease = 1 - Math.pow(1 - p, 3);
    const cur = from + (dest - from) * ease;
    peakAnimCur = cur;
    peakEl.textContent = `${cur.toFixed(1)}%`;
    if (p < 1) {
      peakAnimRaf = requestAnimationFrame(step);
    } else {
      peakAnimCur = dest;
      peakEl.textContent = `${dest.toFixed(1)}%`;
      peakAnimRaf = 0;
    }
  }
  peakAnimRaf = requestAnimationFrame(step);
}

function applyPeakSubDisplay() {
  const el = document.getElementById("peakSub");
  if (!el) return;
  if (Date.now() < peakSubJumpUntil) return;
  el.className = peakSubNormalState.cls;
  el.textContent = peakSubNormalState.text;
  el.title = peakSubNormalState.title;
}

function flashPeakSubDelta(diff) {
  const el = document.getElementById("peakSub");
  if (!el) return;
  if (peakSubJumpTimer) {
    clearTimeout(peakSubJumpTimer);
    peakSubJumpTimer = 0;
  }
  peakSubJumpUntil = Date.now() + 3200;
  el.className = "peak-sub jump-flash";
  el.textContent = `+${diff.toFixed(1)}%`;
  peakSubJumpTimer = setTimeout(() => {
    peakSubJumpTimer = 0;
    peakSubJumpUntil = 0;
    applyPeakSubDisplay();
  }, 3200);
}

function clearPeakSubFlash() {
  if (peakSubJumpTimer) {
    clearTimeout(peakSubJumpTimer);
    peakSubJumpTimer = 0;
  }
  peakSubJumpUntil = 0;
}

function triggerSparkPulse() {
  const ring = document.getElementById("sparkPulseRing");
  if (!ring) return;
  ring.classList.remove("pulsing");
  ring.setAttribute("opacity", "1");
  void ring.getBoundingClientRect();
  ring.classList.add("pulsing");
}

function formatDurationShort(secs) {
  if (!Number.isFinite(secs) || secs <= 0) return "<1m";
  if (secs < 60) return "<1m";
  const mins = Math.round(secs / 60);
  if (mins < 60) return `${mins}m`;
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  if (h < 24) return m > 0 ? `${h}h ${m}m` : `${h}h`;
  const d = Math.floor(h / 24);
  const rh = h % 24;
  return rh > 0 ? `${d}d ${rh}h` : `${d}d`;
}

function formatWinSpanLabel(effWinSec) {
  if (effWinSec < 3600) return `-${Math.max(1, Math.round(effWinSec / 60))}m`;
  if (effWinSec < 86400) return `-${Math.max(1, Math.round(effWinSec / 3600))}h`;
  return `-${Math.max(1, Math.round(effWinSec / 86400))}d`;
}

function computeBurnMetrics(primarySrc, wk, curPct, exhausted, nowTs) {
  if (["codex","ag_gem","ag_cg","gem"].includes(primarySrc?.id)) {
    const weekly = wk === "weekly" && primarySrc.has_weekly;
    const pace = primarySrc.active_pace?.[weekly ? 1 : 0];
    const end = weekly ? primarySrc.wk_reset_ts : primarySrc.cur_reset_ts;
    if (!pace?.perHour || primarySrc.stale || exhausted || nowTs - pace.last > 1200 || !(end > nowTs)) return null;
    return { ratePerHour: pace.perHour, etaSecs: pace.secondsLeft, earlyExhaust: pace.state === "estimate" };
  }
  const ptsRaw = primarySrc && Array.isArray(primarySrc.history) ? primarySrc.history : peakHistory;
  const pts = (Array.isArray(ptsRaw) ? ptsRaw : [])
    .filter((pt) => Array.isArray(pt) && pt.length >= 2 && Number.isFinite(pt[0]) && Number.isFinite(pt[1]))
    .slice()
    .sort((a, b) => a[0] - b[0]);
  if (pts.length < 2) return null;

  const gapThr = wk === "weekly" ? 43200 : 2700;
  let segStart = pts.length - 1;
  for (let i = pts.length - 1; i >= 1; i--) {
    if (pts[i][1] < pts[i - 1][1] - 2.0) break;
    if ((pts[i][0] - pts[i - 1][0]) > gapThr) break;
    segStart = i - 1;
  }
  const first = pts[segStart];
  const last = pts[pts.length - 1];
  const dt = last[0] - first[0];
  const dv = last[1] - first[1];
  if (dt < 60 || dv < 0.2) return null;

  const ratePerSec = dv / dt;
  const ratePerHour = ratePerSec * 3600;
  if (ratePerHour < 0.5) return null;

  const pct = curPct !== null && curPct !== undefined ? Number(curPct) : last[1];
  const etaSecs = (!exhausted && pct < 100) ? ((100 - pct) / ratePerSec) : null;
  const resetTs = primarySrc
    ? ((wk === "weekly" && primarySrc.has_weekly) ? primarySrc.wk_reset_ts : primarySrc.cur_reset_ts)
    : null;
  const resetLeft = (resetTs && resetTs > nowTs) ? (resetTs - nowTs) : null;
  const earlyExhaust = Boolean(
    etaSecs !== null && resetLeft !== null && etaSecs < resetLeft && pct < 100 && !exhausted
  );
  return { ratePerHour, etaSecs, earlyExhaust };
}

function renderRollingText(el, str) {
  const prev = el.dataset.val || "";
  if (prev === str) return;
  el.dataset.val = str;
  el.innerHTML = "";
  const stepPx = (el.id === "peakVal") ? 32 : 14;
  for (let i = 0; i < str.length; i++) {
    const ch = str[i];
    if (ch >= "0" && ch <= "9") {
      const wrap = document.createElement("span");
      wrap.className = "roll-digit";
      const strip = document.createElement("span");
      strip.className = "roll-strip";
      for (let d = 0; d <= 9; d++) {
        const s = document.createElement("span");
        s.textContent = d;
        strip.appendChild(s);
      }
      const oldCh = prev[i];
      const startDigit = (oldCh >= "0" && oldCh <= "9") ? Number(oldCh) : Number(ch);
      strip.style.transition = "none";
      strip.style.transform = `translateY(${-startDigit * stepPx}px)`;
      wrap.appendChild(strip);
      el.appendChild(wrap);
      requestAnimationFrame(() => {
        strip.style.transition = "transform 0.42s cubic-bezier(0.22, 1, 0.36, 1)";
        strip.style.transform = `translateY(${-Number(ch) * stepPx}px)`;
      });
    } else {
      const s = document.createElement("span");
      s.textContent = ch;
      el.appendChild(s);
    }
  }
}

function updateSparkTabs(windowKey) {
  const wk = normalizeSparkWin(windowKey);
  document.querySelectorAll("#sparkTabs .spark-tab").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.win === wk);
  });
}

function buildSparkPaths(rawPts, lo, denom, startTs, winSec, xLeft, xRight, yTop, yBot) {
  if (!rawPts || rawPts.length === 0) {
    return { hasData: false, lineD: "", areaD: "", dotPt: [xRight, yBot] };
  }
  const seg = [];
  let dotPt = [xRight, yBot];
  for (const [ts, v] of rawPts) {
    const tNorm = Math.max(0, Math.min(1, (ts - startTs) / winSec));
    const px = xLeft + (xRight - xLeft) * tNorm;
    const py = yBot - (yBot - yTop) * ((v - lo) / denom);
    seg.push([px, py]);
    dotPt = [px, py];
  }
  const segments = [seg];

  const lineParts = [];
  const areaParts = [];
  for (const seg of segments) {
    if (seg.length === 1) {
      const [px, py] = seg[0];
      const x0 = Math.max(xLeft, px - 1.5);
      const x1 = Math.min(xRight, px + 1.5);
      lineParts.push(`M ${x0.toFixed(1)} ${py.toFixed(1)} L ${x1.toFixed(1)} ${py.toFixed(1)}`);
    } else {
      const m = new Array(seg.length).fill(0);
      const dxArr = [];
      const slopeArr = [];
      for (let i = 0; i < seg.length - 1; i++) {
        const dx = seg[i + 1][0] - seg[i][0];
        const dy = seg[i + 1][1] - seg[i][1];
        dxArr.push(dx);
        slopeArr.push(Math.abs(dx) > 1e-6 ? (dy / dx) : 0);
      }
      if (seg.length === 2) {
        m[0] = slopeArr[0];
        m[1] = slopeArr[0];
      } else {
        m[0] = slopeArr[0];
        m[seg.length - 1] = slopeArr[slopeArr.length - 1];
        for (let i = 1; i < seg.length - 1; i++) {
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
      let segD = `M ${seg[0][0].toFixed(1)} ${seg[0][1].toFixed(1)}`;
      for (let i = 0; i < seg.length - 1; i++) {
        const dx = dxArr[i];
        const x0 = seg[i][0], y0 = seg[i][1];
        const x1 = seg[i + 1][0], y1 = seg[i + 1][1];
        const cp1x = x0 + dx / 3;
        const cp1y = y0 + (m[i] * dx) / 3;
        const cp2x = x1 - dx / 3;
        const cp2y = y1 - (m[i + 1] * dx) / 3;
        segD += ` C ${cp1x.toFixed(1)} ${cp1y.toFixed(1)}, ${cp2x.toFixed(1)} ${cp2y.toFixed(1)}, ${x1.toFixed(1)} ${y1.toFixed(1)}`;
      }
      lineParts.push(segD);
      areaParts.push(`${segD} L ${seg[seg.length - 1][0].toFixed(1)} ${yBot} L ${seg[0][0].toFixed(1)} ${yBot} Z`);
    }
  }
  return { hasData: true, lineD: lineParts.join(" "), areaD: areaParts.join(" "), dotPt };
}

function drawSparkline(seriesList, primaryId, colHex, syncing = false, windowKey = "5h", nowTs = 0) {
  const wk = normalizeSparkWin(windowKey);
  const winSec = wk === "weekly" ? 604800 : 18000;
  const minWin = wk === "weekly" ? 7200 : 900;
  const endTs = (nowTs && nowTs > 0) ? nowTs : (Date.now() / 1000);

  const xLeft = 24;
  const xRight = 155;
  const yTop = 5;
  const yBot = 32.5;

  const cleaned = (Array.isArray(seriesList) ? seriesList : []).map((s) => ({
    id: s.id,
    color: s.color || colHex,
    pts: Array.isArray(s.pts)
      ? s.pts
          .filter((pt) => Array.isArray(pt) && pt.length >= 2 && Number.isFinite(pt[0]) && Number.isFinite(pt[1]))
          .slice()
          .sort((a, b) => a[0] - b[0])
      : [],
  }));

  const allVals = [];
  const allTs = [];
  for (const s of cleaned) {
    for (const pt of s.pts) {
      allTs.push(pt[0]);
      allVals.push(pt[1]);
    }
  }
  const hasAnyData = allVals.length > 0;

  let lo = 0;
  let hi = 100;
  if (hasAnyData) {
    const mn = Math.min(...allVals);
    const mx = Math.max(...allVals);
    const span = Math.max(6, mx - mn);
    lo = Math.max(0, Math.floor(mn - span * 0.15));
    hi = Math.min(100, Math.ceil(mx + span * 0.15));
    if (hi <= lo) hi = Math.min(100, lo + 10);
  }
  const denom = Math.max(1, hi - lo);

  const secGroup = document.getElementById("sparkSecLines");
  secGroup.innerHTML = "";

  let primarySeries = cleaned.find((s) => s.id === primaryId) || null;
  if (!primarySeries && cleaned.length > 0) primarySeries = cleaned[0];

  const primPts = primarySeries ? primarySeries.pts : [];
  const maxPtsInSeries = cleaned.reduce((m, s) => Math.max(m, s.pts.length), 0);
  const isColdStart = primPts.length <= 1 && maxPtsInSeries <= 1;

  let effWin = winSec;
  if (!isColdStart && allTs.length >= 2) {
    const minTs = Math.min(...allTs);
    const actualSpan = Math.max(0, endTs - minTs);
    effWin = Math.min(winSec, Math.max(minWin, actualSpan * 1.12));
  }
  const startTs = endTs - effWin;

  const isNativeMode = document.body.classList.contains("native-backdrop");
  const isLightMode = document.body.classList.contains("native-light") || document.body.classList.contains("lg-light");

  if (!isColdStart) {
    for (const s of cleaned) {
      if (primarySeries && s.id === primarySeries.id) continue;
      const built = buildSparkPaths(s.pts, lo, denom, startTs, effWin, xLeft, xRight, yTop, yBot);
      if (!built.hasData || !built.lineD) continue;
      const pathEl = document.createElementNS("http://www.w3.org/2000/svg", "path");
      pathEl.setAttribute("fill", "none");
      pathEl.setAttribute("stroke", s.color);
      pathEl.setAttribute("stroke-opacity", "0.34");
      pathEl.setAttribute("stroke-width", "1.2");
      pathEl.setAttribute("stroke-linecap", "round");
      pathEl.setAttribute("stroke-linejoin", "round");
      pathEl.setAttribute("d", built.lineD);
      secGroup.appendChild(pathEl);
    }
  }

  const primColor = (primarySeries && primarySeries.color) || colHex;
  let hasPrimData = false;
  let lineD = "";
  let areaD = "";
  let dotPt = [xRight, yBot];
  let isSingleBaseline = false;

  if (primPts.length <= 1) {
    if (primPts.length === 1) {
      const py = yBot - (yBot - yTop) * ((primPts[0][1] - lo) / denom);
      hasPrimData = true;
      isSingleBaseline = true;
      lineD = `M ${xLeft} ${py.toFixed(1)} L ${xRight} ${py.toFixed(1)}`;
      areaD = "";
      dotPt = [xRight, py];
    }
  } else {
    const primBuilt = buildSparkPaths(primPts, lo, denom, startTs, effWin, xLeft, xRight, yTop, yBot);
    hasPrimData = primBuilt.hasData;
    lineD = primBuilt.lineD;
    areaD = primBuilt.areaD;
    dotPt = primBuilt.dotPt;
  }

  document.getElementById("sparkYMax").textContent = `${Math.round(hi)}%`;
  document.getElementById("sparkYMin").textContent = `${Math.round(lo)}%`;
  document.getElementById("sparkXStart").textContent = isColdStart ? "采样中" : formatWinSpanLabel(effWin);

  const shadow = document.getElementById("sparkShadow");
  const line = document.getElementById("sparkLine");
  shadow.setAttribute("d", lineD);
  shadow.setAttribute("opacity", (hasPrimData && !isSingleBaseline) ? "1" : "0");
  line.setAttribute("d", lineD);
  line.setAttribute("stroke", primColor);
  line.setAttribute("stroke-width", isSingleBaseline ? "1.2" : (isLightMode ? "2.2" : "2.0"));
  line.setAttribute("stroke-opacity", hasPrimData ? (isSingleBaseline ? "0.45" : "0.96") : "0");
  if (isSingleBaseline) {
    line.setAttribute("stroke-dasharray", "3 3");
  } else {
    line.removeAttribute("stroke-dasharray");
  }
  document.getElementById("sparkArea").setAttribute("d", areaD);
  document.querySelector("#areaGrad stop:first-child").setAttribute("stop-color", primColor);
  document.querySelector("#areaGrad stop:last-child").setAttribute("stop-color", primColor);
  document.getElementById("fiberGlow").setAttribute("d", lineD);
  document.getElementById("fiberCore").setAttribute("d", lineD);
  document.querySelector("#fiberGlowGrad stop:nth-child(1)").setAttribute("stop-color", primColor);
  document.querySelector("#fiberGlowGrad stop:nth-child(2)").setAttribute("stop-color", primColor);
  document.querySelector("#fiberCoreGrad stop:nth-child(1)").setAttribute("stop-color", primColor);
  document.querySelector("#fiberCoreGrad stop:nth-child(2)").setAttribute("stop-color", primColor);
  document.getElementById("sparkHalo").setAttribute("fill", primColor);
  document.getElementById("sparkDot").setAttribute("fill", primColor);
  document.getElementById("sparkHalo").setAttribute("opacity", hasPrimData ? "0.24" : "0");
  document.getElementById("sparkDot").setAttribute("opacity", hasPrimData ? "1" : "0");
  document.getElementById("sparkDot").setAttribute("cx", dotPt[0]);
  document.getElementById("sparkDot").setAttribute("cy", dotPt[1]);
  document.getElementById("sparkHalo").setAttribute("cx", dotPt[0]);
  document.getElementById("sparkHalo").setAttribute("cy", dotPt[1]);
  const pulseRing = document.getElementById("sparkPulseRing");
  if (pulseRing) {
    pulseRing.setAttribute("stroke", primColor);
    pulseRing.setAttribute("cx", dotPt[0]);
    pulseRing.setAttribute("cy", dotPt[1]);
  }

  if (syncing && hasPrimData && lineD && !isSingleBaseline) {
    // 图 1 同款双层光纤脉冲：沿完整贝塞尔曲线平移渐变光窗，0 锯齿、0 圆球
    const fg = document.getElementById("fiberGlow");
    const fc = document.getElementById("fiberCore");
    const g1 = document.getElementById("fiberGlowGrad");
    const g2 = document.getElementById("fiberCoreGrad");
    const startAnimTs = performance.now();
    const dur = 860;
    const winW = 54;

    function stepFiber(now) {
      const p = Math.min(1, (now - startAnimTs) / dur);
      const ease = 1 - Math.pow(1 - p, 2.0);
      const x2 = 12 + (158 + winW + 10) * ease;
      const x1 = x2 - winW;
      g1.setAttribute("x1", x1.toFixed(1));
      g1.setAttribute("x2", x2.toFixed(1));
      g2.setAttribute("x1", x1.toFixed(1));
      g2.setAttribute("x2", x2.toFixed(1));
      const fade = p < 0.12 ? (p / 0.12) : (p > 0.82 ? (1 - p) / 0.18 : 1);
      fg.setAttribute("stroke-width", "4.2");
      fg.setAttribute("opacity", (fade * 0.92).toFixed(2));
      fc.setAttribute("opacity", (fade * 0.98).toFixed(2));
      if (p < 1) requestAnimationFrame(stepFiber);
      else {
        fg.setAttribute("opacity", "0");
        fc.setAttribute("opacity", "0");
      }
    }
    requestAnimationFrame(stepFiber);
  }
}

const DRAG_DISTANCE = 4;
let mousePointerId = null;

function releaseGesture() {
  const op = activePointerOp;
  activePointerOp = null;
  if (op?.pointerId != null && op.target.hasPointerCapture(op.pointerId)) {
    op.target.releasePointerCapture(op.pointerId);
  }
  return op;
}
function cancelGesture() {
  releaseGesture();
  mousePointerId = null;
  glass?.resetDragState();
}
window.addEventListener("pointerdown", e => {
  if (e.button === 0 && e.isPrimary) {
    releaseGesture();
    mousePointerId = e.pointerId;
  }
}, true);
window.addEventListener("pointercancel", cancelGesture, true);
window.addEventListener("blur", cancelGesture);
window.addEventListener("pagehide", cancelGesture);
document.addEventListener("visibilitychange", () => { if (document.hidden) cancelGesture(); });
shellEl.addEventListener("dragstart", e => e.preventDefault());
window.addEventListener("mousemove", e => {
  const op = activePointerOp;
  if (!op) return;
  if (!(e.buttons & 1)) { releaseGesture(); return; }
  if (Math.hypot(e.screenX - op.x, e.screenY - op.y) < DRAG_DISTANCE) return;
  // Native window movement must own the pointer, including when crossing the
  // narrow edge of a sidebar. A completed drag cannot also trigger a click.
  releaseGesture();
  mousePointerId = null;
  op.onDragStart?.();
  glass?.beginDrag();
}, true);
window.addEventListener("mouseup", e => {
  if (e.button !== 0) return;
  mousePointerId = null;
  const op = releaseGesture();
  if (op && Math.hypot(e.screenX-op.x, e.screenY-op.y)<DRAG_DISTANCE) op.onClick?.(e);
}, true);

function bindClickOrDrag(el, onSingleClick, opts = {}) {
  if (!el) return;
  el.addEventListener("mousedown", e => {
    if (e.button !== 0) return;
    if (el === shellEl && e.target.closest("button, #notchStar, #dockStar, .src-item, .dock-item, .notch-pill, #wbMini")) return;
    if (opts.stopProp) e.stopPropagation();
    e.preventDefault();
    releaseGesture();
    // Only suppress repeat clicks. A second or later press may still be a drag.
    const onClick = opts.repeat || e.detail<=1 ? onSingleClick : null;
    const id = mousePointerId;
    if (id != null) {
      try { el.setPointerCapture(id); } catch (_) { /* a native press may have ended */ }
    }
    activePointerOp = { x:e.screenX, y:e.screenY, target:el, pointerId:id, onClick, onDragStart:opts.onDragStart };
  });
}
// Captured background clicks target #shell, even when the original hit was
// a separator or a gap in the list. Decide on release so a drag never expands.
let expanding = false;
function expandFull() {
  if (previewMode || currentViewMode === "full" || expanding) return;
  expanding = true;
  invoke("set_view_mode", { mode: "full" }).catch(() => { expanding = false; });
}
function keepHeldDrag() {
  // A mode change invalidates clicks on the old layout, not a held press.
  if (activePointerOp) activePointerOp.onClick = null;
}
bindClickOrDrag(shellEl, e => {
  if (e.detail === 2) expandFull();
}, { repeat: true });
window.addEventListener("keydown",e=>{
  if (e.key==="Escape" && window.__TAURI__ && !previewMode) {
    cancelGesture();
    pendingDetails.length=0;
    detailQueue.then(()=>invoke("close_detail_window")).catch(()=>{});
  }
});

// Retain the intended final selection without replaying a long backlog of
// hide/show requests. T(a) toggles a; T(a)^3 = T(a) for any starting source.
// Two different consecutive toggles always end at the second source.
let detailQueue = Promise.resolve();
let drainingDetails = false;
const pendingDetails = [];
function toggleDetail(sourceId) {
  const n=pendingDetails.length;
  if (n>=2 && sourceId===pendingDetails[n-1] && sourceId===pendingDetails[n-2]) {
    pendingDetails.pop();
  } else if (n>=2 && sourceId!==pendingDetails[n-1]) {
    pendingDetails.splice(0, n-1);
    pendingDetails.push(sourceId);
  } else {
    pendingDetails.push(sourceId);
  }
  if (drainingDetails) return;
  drainingDetails=true;
  detailQueue=(async()=>{
    try {
      while(pendingDetails.length) {
        const sourceId=pendingDetails.shift();
        try { await invoke("toggle_source_detail",{sourceId}); }
        catch(err) { console.warn("详情切换失败",err); }
      }
    } finally { drainingDetails=false; }
  })();
}
function bindDetail(el, sourceId) {
  bindClickOrDrag(el, () => {
    if (window.__TAURI__) toggleDetail(sourceId);
  }, { stopProp: true, repeat: true });
  el.addEventListener("dblclick", e => e.stopPropagation());
}

function sourceLayoutKey(s) {
  return [s.id, s.has_weekly, s.cur_label, s.wk_label, s.id === "codex" && s.cur == null && s.wk != null].join(":");
}

function createSourceItemEl(s) {
  const item = document.createElement("div");
  item.className = "src-item";
  item.id = `src_${s.id}`;
  item.dataset.srcId = s.id;
  item.dataset.layout = sourceLayoutKey(s);
  item.innerHTML = `
      <div class="src-head">
        <div class="src-name-wrap">
          <span class="source-logo" aria-hidden="true" id="dot_${s.id}">${MONO_LOGOS[s.id] || ""}</span>
          <span class="src-name">${s.name}</span>
          <span class="src-stale-pill" id="stale_${s.id}" style="display:none;"></span>
        </div>
        <div class="src-head-right">
          <button type="button" class="src-work-pill" id="work_${s.id}" style="display:none;"></button>
          <span class="src-hint" id="hint_${s.id}"></span>
        </div>
      </div>
      <div class="v-rows">
        <div class="v-row" ${s.id === "codex" && s.cur == null && s.wk != null ? 'style="display:none"' : ""}>
          <span class="v-lbl">${escWorkHtml(s.cur_label || (s.has_weekly ? "5h" : "Today"))}</span>
          <span class="v-rst" id="rst_${s.id}_c">${window.LQCommon.formatResetCountdown(s.cur_reset_ts, s.cur_reset)}</span>
          <div class="bar-track"><div class="bar-fill" id="bar_${s.id}_c"></div></div>
          <span class="v-num" id="num_${s.id}_c"></span>
        </div>
        ${s.has_weekly ? `
        <div class="v-row">
          <span class="v-lbl">${escWorkHtml(s.wk_label || "Weekly")}</span>
          <span class="v-rst" id="rst_${s.id}_w">${window.LQCommon.formatResetCountdown(s.wk_reset_ts, s.wk_reset)}</span>
          <div class="bar-track"><div class="bar-fill" id="bar_${s.id}_w"></div></div>
          <span class="v-num" id="num_${s.id}_w"></span>
        </div>` : ""}
      </div>
    `;
  bindFocusAgentGesture(item, s.id);
  bindWorkPill(item.querySelector(`#work_${s.id}`), s.id);
  // 220ms 单双击消抖：单击打开/关闭详情窗，双击聚焦顶部趋势线
  let clickTimer = 0;
  bindClickOrDrag(item, e => {
    // Windows may still classify a second press as a double-click after
    // our 220 ms timer has already opened the detail. Toggle it back.
    if (e.detail === 2 && !clickTimer) {
      if (window.__TAURI__) toggleDetail(s.id);
      return;
    }
    if (e.detail > 1) return;
    if (clickTimer) clearTimeout(clickTimer);
    clickTimer = setTimeout(() => {
      clickTimer = 0;
      if (window.__TAURI__) {
        toggleDetail(s.id);
      }
    }, 220);
  }, { repeat: true, onDragStart:()=>{ clearTimeout(clickTimer); clickTimer=0; } });
  item.addEventListener("dblclick", (e) => {
    e.stopPropagation();
    if (!clickTimer) return;
    clearTimeout(clickTimer);
    clickTimer = 0;
    pinnedSourceId = (pinnedSourceId === s.id) ? null : s.id;
    updateUI();
  });
  return item;
}

function fmtWbMiniDate(ts) {
  if (!ts) return "";
  const d = new Date(ts * 1000);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n) => String(n).padStart(2, "0");
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

function fmtWbMiniNum(v) {
  const n = Number(v || 0);
  if (!Number.isFinite(n)) return "0";
  return Math.abs(n - Math.round(n)) < 0.05 ? String(Math.round(n)) : n.toFixed(1);
}

function fmtWbDaysLeft(ts, isReset = false) {
  if (!ts) return "长期有效";
  const days = Math.ceil((ts * 1000 - Date.now()) / 86400000);
  if (days < 0) return isReset ? "即将刷新" : "已过期";
  if (days === 0) return isReset ? "今天刷新" : "今天到期";
  return `剩 ${days} 天`;
}

function filterValidWbPackages(packages) {
  const nowMs = Date.now();
  const sorted = sortWbPackagesByExpire(packages);
  const nonExpired = sorted.filter((p) => {
    const deadline = p?.reset_at || p?.expire_at;
    return !deadline || Number(deadline) * 1000 >= nowMs - 300000;
  });
  return nonExpired.length > 0 ? nonExpired : sorted;
}

function buildWbMiniModel() {
  const b = wbBillingCache;
  const sum = wbSummaryCache;
  const wbAcc = cssColor("--c-wb") || "#2ED1B2";
  if (b && b.logged_in) {
    const pkgs = filterValidWbPackages(b.packages);
    const remTotal = Number(b.remaining || 0);
    const totTotal = Number(b.total || 0);
    const tipLines = [
      `WorkBuddy 积分池 · 总余额 ${fmtWbMiniNum(remTotal)}${totTotal > 0 ? ` / ${fmtWbMiniNum(totTotal)}` : ""} 分`,
    ];
    if (pkgs.length > 0) {
      for (const p of pkgs) {
        const pt = Number(p.total || 0);
        const pu = p.used != null ? Number(p.used) : Math.max(0, pt - Number(p.remaining || 0));
        const pTs = p.reset_at || p.expire_at;
        const pVerb = p.reset_at ? "刷新" : "到期";
        const pe = pTs
          ? `${fmtWbMiniDate(pTs)} ${pVerb}（${fmtWbDaysLeft(pTs, Boolean(p.reset_at))}）`
          : "长期有效";
        tipLines.push(`${p.name || "积分包"} · 已用 ${fmtWbMiniNum(pu)}/${fmtWbMiniNum(pt)} · ${pe}`);
      }
      const p0 = pkgs.find((p) => {
        const t = Number(p.total || 0);
        const u = p.used != null ? Number(p.used) : Math.max(0, t - Number(p.remaining || 0));
        const r = p.remaining != null ? Number(p.remaining) : Math.max(0, t - u);
        return r > 0.01;
      }) || pkgs[0];
      const t0 = Number(p0.total || 0);
      const u0 = p0.used != null ? Number(p0.used) : Math.max(0, t0 - Number(p0.remaining || 0));
      const r0 = p0.remaining != null ? Number(p0.remaining) : Math.max(0, t0 - u0);
      const usedPct = t0 > 0 ? Math.max(0, Math.min(100, (u0 / t0) * 100)) : 0;
      const exh = t0 > 0 && r0 <= 0;
      const p0Ts = p0.reset_at || p0.expire_at;
      const p0Verb = p0.reset_at ? "刷新" : "到期";
      return {
        hasData: true,
        hasPct: true,
        usedPct,
        exhausted: exh,
        barW: usedPct > 0 ? Math.max(2, usedPct) : 0,
        barCol: barColor(usedPct, wbAcc, exh),
        txtCol: pctTextColor(usedPct, exh),
        lbl: "WB",
        rst: p0Ts ? fmtWbMiniDate(p0Ts) : "长期",
        hint: `余 ${fmtWbMiniNum(remTotal)} 分${pkgs.length > 1 ? ` · +${pkgs.length - 1}批` : ""}`,
        valTxt: `${usedPct.toFixed(1)}%`,
        shortValTxt: `${formatCompactPct(usedPct, exh)}%`,
        tip: tipLines.join("\n"),
      };
    }
    const hasPct = totTotal > 0;
    const usedTotal = b.used != null ? Number(b.used) : Math.max(0, totTotal - remTotal);
    const usedPct = hasPct ? Math.max(0, Math.min(100, (usedTotal / totTotal) * 100)) : 0;
    const exh = hasPct && remTotal <= 0;
    return {
      hasData: true,
      hasPct,
      usedPct,
      exhausted: exh,
      barW: hasPct ? (usedPct > 0 ? Math.max(2, usedPct) : 0) : 0,
      barCol: hasPct ? barColor(usedPct, wbAcc, exh) : wbAcc,
      txtCol: hasPct ? pctTextColor(usedPct, exh) : "var(--text-1)",
      lbl: "WB",
      rst: b.nearest_expire_at ? fmtWbMiniDate(b.nearest_expire_at) : "有效",
      hint: `余 ${fmtWbMiniNum(remTotal)} 分`,
      valTxt: hasPct ? `${usedPct.toFixed(1)}%` : `${fmtWbMiniNum(remTotal)}分`,
      shortValTxt: hasPct ? `${formatCompactPct(usedPct, exh)}%` : fmtWbMiniNum(remTotal),
      tip: tipLines.join("\n"),
    };
  }
  if (sum && (Number(sum.total_credits || 0) > 0 || Number(sum.total_requests || 0) > 0)) {
    const crStr = fmtWbMiniNum(sum.total_credits || 0);
    const errHint = b && b.error ? "余额登录失效" : "余额未同步";
    return {
      hasData: false,
      hasPct: false,
      usedPct: 0,
      exhausted: false,
      barW: 0,
      barCol: wbAcc,
      txtCol: "var(--text-3)",
      lbl: "WB",
      rst: "—",
      hint: `${errHint} · 累计 ${crStr}`,
      valTxt: `${crStr}分`,
      shortValTxt: "—",
      tip: `WorkBuddy 积分池\n${errHint} · 本机累计 ${crStr} 积分`,
    };
  }
  return {
    hasData: false,
    hasPct: false,
    usedPct: 0,
    exhausted: false,
    barW: 0,
    barCol: wbAcc,
    txtCol: "var(--text-3)",
    lbl: "WB",
    rst: "—",
    hint: "登录同步余额与到期",
    valTxt: "—",
    shortValTxt: "—",
    tip: "WorkBuddy 积分池 · 登录同步余额与到期",
  };
}

function renderWbMini() {
  const el = document.getElementById("wbMini");
  const val = document.getElementById("wbMiniVal");
  const hint = document.getElementById("wbMiniHint");
  const lbl = document.getElementById("wbMiniLbl");
  const rst = document.getElementById("wbMiniRst");
  const bar = document.getElementById("wbMiniBar");
  if (!el || !val) return;
  if (!currentShowWb) {
    if (el.style.display !== "none") {
      el.style.display = "none";
      wbMiniLastText = "";
      renderDockAndNotch();
      requestAnimationFrame(() => { if (currentViewMode === "full") syncFullHeight(); });
    }
    return;
  }
  const m = buildWbMiniModel();
  el.title = m.tip;
  if (lbl) lbl.textContent = m.lbl;
  if (rst) rst.textContent = m.rst;
  if (hint) hint.textContent = m.hint;
  if (bar) {
    bar.style.width = `${m.barW.toFixed(1)}%`;
    bar.style.backgroundColor = m.barCol;
  }
  val.style.color = m.txtCol;
  renderRollingText(val, m.valTxt);

  const key = `${m.hint}|${m.rst}|${m.valTxt}|${m.barW.toFixed(1)}`;
  const wasHidden = el.style.display === "none";
  if (wasHidden || key !== wbMiniLastText) {
    el.style.display = "flex";
    wbMiniLastText = key;
    if (currentViewMode === "full") {
      syncFullHeight();
      setTimeout(() => { if (currentViewMode === "full") syncFullHeight(); }, 60);
    }
  }
  renderDockAndNotch();
  renderWorkStatusUI();
}

function buildSources() {
  const box = document.getElementById("sourcesBox");
  const hadAnyBefore = box.querySelectorAll(".src-item:not(.src-leaving)").length > 0;
  renderedSourceKey = SOURCES.map(sourceLayoutKey).join("|");

  const desiredIds = new Set(SOURCES.map((s) => s.id));
  const existingMap = new Map();
  let removedAny = false;

  for (const child of Array.from(box.children)) {
    const sid = child.dataset?.srcId;
    if (!sid) {
      child.remove();
      continue;
    }
    if (child.classList.contains("src-leaving")) {
      if (desiredIds.has(sid) && !existingMap.has(sid)) {
        if (child._leaveTimer) {
          clearTimeout(child._leaveTimer);
          child._leaveTimer = 0;
        }
        child.remove();
      }
      continue;
    }
    if (!desiredIds.has(sid)) {
      removedAny = true;
      child.removeAttribute("id");
      child.querySelectorAll("[id]").forEach((n) => n.removeAttribute("id"));
      child.classList.add("src-leaving");
      child._leaveTimer = setTimeout(() => {
        child.remove();
        if (currentViewMode === "full") syncFullHeight();
      }, 230);
    } else {
      existingMap.set(sid, child);
    }
  }

  let addedAny = false;
  let anchorNode = null;
  for (let i = SOURCES.length - 1; i >= 0; i--) {
    const s = SOURCES[i];
    const existing = existingMap.get(s.id);
    if (existing && existing.dataset.layout === sourceLayoutKey(s)) {
      if (existing.nextSibling !== anchorNode) {
        box.insertBefore(existing, anchorNode);
      }
      anchorNode = existing;
      continue;
    }
    if (existing) {
      existing.remove();
    }
    const item = createSourceItemEl(s);
    if (hadAnyBefore) {
      addedAny = true;
      item.classList.add("src-entering");
      box.insertBefore(item, anchorNode);
      requestAnimationFrame(() => requestAnimationFrame(() => {
        item.classList.remove("src-entering");
        if (currentViewMode === "full") {
          syncFullHeight();
          setTimeout(() => {
            if (currentViewMode === "full") syncFullHeight();
          }, 250);
        }
      }));
    } else {
      box.insertBefore(item, anchorNode);
    }
    anchorNode = item;
  }

  if (removedAny && !addedAny && currentViewMode === "full") {
    setTimeout(() => {
      if (currentViewMode === "full") syncFullHeight();
    }, 240);
  }
}

function isSourceAuthErrText(err) {
  return /401|403|GetUserQuotaSummary|NEED_LOGIN|需登录|过期/i.test(String(err || ""));
}

function isSourceAuthStale(s) {
  if (!s) return false;
  if (s.status === "need_login") return true;
  return Boolean(s.stale) && (s.status === "cache" || Boolean(String(s.error || "").trim()));
}

function isSourceAuthExpired(s) {
  if (!s) return false;
  return s.status === "need_login" || isSourceAuthErrText(s.error);
}

function staleSourceTooltip(s) {
  if (s?.id === "codex") return (s.error || "显示上次同步的额度") + "。请检查 Codex 登录，再到偏好设置 → Codex → 重新检测并刷新。";
  const name = s?.name || s?.short || "该来源";
  if (isSourceAuthExpired(s)) {
    const page = s.id.startsWith("ag_") ? "Antigravity" : name;
    return `${name} 登录已过期，当前显示缓存。请打开偏好设置 → 数据源与账号 → ${page}，重新登录后刷新。`;
  }
  return `${name} 当前显示旧缓存（同步暂未成功）。可右键挂件 → 立即刷新，或打开偏好设置检查网络与账号状态`;
}

function formatCompactPct(pct, exhausted = false) {
  if (pct == null || Number.isNaN(pct)) return "0";
  return exhausted ? "100" : String(Math.min(99, Math.round(pct)));
}

function escWorkHtml(str) {
  return String(str ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function fmtWorkRateTpm(tpm) {
  const v = Number(tpm || 0);
  if (!Number.isFinite(v) || v < 1) return "";
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(1)}M/m`;
  if (v >= 1_000) return `${Math.round(v / 1_000)}K/m`;
  return `${Math.round(v)}/m`;
}

function fmtWorkSecsCompact(secs) {
  const s = Math.max(0, Math.round(Number(secs || 0)));
  if (s < 60) return `${s}s`;
  return `${Math.floor(s / 60)}m+`;
}

function syncDockHeight() {
  if (previewMode || !window.__TAURI__ || (currentViewMode !== "dock-right" && currentViewMode !== "dock-left")) return;
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (currentViewMode !== "dock-right" && currentViewMode !== "dock-left") return;
    const dockView = document.getElementById("dockView");
    const star = document.getElementById("dockStar");
    const sep = dockView?.querySelector(".dock-sep");
    const list = document.getElementById("dockList");
    const exp = document.getElementById("btnDockExpand");
    if (!dockView || !star || !sep || !list || !exp) return;
    const vStyle = getComputedStyle(dockView);
    const sepStyle = getComputedStyle(sep);
    const expStyle = getComputedStyle(exp);
    const listStyle = getComputedStyle(list);
    const padV = (parseFloat(vStyle.paddingTop) || 0) + (parseFloat(vStyle.paddingBottom) || 0);
    const starH = Math.ceil(star.getBoundingClientRect().height);
    const sepH = Math.ceil(sep.getBoundingClientRect().height)
      + (parseFloat(sepStyle.marginTop) || 0)
      + (parseFloat(sepStyle.marginBottom) || 0);
    const expH = Math.ceil(exp.getBoundingClientRect().height)
      + (parseFloat(expStyle.marginTop) || 0)
      + (parseFloat(expStyle.marginBottom) || 0);
    const gap = parseFloat(listStyle.rowGap || listStyle.gap) || 8;
    const items = Array.from(list.children);
    let itemsH = 0;
    for (let i = 0; i < items.length; i++) {
      itemsH += Math.ceil(items[i].getBoundingClientRect().height);
      if (i > 0) itemsH += gap;
    }
    if (starH <= 0 || expH <= 0) return;
    const totalH = Math.ceil(padV + starH + sepH + itemsH + expH + 10);
    invoke("set_dock_height", { height: totalH })
      .then(() => {
        requestAnimationFrame(() => {
          glass?.ensureCanvasSize();
          glass?.render();
        });
      })
      .catch(() => {});
  }));
}

function syncNotchWidth() {
  if (previewMode || !window.__TAURI__ || currentViewMode !== "notch") return;
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (currentViewMode !== "notch") return;
    const brand = document.querySelector(".notch-brand-group");
    const pills = document.getElementById("notchPills");
    const exp = document.getElementById("btnNotchExpand");
    if (!brand || !pills || !exp) return;
    const bw = Math.ceil(brand.getBoundingClientRect().width);
    const pw = Math.ceil(pills.getBoundingClientRect().width);
    const ew = Math.ceil(exp.getBoundingClientRect().width);
    if (bw <= 0 || ew <= 0) return;
    // 液态玻璃左右留白 28px + 24px（共 52px），原生圆角悬浮各 14px（共 28px），加上 flex gap 2 * 10 = 20px
    const padTotal = currentMaterial === "liquid_glass" ? 52 : 28;
    const totalW = Math.ceil(bw + pw + ew + 20 + padTotal);
    invoke("set_notch_width", { width: totalW })
      .then(() => {
        requestAnimationFrame(() => {
          glass?.ensureCanvasSize();
          glass?.render();
        });
      })
      .catch(() => {});
  }));
}

function getSourceWorkPresentation(srcLive) {
  if (!srcLive) return { cls: "", detail: "" };
  const st = srcLive.top_state || "idle";
  const secs = Number(srcLive.top_state_secs || 0);
  const action = srcLive.top_action || "";
  const rateStr = fmtWorkRateTpm(srcLive.burn_rate_tpm);
  const modelPart = srcLive.active_model ? ` · ${srcLive.active_model}` : "";
  const lines = Array.isArray(srcLive.tooltip_lines) && srcLive.tooltip_lines.length > 0
    ? srcLive.tooltip_lines.join("\n")
    : "";

  if (st === "stalled" || st === "rate_limited") {
    const secTxt = secs > 0 ? ` ${fmtWorkSecsCompact(secs)}` : "";
    const fallback = st === "rate_limited" ? "触发限流" : "响应超时";
    return {
      cls: "work-warn",
      detail: lines || `工作态: ${action || fallback}${secTxt}`,
    };
  }
  if (
    st === "possibly_stalled"
    || st === "waiting_input"
    || st === "waiting_approval"
    || st === "net_retry"
    || st === "error_retrying"
  ) {
    const secTxt = (st === "possibly_stalled" ? secs > 0 : secs >= 5) ? ` ${fmtWorkSecsCompact(secs)}` : "";
    const fallback = st === "possibly_stalled"
      ? "可能断流"
      : (st === "net_retry" ? "网络重连" : (st === "error_retrying" ? "异常重试" : "等待确认"));
    return {
      cls: "work-wait",
      detail: lines || `工作态: ${action || fallback}${secTxt}`,
    };
  }
  if (st === "running") {
    const ratePart = rateStr ? ` · ${rateStr}` : "";
    return {
      cls: "work-run",
      detail: lines || `工作中: ${action || "处理中"}${modelPart}${ratePart}`,
    };
  }
  if (st === "just_done") {
    return {
      cls: "work-done",
      detail: lines || "工作态: 已完成",
    };
  }
  return { cls: "", detail: "" };
}

function wbWorkState(bySource) {
  const sum = wbSummaryCache;
  const workingCount = Number(sum?.working_sessions || 0);
  const activeIds = Array.isArray(sum?.active_session_ids) ? sum.active_session_ids : [];
  if (sum && (workingCount > 0 || activeIds.length > 0)) {
    const n = Math.max(workingCount, activeIds.length);
    return {top_state:"running",top_action:"工作中",active_model:sum.latest_model_name || sum.latest_model,
      tooltip_lines:[n+" 个活跃会话",sum.latest_model_name || sum.latest_model].filter(Boolean)};
  }
  if (bySource?.wb?.top_state && bySource.wb.top_state!=="idle") return bySource.wb;
  return sum?.done_until>Date.now()/1000 ? {top_state:"just_done",top_action:"已完成"} : null;
}

let wbDoneTimer;
function workStateFor(id,bySource) {
  return id === "wb" ? wbWorkState(bySource) : bySource[id];
}
function applyWorkStateToDockAndNotch() {
  const bySource = liveWorkSummary?.by_source || {};
  const nodes = document.querySelectorAll("#dockList .dock-item[data-src-id], #notchPills .notch-pill[data-src-id]");
  for (const el of nodes) {
    const sid = el.dataset.srcId;
    const pres = getSourceWorkPresentation(workStateFor(sid,bySource));
    const lampCls = (sid === "gem" && pres.cls === "work-done") ? "" : pres.cls;
    const src = SOURCES.find(s => s.id === sid);
    const stale = isSourceAuthStale(src);
    // 本地任务和远程额度独立。缓存读数继续淡化，只有空闲时才让同步警告占用灯位。
    el.classList.toggle("is-stale", stale);
    el.classList.toggle("stale-auth", stale && isSourceAuthExpired(src));
    el.classList.toggle("stale-indicator", stale && !lampCls);
    for (const cls of ["work-run", "work-wait", "work-warn", "work-done"]) {
      el.classList.toggle(cls, lampCls === cls);
    }
    el.title = [stale ? staleSourceTooltip(src) : "", el.dataset.baseTitle, pres.detail, "中键 / Alt+左键：切回窗口"].filter(Boolean).join("\n");
  }
}

function renderDockAndNotch() {
  // Edge Dock：单环/同心双环 SVG + 环内单色官方 Logo + 环下紧致百分比（0 增宽）
  const dockList = document.getElementById("dockList");
  dockList.innerHTML = "";
  const R = 14.5, C = 2 * Math.PI * R;
  const R2 = 10.7, C2 = 2 * Math.PI * R2;
  for (const s of SOURCES) {
    const acc = srcAccent(s);
    const hasCur = s.has_data && s.cur !== null && s.cur !== undefined;
    const hasWk = Boolean(s.has_weekly) && s.has_data && s.wk !== null && s.wk !== undefined;
    const isDual = hasCur && hasWk;
    const v = getSourcePeak(s);
    const hasVal = v !== null;
    const exh = Boolean(s.exhausted);

    const el = document.createElement("div");
    el.className = `dock-item${isDual ? " is-dual" : ""}`;
    el.dataset.srcId = s.id;

    if (isDual) {
      const curExh = Boolean(s.cur_exhausted);
      const wkExh = Boolean(s.wk_exhausted);
      const colCur = barColor(s.cur, acc, curExh);
      const colWk = barColor(s.wk, acc, wkExh);
      const pctColCur = pctTextColor(s.cur, curExh);
      const isWkWarn = wkExh || s.wk >= 80;
      const pctColWk = isWkWarn ? pctTextColor(s.wk, wkExh) : "var(--text-2)";
      const off1 = C * (1 - Math.min(100, s.cur) / 100);
      const off2 = C2 * (1 - Math.min(100, s.wk) / 100);

      const curRstTxt = window.LQCommon.formatResetCountdown(s.cur_reset_ts, s.cur_reset);
      const wkRstTxt = window.LQCommon.formatResetCountdown(s.wk_reset_ts, s.wk_reset);
      const baseTitle = `${s.name}\n${s.cur_label || "5h"}: ${s.cur.toFixed(1)}% (重置 ${curRstTxt})\n${s.wk_label || "Weekly"}: ${s.wk.toFixed(1)}% (重置 ${wkRstTxt})`;
      el.dataset.baseTitle = baseTitle;
      el.title = baseTitle;
      el.innerHTML = `
        <div class="dock-ring">
          <svg width="34" height="34" viewBox="0 0 34 34" style="position:absolute;inset:0;">
            <circle cx="17" cy="17" r="${R}" fill="var(--ring-inner)" stroke="var(--track)" stroke-width="2.0"/>
            <circle cx="17" cy="17" r="${R}" fill="none" stroke="${colCur}" stroke-width="2.0"
              stroke-linecap="round" stroke-dasharray="${C}" stroke-dashoffset="${off1}"
              transform="rotate(-90 17 17)"/>
            <circle cx="17" cy="17" r="${R2}" fill="none" stroke="var(--track)" stroke-width="1.5" stroke-opacity="0.78"/>
            <circle cx="17" cy="17" r="${R2}" fill="none" stroke="${colWk}" stroke-width="1.6" stroke-opacity="${isWkWarn ? "1" : "0.78"}"
              stroke-linecap="round" stroke-dasharray="${C2}" stroke-dashoffset="${off2}"
              transform="rotate(-90 17 17)"/>
          </svg>
          <span class="dock-logo">${MONO_LOGOS[s.id] || ""}</span>
          <span class="dock-work-gem" aria-hidden="true"></span>
        </div>
        <div class="dock-pct-dual">
          <span class="dock-pct-5h" style="color:${pctColCur}">${formatCompactPct(s.cur, curExh)}%</span>
          <span class="dock-pct-wk ${isWkWarn ? "warn" : ""}" style="color:${pctColWk}">${formatCompactPct(s.wk, wkExh)}%</span>
        </div>
      `;
    } else {
      const pct = hasVal ? v : 0;
      const col = barColor(hasVal ? v : 0, acc, exh);
      const pctCol = hasVal ? pctTextColor(v, exh) : "var(--text-3)";
      const off = hasVal ? C * (1 - Math.min(100, pct) / 100) : C;
      const resetRaw = hasWk
        ? window.LQCommon.formatResetCountdown(s.wk_reset_ts, s.wk_reset)
        : window.LQCommon.formatResetCountdown(s.cur_reset_ts, s.cur_reset);
      const reset = resetRaw && resetRaw !== "—" ? resetRaw : "";
      const baseTitle = `${s.name}: ${hasVal ? `${v.toFixed(1)}%` : "—"}${reset ? ` (重置 ${reset})` : ""}`;
      el.dataset.baseTitle = baseTitle;
      el.title = baseTitle;
      el.innerHTML = `
        <div class="dock-ring">
          <svg width="34" height="34" viewBox="0 0 34 34" style="position:absolute;inset:0;">
            <circle cx="17" cy="17" r="${R}" fill="var(--ring-inner)" stroke="var(--track)" stroke-width="2.0"/>
            <circle cx="17" cy="17" r="${R}" fill="none" stroke="${col}" stroke-width="2.0"
              stroke-linecap="round" stroke-dasharray="${C}" stroke-dashoffset="${off}"
              transform="rotate(-90 17 17)"/>
          </svg>
          <span class="dock-logo">${MONO_LOGOS[s.id] || ""}</span>
          <span class="dock-work-gem" aria-hidden="true"></span>
        </div>
        <span class="dock-pct" style="color:${pctCol}">${hasVal ? `${formatCompactPct(v, exh)}%` : "—"}</span>
      `;
    }

    bindFocusAgentGesture(el, s.id);
    bindDetail(el, s.id);
    dockList.appendChild(el);
  }
  if (currentShowWb) {
    const wbM = buildWbMiniModel();
    const offWb = wbM.hasPct ? C * (1 - Math.min(100, wbM.usedPct) / 100) : C;
    const wbEl = document.createElement("div");
    wbEl.className = "dock-item";
    wbEl.dataset.srcId = "wb";
    wbEl.dataset.baseTitle = wbM.tip;
    wbEl.title = wbM.tip;
    wbEl.innerHTML = `
      <div class="dock-ring">
        <svg width="34" height="34" viewBox="0 0 34 34" style="position:absolute;inset:0;">
          <circle cx="17" cy="17" r="${R}" fill="var(--ring-inner)" stroke="var(--track)" stroke-width="2.0"/>
          <circle cx="17" cy="17" r="${R}" fill="none" stroke="${wbM.barCol}" stroke-width="2.0"
            stroke-linecap="round" stroke-dasharray="${C}" stroke-dashoffset="${offWb}"
            transform="rotate(-90 17 17)"/>
        </svg>
        <span class="dock-logo">${MONO_LOGOS.wb || ""}</span>
        <span class="dock-work-gem" aria-hidden="true"></span>
      </div>
      <span class="dock-pct" style="color:${wbM.txtCol}">${wbM.shortValTxt}</span>
    `;
    bindFocusAgentGesture(wbEl, "wb");
    bindDetail(wbEl, "wb");
    dockList.appendChild(wbEl);
  }

  // Notch Panel：纯 LED 信号灯 + 底部 2.5px 淡品牌色底轨四等分进度微条（全胶囊统一）
  const pills = document.getElementById("notchPills");
  pills.innerHTML = "";
  for (const s of SOURCES) {
    const acc = srcAccent(s);
    const hasCur = s.has_data && s.cur !== null && s.cur !== undefined;
    const hasWk = Boolean(s.has_weekly) && s.has_data && s.wk !== null && s.wk !== undefined;
    const isDual = hasCur && hasWk;
    const v = getSourcePeak(s);
    const hasVal = v !== null;
    const exh = Boolean(s.exhausted);
    const p = document.createElement("div");
    p.className = `notch-pill${isDual ? " is-dual" : ""}`;
    p.dataset.srcId = s.id;
    if (isExhausted(v, exh)) p.classList.add("exhausted");
    else if (hasVal && v >= 90) p.classList.add("crit");
    else if (hasVal && v >= 80) p.classList.add("warn");

    if (isDual) {
      const curExh = Boolean(s.cur_exhausted);
      const wkExh = Boolean(s.wk_exhausted);
      const pctColCur = pctTextColor(s.cur, curExh);
      const wkCol = barColor(s.wk, acc, wkExh);
      const wkWidth = Math.max(s.wk > 0 ? 3 : 0, Math.min(100, s.wk));
      const curRstTxt = window.LQCommon.formatResetCountdown(s.cur_reset_ts, s.cur_reset);
      const wkRstTxt = window.LQCommon.formatResetCountdown(s.wk_reset_ts, s.wk_reset);
      const baseTitle = `${s.name}\n${s.cur_label || "5h"}: ${s.cur.toFixed(1)}% (重置 ${curRstTxt})\n${s.wk_label || "Weekly"}: ${s.wk.toFixed(1)}% (重置 ${wkRstTxt})`;
      p.dataset.baseTitle = baseTitle;
      p.title = baseTitle;
      p.innerHTML = `
        <span class="notch-dot"></span>
        <span class="notch-short">${s.short}</span>
        <b style="color:${pctColCur}">${formatCompactPct(s.cur, curExh)}%</b>
        <span class="notch-wk-bar" aria-hidden="true">
          <span class="notch-wk-fill" style="width:${wkWidth.toFixed(1)}%;background:${wkCol}"></span>
          <i class="notch-wk-tick" style="left:25%"></i>
          <i class="notch-wk-tick" style="left:50%"></i>
          <i class="notch-wk-tick" style="left:75%"></i>
        </span>
      `;
    } else {
      const pctCol = hasVal ? pctTextColor(v, exh) : "var(--text-3)";
      const barCol = hasVal ? barColor(v, acc, exh) : acc;
      const barWidth = hasVal ? Math.max(v > 0 ? 3 : 0, Math.min(100, v)) : 0;
      const resetRaw = hasWk
        ? window.LQCommon.formatResetCountdown(s.wk_reset_ts, s.wk_reset)
        : window.LQCommon.formatResetCountdown(s.cur_reset_ts, s.cur_reset);
      const reset = resetRaw && resetRaw !== "—" ? resetRaw : "";
      const baseTitle = `${s.name}: ${hasVal ? `${v.toFixed(1)}%` : "—"}${reset ? ` (重置 ${reset})` : ""}`;
      p.dataset.baseTitle = baseTitle;
      p.title = baseTitle;
      p.innerHTML = `
        <span class="notch-dot"></span>
        <span class="notch-short">${s.short}</span>
        <b style="color:${pctCol}">${hasVal ? `${formatCompactPct(v, exh)}%` : "—"}</b>
        <span class="notch-wk-bar" aria-hidden="true">
          <span class="notch-wk-fill" style="width:${barWidth.toFixed(1)}%;background:${barCol}"></span>
          <i class="notch-wk-tick" style="left:25%"></i>
          <i class="notch-wk-tick" style="left:50%"></i>
          <i class="notch-wk-tick" style="left:75%"></i>
        </span>
      `;
    }

    bindFocusAgentGesture(p, s.id);
    bindDetail(p, s.id);
    pills.appendChild(p);
  }
  if (currentShowWb) {
    const wbM = buildWbMiniModel();
    const wbP = document.createElement("div");
    wbP.className = "notch-pill";
    wbP.dataset.srcId = "wb";
    if (wbM.hasPct) {
      if (isExhausted(wbM.usedPct, wbM.exhausted)) wbP.classList.add("exhausted");
      else if (wbM.usedPct >= 90) wbP.classList.add("crit");
      else if (wbM.usedPct >= 80) wbP.classList.add("warn");
    }
    wbP.dataset.baseTitle = wbM.tip;
    wbP.title = wbM.tip;
    wbP.innerHTML = `
      <span class="notch-dot"></span>
      <span class="notch-short">WB</span>
      <b style="color:${wbM.txtCol}">${wbM.shortValTxt}</b>
      <span class="notch-wk-bar" aria-hidden="true">
        <span class="notch-wk-fill" style="width:${wbM.barW.toFixed(1)}%;background:${wbM.barCol}"></span>
        <i class="notch-wk-tick" style="left:25%"></i>
        <i class="notch-wk-tick" style="left:50%"></i>
        <i class="notch-wk-tick" style="left:75%"></i>
      </span>
    `;
    bindFocusAgentGesture(wbP, "wb");
    bindDetail(wbP, "wb");
    pills.appendChild(wbP);
  }
  applyWorkStateToDockAndNotch();
  if (currentViewMode === "notch") {
    syncNotchWidth();
  } else if (currentViewMode === "dock-right" || currentViewMode === "dock-left") {
    syncDockHeight();
  }
}

function renderWorkStatusUI() {
  const bySource = liveWorkSummary?.by_source || {};
  clearTimeout(wbDoneTimer);
  const delay = (wbSummaryCache?.done_until || 0)*1000-Date.now();
  if (delay>0 && currentShowWb) wbDoneTimer=setTimeout(renderWorkStatusUI, Math.min(delay+50,61000));
  for (const s of currentShowWb ? [...SOURCES,{id:"wb"}] : SOURCES) {
    const pill = document.getElementById(`work_${s.id}`);
    if (!pill) continue;
    const srcLive = workStateFor(s.id,bySource);
    const st = srcLive?.top_state || "idle";
    const pres = getSourceWorkPresentation(srcLive);
    if (!pres.cls) {
      pill.style.display = "none";
      pill.className = "src-work-pill";
      pill.innerHTML = "";
      pill.title = "";
      continue;
    }
    const secs = Number(srcLive.top_state_secs || 0);
    const action = srcLive.top_action || "处理中";
    const acc = s.id==="wb" ? "var(--c-wb)" : srcAccent(s);
    const tooltip = (Array.isArray(srcLive.tooltip_lines) && srcLive.tooltip_lines.length > 0)
      ? srcLive.tooltip_lines.join("\n")
      : action;

    pill.style.setProperty("--work-acc", acc);
    if (pres.cls === "work-done") {
      if (s.id === "gem") {
        pill.className = "src-work-pill done-muted";
        pill.innerHTML = '<span class="wp-txt">活动结束</span>';
      } else {
        pill.className = "src-work-pill run done";
        pill.innerHTML = '<span class="wp-dot done"></span><span class="wp-txt">已完成</span>';
      }
    } else if (pres.cls === "work-warn") {
      const secTxt = secs > 0 ? ` ${fmtWorkSecsCompact(secs)}` : "";
      const warnLabel = action || (st === "rate_limited" ? "触发限流" : "响应超时");
      pill.className = "src-work-pill warn";
      pill.innerHTML = `<span class="wp-dot warn"></span><span class="wp-txt">${escWorkHtml(warnLabel)}${secTxt}</span>`;
    } else if (pres.cls === "work-wait") {
      const secTxt = (st === "possibly_stalled" ? secs > 0 : secs >= 5) ? ` ${fmtWorkSecsCompact(secs)}` : "";
      pill.className = "src-work-pill wait";
      pill.innerHTML = `<span class="wp-dot wait"></span><span class="wp-txt">${escWorkHtml(action)}${secTxt}</span>`;
    } else {
      const modelPart = srcLive.active_model ? ` · ${srcLive.active_model}` : "";
      const rateStr = fmtWorkRateTpm(srcLive.burn_rate_tpm);
      const ratePart = rateStr ? ` · ${rateStr}` : "";
      pill.className = "src-work-pill run";
      pill.innerHTML = `<span class="wp-dot run"></span><span class="wp-txt">${escWorkHtml(action + modelPart + ratePart)}</span>`;
    }
    pill.title = [pres.cls === "work-done" ? pres.detail : tooltip,srcLive.active_model,"中键 / Alt+左键：切回窗口"].filter(Boolean).join("\n");
    pill.style.display = "inline-flex";
  }
  applyWorkStateToDockAndNotch();
}

function applyWorkSummary(summary) {
  liveWorkSummary = summary || null;
  renderWorkStatusUI();
}

function pctTextColor(v, exhausted = false) {
  if (v === null || v === undefined) return "var(--text-3)";
  if (isExhausted(v, exhausted)) return "var(--c-exh-txt)";
  if (v >= 90) return "var(--c-crit-txt)";
  if (v >= 80) return "var(--c-warn-txt)";
  return "var(--text-1)";
}

function getSourceWinMetric(s, wk) {
  if (!s || !s.has_data) return { val: null, exh: false };
  if (wk === "weekly" && s.has_weekly) {
    if (s.wk !== null && s.wk !== undefined) return { val: s.wk, exh: Boolean(s.wk_exhausted) };
    return { val: s.cur ?? null, exh: Boolean(s.cur_exhausted) };
  }
  if (s.cur !== null && s.cur !== undefined) return { val: s.cur, exh: Boolean(s.cur_exhausted) };
  return { val: s.wk ?? null, exh: Boolean(s.wk_exhausted) };
}

function updateUI(flashIds = [], syncingPulse = false) {
  const wk = normalizeSparkWin(sparklineWindow);
  const pinned = SOURCES.find((s) => s.id === pinnedSourceId) || null;
  if (pinnedSourceId && !pinned) pinnedSourceId = null;

  let primarySrc = pinned;
  if (!primarySrc && overallPeakSourceId) {
    primarySrc = SOURCES.find((s) => s.id === overallPeakSourceId) || null;
  }
  if (!primarySrc) {
    const candidates = SOURCES.filter((s) => s.id !== "studio" && s.has_data);
    const pool = candidates.length > 0 ? candidates : SOURCES.filter((s) => s.has_data);
    let bestV = -1;
    for (const s of pool) {
      const m = getSourceWinMetric(s, wk);
      if (m.val !== null && m.val > bestV) {
        bestV = m.val;
        primarySrc = s;
      }
    }
  }

  const primMetric = primarySrc ? getSourceWinMetric(primarySrc, wk) : { val: overallPeak, exh: Boolean(overallPeakExhausted) };
  const heroVal = pinned ? primMetric.val : (primarySrc ? primMetric.val : getOverallPeak());
  const heroExh = pinned ? primMetric.exh : (primarySrc ? primMetric.exh : Boolean(overallPeakExhausted));
  const heroAccent = primarySrc ? srcAccent(primarySrc) : (cssColor("--c-gem") || "#5B9BFF");
  const heroShort = primarySrc ? primarySrc.short : overallPeakSourceShort;
  const weeklyOnly = primarySrc?.id === "codex" && primarySrc.cur == null && primarySrc.wk != null;
  const periodLabel = wk === "weekly" || weeklyOnly ? "Weekly" : "5h";
  let heroDelta = primarySrc ? (primarySrc.last_delta || `${periodLabel} —`) : (peakLastDelta || `${periodLabel} —`);
  if (!heroDelta.startsWith("5h") && !heroDelta.startsWith("Weekly")) {
    heroDelta = `${periodLabel} ${heroDelta}`;
  }

  if (primarySrc?.id === "codex" && primarySrc.has_data) {
    const label = (weeklyOnly || (wk === "weekly" && primarySrc.wk != null)) ? primarySrc.wk_label : primarySrc.cur_label;
    heroDelta = heroDelta.replace(/^(5h|Weekly)/, label);
  }
  document.getElementById("heroLabel").textContent = pinned ? pinned.name.toUpperCase() : "LIQUIDQUOTA";
  document.getElementById("btnUnpin").classList.toggle("show", Boolean(pinned));

  const peakSrcEl = document.getElementById("peakSrc");
  if (heroShort) {
    peakSrcEl.style.display = "inline-flex";
    const peakLogo = document.getElementById("peakSrcDot");
    setLogo(peakLogo, primarySrc?.id || SOURCES.find(s => s.short === heroShort)?.id || "");
    peakLogo.style.color = heroAccent;
    document.getElementById("peakSrcTxt").textContent = heroShort;
  } else {
    peakSrcEl.style.display = "none";
  }

  const nowTs = (serverNowTs && serverNowTs > 0) ? serverNowTs : (Date.now() / 1000);
  const resetStr = primarySrc
    ? ((weeklyOnly || (wk === "weekly" && primarySrc.has_weekly))
      ? window.LQCommon.formatResetCountdown(primarySrc.wk_reset_ts, primarySrc.wk_reset)
      : window.LQCommon.formatResetCountdown(primarySrc.cur_reset_ts, primarySrc.cur_reset))
    : "";
  const burn = computeBurnMetrics(primarySrc, weeklyOnly ? "weekly" : wk, heroVal, heroExh, nowTs);
  let nextSubCls = "peak-sub";
  let nextSubTxt = "";
  let nextSubTitle = "";
  if (burn) {
    const rateTxt = burn.ratePerHour >= 10
      ? `+${Math.round(burn.ratePerHour)}%/h`
      : `+${burn.ratePerHour.toFixed(1)}%/h`;
    const etaStr = burn.etaSecs !== null ? formatDurationShort(burn.etaSecs) : "";
    const parts = [`燃烧速率 ${rateTxt}`];
    if (etaStr) parts.push(`预计续航 ~${etaStr}`);
    if (resetStr && resetStr !== "—") parts.push(`重置倒计时 ${resetStr}`);
    nextSubTitle = parts.join(" · ");
    if (burn.earlyExhaust) {
      nextSubTxt = `~${etaStr} 见底`;
      nextSubCls = burn.etaSecs < 1800 ? "peak-sub eta-crit" : "peak-sub eta-warn";
    } else {
      nextSubTxt = rateTxt;
    }
  } else {
    nextSubTitle = heroDelta;
    nextSubTxt = (resetStr && resetStr !== "—")
      ? `${periodLabel} · ${resetStr}`
      : heroDelta;
  }
  peakSubNormalState = { text: nextSubTxt, cls: nextSubCls, title: nextSubTitle };

  const alertPill = document.getElementById("alertPill");
  if (isExhausted(heroVal, heroExh)) {
    alertPill.className = "alert-pill exhausted";
    alertPill.innerHTML = '<span class="alert-dot exhausted-dot"></span><span>已耗尽</span>';
  } else if (heroVal !== null && heroVal >= 90) {
    alertPill.className = "alert-pill crit";
    alertPill.innerHTML = '<span class="alert-dot"></span><span>告急</span>';
  } else if (heroVal !== null && heroVal >= 80) {
    alertPill.className = "alert-pill warn";
    alertPill.innerHTML = '<span>注意</span>';
  } else {
    alertPill.className = "alert-pill";
    alertPill.textContent = "";
  }

  const peakCol = pctTextColor(heroVal, heroExh);
  animatePeakNumber(heroVal, heroExh, peakCol);
  updateSparkTabs(wk);

  const nonStudio = SOURCES.filter((s) => s.id !== "studio");
  const chartSources = nonStudio.length > 0 ? nonStudio : SOURCES;
  const seriesList = chartSources.map((s) => ({
    id: s.id,
    color: srcAccent(s),
    pts: Array.isArray(s.history) ? s.history : [],
  }));
  if (seriesList.length === 0 && peakHistory.length > 0) {
    seriesList.push({ id: "__peak__", color: heroAccent, pts: peakHistory });
  }
  const primaryId = primarySrc ? primarySrc.id : (seriesList[0]?.id || "");
  drawSparkline(seriesList, primaryId, heroAccent, syncingPulse, wk, serverNowTs);

  const curPrimKey = primarySrc ? `${primarySrc.id}_${wk}` : "";
  let triggeredJump = false;
  if (curPrimKey && heroVal !== null && lastPrimaryKey === curPrimKey && lastSourceValMap.has(curPrimKey)) {
    const diff = heroVal - lastSourceValMap.get(curPrimKey);
    if (diff >= 0.5) {
      triggeredJump = true;
      flashPeakSubDelta(diff);
      triggerSparkPulse();
    }
  }
  if (!triggeredJump && curPrimKey !== lastPrimaryKey) {
    clearPeakSubFlash();
  }
  if (!triggeredJump) {
    applyPeakSubDisplay();
  }
  lastPrimaryKey = curPrimKey;
  for (const s of SOURCES) {
    const m = getSourceWinMetric(s, wk);
    if (m.val !== null && m.val !== undefined) {
      lastSourceValMap.set(`${s.id}_${wk}`, m.val);
    }
  }

  for (const s of SOURCES) {
    const acc = srcAccent(s);
    const dotEl = document.getElementById(`dot_${s.id}`);
    if (dotEl) dotEl.style.color = acc;

    const staleEl = document.getElementById(`stale_${s.id}`);
    if (staleEl) {
      const isStale = isSourceAuthStale(s);
      if (isStale) {
        const isAuthExp = isSourceAuthExpired(s);
        staleEl.textContent = isAuthExp ? "需重登" : "旧缓存";
        staleEl.className = isAuthExp ? "src-stale-pill auth" : "src-stale-pill";
        staleEl.title = staleSourceTooltip(s);
        staleEl.style.display = "inline-flex";
      } else {
        staleEl.style.display = "none";
      }
    }

    const hintEl = document.getElementById(`hint_${s.id}`);
    if (hintEl) {
      hintEl.textContent = hintEl.title = s.status_hint || "";
      hintEl.style.color = s.has_data && !s.stale ? srcAccent(s) : "";
    }

    const rstC = document.getElementById(`rst_${s.id}_c`);
    if (rstC) rstC.textContent = window.LQCommon.formatResetCountdown(s.cur_reset_ts, s.cur_reset);

    const nc = document.getElementById(`num_${s.id}_c`);
    const bc = document.getElementById(`bar_${s.id}_c`);
    if (nc && bc) {
      const hasCur = s.has_data && s.cur !== null && s.cur !== undefined;
      const curExh = Boolean(s.cur_exhausted);
      nc.style.color = pctTextColor(hasCur ? s.cur : null, curExh);
      renderRollingText(nc, hasCur ? `${s.cur.toFixed(1)}%` : "—");
      bc.style.width = hasCur ? `${Math.max(s.cur > 0 ? 2 : 0, s.cur)}%` : "0%";
      bc.style.backgroundColor = barColor(hasCur ? s.cur : 0, acc, curExh);
      if (flashIds.includes(s.id) && hasCur) {
        bc.classList.remove("flash"); void bc.offsetWidth; bc.classList.add("flash");
      }
    }

    if (s.has_weekly) {
      const rstW = document.getElementById(`rst_${s.id}_w`);
      if (rstW) rstW.textContent = window.LQCommon.formatResetCountdown(s.wk_reset_ts, s.wk_reset);

      const nw = document.getElementById(`num_${s.id}_w`);
      const bw = document.getElementById(`bar_${s.id}_w`);
      if (nw && bw) {
        const hasWk = s.has_data && s.wk !== null && s.wk !== undefined;
        const wkExh = Boolean(s.wk_exhausted);
        nw.style.color = pctTextColor(hasWk ? s.wk : null, wkExh);
        renderRollingText(nw, hasWk ? `${s.wk.toFixed(1)}%` : "—");
        bw.style.width = hasWk ? `${Math.max(s.wk > 0 ? 2 : 0, s.wk)}%` : "0%";
        bw.style.backgroundColor = barColor(hasWk ? s.wk : 0, acc, wkExh);
        if (flashIds.includes(s.id) && hasWk) {
          bw.classList.remove("flash"); void bw.offsetWidth; bw.classList.add("flash");
        }
      }
    }
  }
  renderDockAndNotch();
  renderWorkStatusUI();
}

function syncFullHeight() {
  if (previewMode || !window.__TAURI__ || currentViewMode !== "full") return;
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (currentViewMode !== "full") return;
    const el = document.querySelector(".full-view");
    if (!el) return;
    const h = Math.max(el.scrollHeight, Math.ceil(el.getBoundingClientRect().height));
    if (h > 40 && Math.abs(h - window.innerHeight) > 1) {
      invoke("set_full_height", { height: h })
        .then(() => {
          requestAnimationFrame(() => {
            glass?.ensureCanvasSize();
            glass?.render();
          });
        })
        .catch(() => {});
    }
  }));
}

function measureOffscreenFullHeight() {
  if (previewMode || !window.__TAURI__ || currentViewMode === "full") return;
  requestAnimationFrame(() => requestAnimationFrame(() => {
    if (currentViewMode === "full") return;
    const srcEl = document.querySelector(".full-view");
    if (!srcEl) return;
    const clone = srcEl.cloneNode(true);
    clone.querySelectorAll("[id]").forEach((n) => n.removeAttribute("id"));
    clone.querySelectorAll(".src-leaving").forEach((n) => n.remove());
    clone.querySelectorAll(".src-entering").forEach((n) => n.classList.remove("src-entering"));
    clone.style.position = "fixed";
    clone.style.left = "-9999px";
    clone.style.top = "0";
    clone.style.width = "316px";
    clone.style.height = "auto";
    clone.style.display = "flex";
    clone.style.flexDirection = "column";
    clone.style.padding = "14px 17px 12px";
    clone.style.boxSizing = "border-box";
    clone.style.visibility = "hidden";
    clone.style.pointerEvents = "none";
    clone.style.opacity = "1";
    document.body.appendChild(clone);
    const h = Math.max(clone.scrollHeight, Math.ceil(clone.getBoundingClientRect().height));
    clone.remove();
    if (h > 40) {
      invoke("set_full_height", { height: h, cacheOnly: true }).catch(() => {});
    }
  }));
}

function renderStatusPill(status, label, _message) {
  const dot = document.getElementById("liveDot");
  const txt = document.getElementById("liveTxt");
  dot.className = "live-dot";
  const sources = SOURCES.map(s=>({name:s.name,ok:s.has_data && !s.stale && !s.error && (!s.status || s.status==="live"),login:s.status==="need_login",cached:s.has_data}));
  if (currentShowWb && wbBillingCache) sources.push({name:"WorkBuddy",ok:wbBillingCache.logged_in && !wbBillingCache.error,cached:wbBillingCache.logged_in,login:!wbBillingCache.logged_in});
  const missing = sources.filter(s=>!s.ok);
  txt.title = missing.length ? "未同步成功 · " + missing.map(s=>s.name).join("、") : _message || "";
  if (!sources.length && !["syncing","login_waiting"].includes(status)) { status="cached"; label="OFFLINE"; }
  if (!["syncing","login_waiting"].includes(status) && sources.length) {
    if (!missing.length) { status="live"; label="API LIVE"; }
    else if (missing.length<sources.length) { status="cached"; label="PARTIAL"; }
    else if (sources.every(s=>s.login)) { status="need_login"; label="NEED LOGIN"; }
    else { status="cached"; label=sources.some(s=>s.cached)?"CACHED":"OFFLINE"; }
  }
  if (status === "syncing") {
    dot.classList.add("syncing");
    txt.textContent = "SYNCING";
  } else if (status === "login_waiting") {
    dot.classList.add("login-waiting");
    txt.textContent = label || "LOGIN...";
  } else if (status === "need_login") {
    dot.classList.add("need-login");
    txt.textContent = label || "NEED LOGIN";
  } else if (status === "cached") {
    dot.classList.add("cached");
    txt.textContent = label || "CACHED";
  } else {
    txt.textContent = label || "API LIVE";
  }
}

function setSyncingUI(syncing) {
  isSyncing = syncing;
  if (syncing) {
    renderStatusPill("syncing", "SYNCING", "");
  } else if (loginPhase === "waiting") {
    renderStatusPill("login_waiting", "LOGIN...", "请在打开的浏览器完成登录，关闭浏览器后将自动同步");
  } else {
    renderStatusPill(lastStatus, lastStatusLabel, lastStatusMsg);
  }
}

function applySnapshot(snap, triggerPulse = false) {
  if (!snap) return;
  // All three layouts share this list. A late boot/manual response must not
  // restore a hidden source or its peak after the toggle has changed.
  const enabled = id => previewMode || sourceConfig?.[sourceFlags[id]] !== false;
  SOURCES = Array.isArray(snap.sources) ? snap.sources.filter(s => enabled(s.id)) : [];
  if (snap.peak_source_id && !enabled(snap.peak_source_id)) {
    snap = { ...snap, peak: null, peak_exhausted: false, peak_source_id: "",
      peak_source_short: "", peak_history: [], peak_last_delta: "" };
  }
  overallPeak = (snap.peak !== undefined) ? snap.peak : null;
  overallPeakExhausted = Boolean(snap.peak_exhausted);
  overallPeakSourceId = snap.peak_source_id || "";
  overallPeakSourceShort = snap.peak_source_short || "";
  peakHistory = Array.isArray(snap.peak_history) ? snap.peak_history : [];
  peakLastDelta = snap.peak_last_delta || "5h —";
  if (snap.sparkline_window) {
    sparklineWindow = normalizeSparkWin(snap.sparkline_window);
  }
  if (snap.server_now) {
    serverNowTs = snap.server_now;
  }
  updateSparkTabs(sparklineWindow);
  lastStatus = snap.status || "cached";
  lastStatusLabel = snap.status_label || "CACHED";
  lastStatusMsg = snap.message || "";

  const nextKey = SOURCES.map(sourceLayoutKey).join("|");
  if (nextKey !== renderedSourceKey) {
    buildSources();
  }

  if (!isSyncing && loginPhase !== "waiting") {
    renderStatusPill(lastStatus, lastStatusLabel, lastStatusMsg);
  }
  const flashIds = Array.isArray(snap.flash_ids) ? snap.flash_ids.filter(enabled) : [];
  updateUI(flashIds, triggerPulse || flashIds.length > 0);
  if (currentViewMode === "full") {
    syncFullHeight();
  } else {
    measureOffscreenFullHeight();
  }
}

buildSources();
updateUI();
if (previewMode) {
  document.body.classList.remove("boot-hidden");
  applyViewMode(previewMode);
}

listen("quota-syncing", () => {
  setSyncingUI(true);
});

listen("quota-updated", (e) => {
  handledUpdateInEvent = true;
  isSyncing = false;
  if (loginPhase === "calibrating") {
    loginPhase = "";
  }
  if (e.payload) {
    applySnapshot(e.payload, manualRefreshPending);
  }
  manualRefreshPending = false;
});

bindThemeSync({
  onConfig: (cfg) => {
    if (cfg) {
      sourceConfig = cfg;
      currentShowWb = Boolean(cfg.show_workbuddy);
      renderWbMini();
    }
    if (cfg?.screenshot_hotkey?.trim()) {
      screenshotHotkey = cfg.screenshot_hotkey.trim();
    }
    if (cfg?.window_material && cfg.window_material !== currentMaterial) {
      currentMaterial = cfg.window_material;
      syncBackdropMaterial();
    }
    const nextScheme = cfg?.color_scheme || "system";
    if (nextScheme !== currentColorScheme) {
      currentColorScheme = nextScheme;
      glass?.setColorScheme(currentColorScheme);
    }
    if (window.__TAURI__) {
      invoke("get_quota_snapshot")
        .then((snap) => { if (snap) applySnapshot(snap, false); })
        .catch(() => {});
    }
  },
  onMaterial: (nextMat) => {
    const prevMat = currentMaterial;
    if (nextMat === prevMat) return;
    const crossPipeline = (prevMat === "liquid_glass") !== (nextMat === "liquid_glass");
    currentMaterial = nextMat;
    if (crossPipeline && currentViewMode !== "full") {
      shellEl.classList.add("morphing");
      syncBackdropMaterial();
      setTimeout(() => {
        shellEl.classList.remove("morphing");
        if (currentViewMode === "notch") {
          syncNotchWidth();
        } else if (currentViewMode === "dock-right" || currentViewMode === "dock-left") {
          syncDockHeight();
        }
      }, 140);
    } else {
      syncBackdropMaterial();
    }
  },
  onTheme: () => {
    updateUI();
  },
});

listen("login-status", (e) => {
  const st = e.payload;
  if (st === "opening") {
    loginPhase = "waiting";
    renderStatusPill("login_waiting", "LOGIN...", "正在启动登录窗口...");
  } else if (st === "waiting") {
    loginPhase = "waiting";
    renderStatusPill("login_waiting", "LOGIN...", "请在打开的浏览器完成登录，关闭浏览器后将自动同步");
  } else if (st === "calibrating") {
    loginPhase = "calibrating";
    setSyncingUI(true);
  } else if (st === "done" || st === "cancelled" || st === "error") {
    loginPhase = "";
    if (!isSyncing) {
      renderStatusPill(lastStatus, lastStatusLabel, lastStatusMsg);
    }
  }
});

listen("work-status-updated", (e) => {
  applyWorkSummary(e.payload);
});

listen("wb-billing-updated", (e) => {
  wbBillingCache = e.payload || null;
  if (!isSyncing && loginPhase!=="waiting") renderStatusPill(lastStatus,lastStatusLabel,lastStatusMsg);
  renderWbMini();
});
listen("workbuddy-updated", (e) => {
  wbSummaryCache = e.payload || null;
  renderWbMini();
});

if (window.__TAURI__) {
  if (!previewMode) {
    setTimeout(() => document.body.classList.remove("boot-hidden"), 800);
  }
  (async () => {
    try {
      const [cfgRes, snapRes, workRes, wbSumRes, wbBillRes] = await Promise.allSettled([
        invoke("get_config"),
        invoke("get_quota_snapshot"),
        invoke("get_live_work_summary"),
        invoke("get_workbuddy_summary"),
        invoke("get_wb_billing"),
      ]);
      if (wbSumRes.status === "fulfilled" && wbSumRes.value) {
        wbSummaryCache = wbSumRes.value;
      }
      if (wbBillRes.status === "fulfilled" && wbBillRes.value) {
        wbBillingCache = wbBillRes.value;
      }
      if (cfgRes.status === "fulfilled" && cfgRes.value) {
        sourceConfig ??= cfgRes.value;
        const cfg = sourceConfig;
        if (cfg.screenshot_hotkey?.trim()) {
          screenshotHotkey = cfg.screenshot_hotkey.trim();
        }
        if (cfg.window_material) {
          currentMaterial = cfg.window_material;
        }
        currentColorScheme = cfg.color_scheme || "system";
        glass?.setColorScheme(currentColorScheme);
        currentShowWb = Boolean(cfg.show_workbuddy);
        renderWbMini();
        if (cfg.sparkline_window) {
          sparklineWindow = normalizeSparkWin(cfg.sparkline_window);
          updateSparkTabs(sparklineWindow);
        }
        if (!previewMode && cfg.last_mode && cfg.last_mode !== currentViewMode) {
          applyViewMode(cfg.last_mode);
        } else {
          syncBackdropMaterial();
        }
      }
      if (snapRes.status === "fulfilled" && snapRes.value) {
        applySnapshot(snapRes.value, false);
      }
      if (workRes.status === "fulfilled" && workRes.value) {
        applyWorkSummary(workRes.value);
      }
      if (!previewMode) {
        if (currentMaterial === "liquid_glass" && glass?.captureBackdropOnce) {
          await Promise.race([
            glass.captureBackdropOnce().catch(() => {}),
            new Promise((r) => setTimeout(r, 350)),
          ]);
        }
        await new Promise((r) => setTimeout(r, 24));
      }
    } finally {
      if (!previewMode) {
        document.body.classList.remove("boot-hidden");
      }
    }
  })();
  setInterval(() => {
    if (!isSyncing) {
      invoke("get_quota_snapshot")
        .then((snap) => { if (snap) applySnapshot(snap, false); })
        .catch(() => {});
    }
  }, 60000);
} else {
  document.body.classList.remove("boot-hidden");
}

// 接收 Rust 磁吸变形事件
function getViewModeInt() {
  if (currentViewMode === "notch") return 1;
  if (currentViewMode === "dock-right") return 2;
  if (currentViewMode === "dock-left") return 3;
  return 0;
}

function syncBackdropMaterial() {
  const useNative = currentMaterial !== "liquid_glass";
  glass?.setNativeBackdrop(useNative, currentMaterial);
  if (currentViewMode === "notch") {
    requestAnimationFrame(() => syncNotchWidth());
  } else if (currentViewMode === "dock-right" || currentViewMode === "dock-left") {
    requestAnimationFrame(() => syncDockHeight());
  }
}

function applyViewMode(mode) {
  if (mode !== currentViewMode) keepHeldDrag();
  expanding = false;
  currentViewMode = mode || "full";
  glass?.setInViewTransition(350);
  document.body.classList.remove("mode-full", "mode-dock-right", "mode-dock-left", "mode-notch");
  document.body.classList.add(`mode-${currentViewMode}`);
  syncBackdropMaterial();
  glass?.setEarTargetImmediate(currentViewMode === "full" ? 0.0 : 1.0);
  requestAnimationFrame(() => {
    glass?.ensureCanvasSize();
    glass?.render();
  });
  if (currentViewMode === "full") {
    syncFullHeight();
    setTimeout(() => {
      if (currentViewMode === "full") syncFullHeight();
    }, 90);
  } else if (currentViewMode === "notch") {
    syncNotchWidth();
  } else if (currentViewMode === "dock-right" || currentViewMode === "dock-left") {
    syncDockHeight();
  }
}
listenWin("window-resizing", () => {
  glass?.setInViewTransition(280);
});
listenWin("view-mode-start", () => {
  if (previewMode) return;
  keepHeldDrag();
  glass?.setInViewTransition(360);
  glass?.commitDirectTexToCanvas();
  shellEl.classList.add("morphing");
  if (!glass?.hasPreSnap()) {
    glass?.prepMonitorSnapshot(false);
  }
});
listenWin("view-mode", (e) => {
  if (previewMode) return;
  applyViewMode(e.payload);
  requestAnimationFrame(() => {
    void shellEl.offsetWidth;
    shellEl.classList.remove("morphing");
    if (currentViewMode === "full") {
      syncFullHeight();
    } else if (currentViewMode === "notch") {
      syncNotchWidth();
    } else if (currentViewMode === "dock-right" || currentViewMode === "dock-left") {
      syncDockHeight();
    }
  });
  if (currentMaterial === "liquid_glass") {
    setTimeout(() => glass?.refreshBackdrop(true), 30);
  }
});

function syncSettledSize() {
  if (previewMode) return;
  if (currentViewMode === "full") syncFullHeight();
  else if (currentViewMode === "notch") syncNotchWidth();
  else syncDockHeight();
}
listenWin("view-mode-end", syncSettledSize);
listenWin("drag-ended", syncSettledSize);

document.querySelectorAll("#sparkTabs .spark-tab").forEach((btn) => {
  btn.addEventListener("click", (e) => {
    e.stopPropagation();
    const wk = btn.dataset.win;
    if (!wk || wk === sparklineWindow) return;
    sparklineWindow = wk;
    updateSparkTabs(wk);
    updateUI();
    if (window.__TAURI__) {
      invoke("set_sparkline_window", { windowKey: wk })
        .then((snap) => { if (snap) applySnapshot(snap, false); })
        .catch(() => {});
    }
  });
});

document.getElementById("btnUnpin").addEventListener("click", () => {
  pinnedSourceId = null;
  updateUI();
});

async function triggerRefresh() {
  if (isSyncing || !window.__TAURI__) return;
  handledUpdateInEvent = false;
  manualRefreshPending = true;
  setSyncingUI(true);
  try {
    const snap = await invoke("refresh_quota");
    if (snap && !handledUpdateInEvent) {
      isSyncing = false;
      applySnapshot(snap, true);
    }
  } catch (err) {
    console.error("refresh_quota failed:", err);
  } finally {
    manualRefreshPending = false;
    setSyncingUI(false);
  }
}

// ================= 统一独立右键菜单 =================
shellEl.addEventListener("contextmenu", (e) => {
  e.preventDefault();
  e.stopPropagation();
  if (window.__TAURI__) {
    invoke("open_compact_menu", { x: e.screenX, y: e.screenY }).catch(() => {});
  }
});

// ================= 截图快捷键全局触发 =================
bindScreenshotHotkey({
  getHotkey: () => screenshotHotkey || "Ctrl+Shift+S",
  glass,
  onBeforeCapture: () => {
    if (copiedTimer) {
      clearTimeout(copiedTimer);
      copiedTimer = 0;
    }
  },
  onCaptured: () => {
    const txtEl = document.getElementById("liveTxt");
    if (txtEl) txtEl.textContent = "COPIED";
    copiedTimer = setTimeout(() => {
      copiedTimer = 0;
      if (isSyncing) {
        renderStatusPill("syncing", "SYNCING", "");
      } else if (loginPhase === "waiting") {
        renderStatusPill("login_waiting", "LOGIN...", "请在打开的浏览器完成登录，关闭浏览器后将自动同步");
      } else {
        renderStatusPill(lastStatus, lastStatusLabel, lastStatusMsg);
      }
    }, 1500);
  },
  onError: (err) => {
    console.error("take_screenshot failed:", err);
  },
});

document.getElementById("btnDockExpand").addEventListener("click", expandFull);
document.getElementById("btnNotchExpand").addEventListener("click", expandFull);

// 主卡片双击顶部大百分比 -> 手动召唤猫耳梦话
document.getElementById("peakVal").addEventListener("dblclick", (e) => {
  e.stopPropagation();
  if (window.__TAURI__) {
    invoke("trigger_poke_bubble").catch(() => {});
  }
});

// 侧边栏 / 灵动岛四色星标：单击（未拖动）召唤猫耳梦话，拖动走窗口拖曳，双击不触发展开
function bindStarPoke(el) {
  if (!el) return;
  bindClickOrDrag(el, () => {
    if (window.__TAURI__) {
      invoke("trigger_poke_bubble").catch(() => {});
    }
  }, { stopProp: true });
  el.addEventListener("dblclick", (e) => {
    e.stopPropagation();
  });
}
bindStarPoke(document.getElementById("dockStar"));
bindStarPoke(document.getElementById("notchStar"));

function openInsightsFromWorkBadge(pool) {
  if (window.__TAURI__) {
    invoke("open_insights_window", { pool }).catch(() => {});
  }
}

function focusAgentWindow(source) {
  if (window.__TAURI__) {
    invoke("focus_agent_window", { source }).catch(() => {});
  }
}

function bindFocusAgentGesture(el, id) {
  if (!el || !id) return;
  let midDown = false;
  let altDown = false;
  el.addEventListener("mousedown", e => {
    if (e.button === 1) {
      midDown = true;
      e.preventDefault();
      e.stopPropagation();
    } else if (e.button === 0 && e.altKey) {
      altDown = true;
      e.preventDefault();
      e.stopImmediatePropagation();
    }
  }, true);
  el.addEventListener("mouseup", e => {
    if (e.button === 1 && midDown) {
      midDown = false;
      e.preventDefault();
      e.stopImmediatePropagation();
      focusAgentWindow(id);
    } else if (e.button === 0 && altDown) {
      altDown = false;
      e.preventDefault();
      e.stopImmediatePropagation();
      focusAgentWindow(id);
    }
  }, true);
  el.addEventListener("mouseleave", () => {
    midDown = false;
    altDown = false;
  });
}

function bindWorkPill(workBtn,id) {
  if (!workBtn) return;
  bindClickOrDrag(workBtn, e => {
    if (e && e.altKey) {
      focusAgentWindow(id);
    } else {
      openInsightsFromWorkBadge(id);
    }
  }, {stopProp:true});
  workBtn.addEventListener("click", e=>{
    e.stopPropagation();
    if (e.detail===0) {
      if (e.altKey) focusAgentWindow(id);
      else openInsightsFromWorkBadge(id);
    }
  });
  workBtn.addEventListener("dblclick", e=>e.stopPropagation());
}
bindFocusAgentGesture(document.getElementById("wbMini"), "wb");
bindWorkPill(document.getElementById("work_wb"), "wb");
bindDetail(document.getElementById("wbMini"), "wb");

function refreshMainLiveCountdowns(nowMs = Date.now()) {
  if (!Array.isArray(SOURCES) || SOURCES.length === 0) return;
  for (const s of SOURCES) {
    if (!s || !s.id) continue;
    const curTxt = window.LQCommon.formatResetCountdown(s.cur_reset_ts, s.cur_reset, nowMs);
    const rstC = document.getElementById(`rst_${s.id}_c`);
    if (rstC && rstC.textContent !== curTxt) {
      rstC.textContent = curTxt;
    }
    if (s.has_weekly) {
      const wkTxt = window.LQCommon.formatResetCountdown(s.wk_reset_ts, s.wk_reset, nowMs);
      const rstW = document.getElementById(`rst_${s.id}_w`);
      if (rstW && rstW.textContent !== wkTxt) {
        rstW.textContent = wkTxt;
      }
    }
  }
}

setInterval(() => {
  if (typeof document !== "undefined" && document.hidden) return;
  refreshMainLiveCountdowns();
}, 15000);

// E5: 软件内更新提醒（Full 胶囊 + Dock/Notch 星核绿点，不触碰手势切片区）
(() => {
  const pill = document.getElementById("btnUpdatePill");
  const dockDot = document.getElementById("dockUpdateDot");
  const notchDot = document.getElementById("notchUpdateDot");
  const dockStar = document.getElementById("dockStar");
  const notchStar = document.getElementById("notchStar");

  function applyUpdateBadge(status) {
    const show = Boolean(status && status.effective_notify && status.latest_version);
    const ver = show ? String(status.latest_version).replace(/^v/i, "") : "";
    if (pill) {
      pill.style.display = show ? "inline-flex" : "none";
      if (show) {
        pill.textContent = `↑ v${ver}`;
        pill.title = `发现新版本 v${ver}，点击前往更新`;
      }
    }
    if (dockDot) dockDot.style.display = show ? "block" : "none";
    if (notchDot) notchDot.style.display = show ? "block" : "none";
    const baseTip = "LiquidQuota";
    const starTip = show ? `${baseTip} · 发现新版本 v${ver}` : "";
    if (dockStar) {
      if (show) dockStar.title = starTip;
      else if (dockStar.title.includes("发现新版本")) dockStar.removeAttribute("title");
    }
    if (notchStar) {
      if (show) notchStar.title = starTip;
      else if (notchStar.title.includes("发现新版本")) notchStar.removeAttribute("title");
    }
  }

  if (pill) {
    pill.addEventListener("click", (e) => {
      e.stopPropagation();
      if (window.__TAURI__) {
        invoke("open_settings_update").catch(() => {});
      }
    });
    pill.addEventListener("mousedown", (e) => e.stopPropagation());
    pill.addEventListener("dblclick", (e) => e.stopPropagation());
  }

  if (window.__TAURI__) {
    listen("update-status-changed", (e) => applyUpdateBadge(e.payload));
    invoke("get_update_status").then(applyUpdateBadge).catch(() => {});
  }
})();
