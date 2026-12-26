/* ==================== Tab 4: 历史对比与多系列折线图引擎（insights-tab-history.js） ==================== */
let capChartPinnedState = null; // { dt: string, relY: number, scope: string, lastHtml: string }
const MODEL_5H_STYLES = [
  { dashArray: "1 6", strokeWidth: 1.85, lineCap: "round" },
  { dashArray: "5 4", strokeWidth: 1.6, lineCap: "butt" },
  { dashArray: "9 4 1 4", strokeWidth: 1.6, lineCap: "round" },
  { dashArray: "3 3", strokeWidth: 1.65, lineCap: "butt" },
  { dashArray: "8 3 2 3 2 3", strokeWidth: 1.6, lineCap: "round" },
  { dashArray: "12 4", strokeWidth: 1.6, lineCap: "butt" },
];
const MODEL_7D_STYLES = [
  { dashArray: "10 5 2 5", strokeWidth: 1.65, lineCap: "round" },
  { dashArray: "1 8", strokeWidth: 1.9, lineCap: "round" },
  { dashArray: "14 4 4 4", strokeWidth: 1.6, lineCap: "butt" },
  { dashArray: "6 3 1 3", strokeWidth: 1.65, lineCap: "round" },
  { dashArray: "4 6", strokeWidth: 1.6, lineCap: "butt" },
  { dashArray: "12 3 2 3 2 3", strokeWidth: 1.6, lineCap: "round" },
];

function resolveCapPointPlan(pt, capObj) {
  const norm = (p) => String(p || "").trim().toUpperCase();
  const pp = norm(pt?.plan);
  if (pp) return pp;
  const epoch = Number(capObj?.plan_epoch || 0);
  const hist = Array.isArray(capObj?.plan_history) ? capObj.plan_history : [];
  if (epoch <= 1 && hist.length === 0) {
    return norm(capObj?.plan);
  }
  const cur = norm(capObj?.plan);
  const firstHist = norm(hist[0]?.plan);
  if (firstHist && firstHist !== cur) return firstHist;
  return "历史";
}

function shortModelRefLabel(raw) {
  const s = String(raw || "").replace(/^模型[·\s]+/, "").trim();
  const m = s.match(/^gemini-(?:\d+(?:\.\d+)?-)?([a-z0-9-]+)$/i);
  if (m) {
    return m[1].split("-").filter(Boolean).map((p) => p.charAt(0).toUpperCase() + p.slice(1)).join("-");
  }
  return s;
}

let wbPrevVisSnapshot = null;
let wbLegLastClick = { key: "", ts: 0 };
let wbLegClickTimer = 0;
let wbLegPendingKey = "";

function isWbRouteTierId(modelId) {
  const base = String(modelId || "").split("::")[0].trim().toLowerCase();
  return base === "deep-model" || base === "balanced-model" || base === "fast-model"
    || base === "极致" || base === "均衡" || base === "快速";
}

const isHollowPeriod = (sd) => Boolean(sd?.period === "7d" || sd?.hollow);

window.renderSeriesLegendSwatch = function(sd) {
  const color = sd?.color || "currentColor";
  const isDashed = Boolean(sd?.isModel || sd?.dashed || sd?.dash || sd?.dashArray);
  const isHollow = isHollowPeriod(sd);
  const dashAttr = isDashed ? ' stroke-dasharray="3 2.5"' : "";
  const circleAttr = isHollow
    ? `fill="var(--card-bg, #ffffff)" stroke="${color}" stroke-width="1.8"`
    : `fill="${color}"`;
  return `<svg width="26" height="10" viewBox="0 0 26 10" class="legend-swatch" aria-hidden="true"><line x1="1" y1="5" x2="25" y2="5" stroke="${color}" stroke-width="2" stroke-linecap="butt"${dashAttr}/><circle cx="13" cy="5" r="2.8" ${circleAttr}/></svg>`;
};

function renderMultiSeriesHistoryChart(opts) {
  const {
    svgEl,
    wrapEl,
    tooltipEl,
    dates,
    series,
    minMaxFloor = 1,
    extraScaleValues = [],
    globalRefLine = null,
    formatYTick,
    tooltipHeaderRight = "",
    renderTooltipRow,
  } = opts;
  if (!svgEl || !wrapEl || !tooltipEl || !Array.isArray(dates) || dates.length === 0) return;

  const scope = `${activePool}|${activeTab}|${capSpanDays}|${wbHistorySubTab}|${tooltipHeaderRight}`;
  if (capChartPinnedState && capChartPinnedState.scope !== scope) {
    capChartPinnedState = null;
    tooltipEl.classList.remove("show", "pinned");
  }

  const W = Math.max(240, Math.round(wrapEl.clientWidth || 840));
  const H = Math.max(64, Math.round(wrapEl.clientHeight || 120));
  svgEl.setAttribute("viewBox", `0 0 ${W} ${H}`);
  const padL = 44;
  const padR = 16;
  const padT = 10;
  const padB = 18;
  const plotW = W - padL - padR;
  const plotH = H - padT - padB;

  const allVals = [];
  series.forEach((sd) => {
    if (!sd.visible) return;
    if (sd.refLineValue != null && Number.isFinite(Number(sd.refLineValue)) && Number(sd.refLineValue) > 0) {
      allVals.push(Number(sd.refLineValue));
    }
    if (sd.hasHist && sd.points instanceof Map) {
      sd.points.forEach((entry) => {
        const v = Number(entry?.value);
        if (Number.isFinite(v) && v > 0) allVals.push(v);
      });
    }
  });
  (Array.isArray(extraScaleValues) ? extraScaleValues : []).forEach((v) => {
    if (Number.isFinite(Number(v)) && Number(v) > 0) allVals.push(Number(v));
  });
  if (globalRefLine && Number.isFinite(Number(globalRefLine.value)) && Number(globalRefLine.value) > 0) {
    allVals.push(Number(globalRefLine.value));
  }
  const maxVal = opts.fixedMax ?? (Math.max(minMaxFloor, ...allVals) * 1.18);

  let svgHtml = "";
  for (const f of [0, 0.25, 0.5, 0.75, 1.0]) {
    const y = padT + plotH * (1 - f);
    const isSub = f === 0.25 || f === 0.75;
    svgHtml += `<line x1="${padL}" y1="${y.toFixed(1)}" x2="${W - padR}" y2="${y.toFixed(1)}" stroke="var(--grid-line)" stroke-width="1" ${f > 0 ? `stroke-dasharray="${isSub ? "2 4" : "3 3"}"` : ""} ${isSub ? 'opacity="0.58"' : ""}/>`;
    if (!isSub) {
      const lbl = formatYTick(maxVal * f, f === 0);
      svgHtml += `<text x="${padL - 6}" y="${(y + 3).toFixed(1)}" text-anchor="end" class="chart-grid-txt">${esc(lbl)}</text>`;
    }
  }

  const targetTicksD = Math.max(5, Math.min(10, Math.floor(plotW / 74)));
  const stepD = Math.max(1, Math.ceil(Math.max(1, dates.length - 1) / Math.max(1, targetTicksD - 1)));
  dates.forEach((dt, i) => {
    const x = dates.length === 1 ? padL + plotW / 2 : padL + (plotW * i) / (dates.length - 1);
    const showTick = i === 0 || i === dates.length - 1 || (i % stepD === 0 && (dates.length - 1 - i) >= Math.ceil(stepD * 0.45));
    if (showTick && dates.length > 1 && i > 0 && i < dates.length - 1) {
      svgHtml += `<line x1="${x.toFixed(1)}" y1="${padT}" x2="${x.toFixed(1)}" y2="${padT + plotH}" stroke="var(--grid-line)" stroke-width="1" stroke-dasharray="2 3" opacity="0.68"/>`;
    }
  });

  // 可选同色水平虚线参考线（如官方标称倍率）
  series.forEach((sd) => {
    if (!sd.visible) return;
    const rv = Number(sd.refLineValue);
    if (!Number.isFinite(rv) || rv <= 0) return;
    const ry = padT + plotH - (rv / maxVal) * plotH;
    svgHtml += `<line x1="${padL}" y1="${ry.toFixed(1)}" x2="${W - padR}" y2="${ry.toFixed(1)}" stroke="${sd.color}" stroke-width="1.25" stroke-dasharray="${sd.refDashArray || "6 4"}" opacity="0.62"/>`;
  });

  if (globalRefLine && Number.isFinite(Number(globalRefLine.value)) && Number(globalRefLine.value) > 0) {
    const grv = Number(globalRefLine.value);
    const gry = padT + plotH - (grv / maxVal) * plotH;
    const gColor = globalRefLine.color || "#f59e0b";
    svgHtml += `<line x1="${padL}" y1="${gry.toFixed(1)}" x2="${W - padR}" y2="${gry.toFixed(1)}" stroke="${gColor}" stroke-width="1.4" stroke-dasharray="${globalRefLine.dashArray || "5 4"}" opacity="0.82"/>`;
    if (globalRefLine.label) {
      svgHtml += `<text x="${W - padR - 4}" y="${Math.max(padT + 9, gry - 4).toFixed(1)}" text-anchor="end" class="chart-grid-txt" style="fill:${gColor};font-weight:600;">${esc(globalRefLine.label)}</text>`;
    }
  }

  const pointLabels = [];
  const hasSeveral = series.filter(s=>s.visible && s.hasHist).length > 1;
  series.forEach((sd) => {
    if (!sd.visible || !sd.hasHist || !(sd.points instanceof Map)) return;
    const validPts = [];
    const contiguousRuns = [];
    const missingSegments = [];
    let curRun = [];
    let prevValid = null;

    dates.forEach((dt, i) => {
      const entry = sd.points.get(dt);
      const v = entry ? Number(entry.value) : NaN;
      const x = dates.length === 1 ? padL + plotW / 2 : padL + (plotW * i) / (dates.length - 1);
      if (Number.isFinite(v) && v >= 0 && entry && entry.value !== undefined && entry.value !== null) {
        const y = padT + plotH - (v / maxVal) * plotH;
        const isLowSample = Boolean(
          entry.low_sample || (entry.rate_quality && entry.rate_quality !== "measured"),
        );
        const pt = { x, y, i, v, dt, entry, lowSample: isLowSample };
        validPts.push(pt);
        const sameBasis = prevValid && prevValid.entry.basis === entry.basis && prevValid.entry.combined === entry.combined;
        if (sameBasis && prevValid.i === i - 1) {
          curRun.push(pt);
        } else {
          if (curRun.length > 0) contiguousRuns.push(curRun);
          curRun = [pt];
          if (sameBasis && prevValid.i < i - 1) missingSegments.push([prevValid, pt]);
        }
        prevValid = pt;
      }
    });
    if (curRun.length > 0) contiguousRuns.push(curRun);
    if (validPts.length === 0) return;

    if (dates.length === 1 && validPts.length === 1) {
      const pt = validPts[0];
      const isLow = Boolean(pt.lowSample);
      const isHollow = Boolean(isHollowPeriod(sd) || isLow);
      svgHtml += `<circle cx="${pt.x.toFixed(1)}" cy="${pt.y.toFixed(1)}" r="6" fill="${sd.color}" opacity="${isLow ? "0.14" : "0.22"}"/>`;
      svgHtml += isHollow
        ? `<circle cx="${pt.x.toFixed(1)}" cy="${pt.y.toFixed(1)}" r="3.4" fill="var(--pop-bg)" stroke="${sd.color}" stroke-width="${isLow ? "1.5" : "1.6"}" ${isLow ? 'opacity="0.78"' : ""}/>`
        : `<circle cx="${pt.x.toFixed(1)}" cy="${pt.y.toFixed(1)}" r="3.5" fill="${sd.color}" stroke="#FFFFFF" stroke-width="1.1"/>`;
      const lblTxt = typeof sd.singlePointText === "function" ? sd.singlePointText(pt) : `${sd.label}: ${pt.v.toFixed(2)}`;
      // Keep the true marker position. Offset labels, or defer to the
      // tooltip if a very short window cannot fit all overlapping series.
      const side = pt.x < W * 0.69 ? 1 : -1;
      const x = pt.x + side * 8;
      const label = hasSeveral && sd.isModel ? sd.label+" · "+formatYTick(pt.v,false) : lblTxt;
      const width = label.length * 6.5;
      const left = side===1 ? x : x-width;
      const right = left + width;
      if (left>=padL && right<=W-padR) {
        for (const offset of [-7,11,-21,25,-35,39,-49,53]) {
          const y = pt.y + offset;
          if (y<10 || y>H-padB || pointLabels.some(l=>Math.abs(l.y-y)<12 && left<l.right && right>l.left)) continue;
          pointLabels.push({left,right,y});
          svgHtml += `<text x="${x.toFixed(1)}" y="${y.toFixed(1)}" text-anchor="${side===1?"start":"end"}" class="chart-x-txt cap-point-label" style="fill:${sd.color};font-weight:600;">${esc(label)}</text>`;
          break;
        }
      }
      return;
    }

    for (const run of contiguousRuns) {
      if (run.length >= 2) {
        const sw = sd.strokeWidth || (sd.dashed ? 1.8 : 2.0);
        const cap = sd.lineCap || "round";
        const lineOp = sd.projected ? "0.52" : (sd.isModel ? "0.90" : "0.88");
        const dashAttr = sd.dashArray ? `stroke-dasharray="${sd.dashArray}" opacity="${lineOp}"` : (sd.projected ? `opacity="${lineOp}"` : "");
        svgHtml += `<path d="${buildMonotoneCubicPath(run)}" fill="none" stroke="${sd.color}" stroke-width="${sw}" ${dashAttr} stroke-linecap="${cap}"/>`;
      }
    }
    for (const [a, b] of missingSegments) {
      svgHtml += `<line x1="${a.x.toFixed(1)}" y1="${a.y.toFixed(1)}" x2="${b.x.toFixed(1)}" y2="${b.y.toFixed(1)}" stroke="${sd.color}" stroke-width="1.3" stroke-dasharray="2 3" opacity="${sd.projected ? "0.38" : "0.55"}"/>`;
    }
    const dotOpAttr = sd.projected ? ' opacity="0.60"' : "";
    for (const pt of validPts) {
      if (pt.lowSample) {
        svgHtml += `<circle cx="${pt.x.toFixed(1)}" cy="${pt.y.toFixed(1)}" r="2.6" fill="var(--pop-bg)" stroke="${sd.color}" stroke-width="1.5" opacity="0.78"/>`;
      } else if (isHollowPeriod(sd)) {
        svgHtml += `<circle cx="${pt.x.toFixed(1)}" cy="${pt.y.toFixed(1)}" r="2.6" fill="var(--pop-bg)" stroke="${sd.color}" stroke-width="1.4"${dotOpAttr}/>`;
      } else {
        svgHtml += `<circle cx="${pt.x.toFixed(1)}" cy="${pt.y.toFixed(1)}" r="2.6" fill="${sd.color}"${dotOpAttr}/>`;
      }
    }
  });

  const dateXs = dates.map((dt, i) => {
    const x = dates.length === 1 ? padL + plotW / 2 : padL + (plotW * i) / (dates.length - 1);
    const showTick = i === 0 || i === dates.length - 1 || (i % stepD === 0 && (dates.length - 1 - i) >= Math.ceil(stepD * 0.45));
    if (showTick) {
      const anchor = dates.length === 1 ? "middle" : (i === 0 ? "start" : (i === dates.length - 1 ? "end" : "middle"));
      svgHtml += `<text x="${x.toFixed(1)}" y="${H - 3}" text-anchor="${anchor}" class="chart-x-txt">${esc(opts.formatXTick ? opts.formatXTick(dt) : dt.slice(5))}</text>`;
    }
    return { dt, x };
  });

  const yBase = padT + plotH;
  svgHtml += `<line id="capHoverCross" x1="0" y1="${padT}" x2="0" y2="${yBase}" stroke="var(--text-2)" stroke-width="1" stroke-dasharray="2 2" opacity="0.65" style="display:none;"/>`;
  series.forEach((sd, idx) => {
    const hollow = isHollowPeriod(sd);
    svgHtml += `<circle id="capDot_${idx}" cx="0" cy="0" r="3.6" fill="${hollow ? "var(--pop-bg)" : sd.color}" stroke="${hollow ? sd.color : "#FFFFFF"}" stroke-width="1.4" style="display:none;"/>`;
  });
  svgHtml += `<rect id="capHitOverlay" x="${padL}" y="${padT}" width="${plotW}" height="${plotH + padB}" fill="transparent" style="cursor:crosshair;"/>`;
  svgEl.innerHTML = svgHtml;

  const capHit = svgEl.querySelector("#capHitOverlay");
  const capCross = svgEl.querySelector("#capHoverCross");
  if (typeof window.__capChartDocClick === "function") {
    document.removeEventListener("click", window.__capChartDocClick);
  }
  const pickNearest = (e) => {
    const svgRect = svgEl.getBoundingClientRect();
    const relX = ((e.clientX - svgRect.left) / Math.max(1, svgRect.width)) * W;
    let best = dateXs[0];
    let bestDist = Infinity;
    for (const item of dateXs) {
      const dist = Math.abs(item.x - relX);
      if (dist < bestDist) {
        bestDist = dist;
        best = item;
      }
    }
    return best ? { best, svgRect } : null;
  };
  const hideTooltip = () => {
    capChartPinnedState = null;
    capCross.style.display = "none";
    series.forEach((_, idx) => {
      const dotEl = svgEl.querySelector(`#capDot_${idx}`);
      if (dotEl) dotEl.style.display = "none";
    });
    tooltipEl.classList.remove("show", "pinned");
  };
  window.__unpinCapChartTooltip = hideTooltip;
  const bindCapUnpinBtn = () => {
    tooltipEl.querySelector("#btnCapTtUnpin")?.addEventListener("click", (ev) => {
      ev.stopPropagation();
      hideTooltip();
    });
  };
  const renderPoint = (best, svgRect, relY, isPinned, isRefreshRestore = false) => {
    capCross.setAttribute("x1", best.x.toFixed(1));
    capCross.setAttribute("x2", best.x.toFixed(1));
    capCross.style.display = "";

    let ttRows = "";
    const visibleItems = [];
    series.forEach((sd, idx) => {
      const dotEl = svgEl.querySelector(`#capDot_${idx}`);
      if (!sd.visible) {
        if (dotEl) dotEl.style.display = "none";
        return;
      }
      const entry = sd.hasHist && sd.points instanceof Map ? sd.points.get(best.dt) : undefined;
      const pv = entry && entry.value !== undefined && entry.value !== null ? Number(entry.value) : undefined;
      if (pv !== undefined && Number.isFinite(pv)) {
        if (dotEl) {
          const dotHollow = Boolean(
            isHollowPeriod(sd)
            || entry?.low_sample
            || (entry?.rate_quality && entry.rate_quality !== "measured"),
          );
          dotEl.setAttribute("fill", dotHollow ? "var(--pop-bg)" : sd.color);
          dotEl.setAttribute("stroke", dotHollow ? sd.color : "#FFFFFF");
          dotEl.setAttribute("cx", best.x.toFixed(1));
          dotEl.setAttribute("cy", (padT + plotH - (pv / maxVal) * plotH).toFixed(1));
          dotEl.style.display = "";
        }
      } else if (dotEl) {
        dotEl.style.display = "none";
      }
      visibleItems.push({ sd, entry, pv, origIdx: idx });
    });
    visibleItems.sort((a, b) => {
      const aValid = a.pv !== undefined && Number.isFinite(a.pv);
      const bValid = b.pv !== undefined && Number.isFinite(b.pv);
      if (aValid !== bValid) return aValid ? -1 : 1;
      if (aValid && bValid && b.pv !== a.pv) return b.pv - a.pv;
      return a.origIdx - b.origIdx;
    });
    visibleItems.forEach((item) => {
      ttRows += renderTooltipRow(item.sd, item.entry, item.pv);
    });

    const rightHead = isPinned
      ? `<span style="display:inline-flex;align-items:center;gap:6px;"><span>${esc(tooltipHeaderRight)}</span><button type="button" class="tt-pin-close" id="btnCapTtUnpin" title="解除锁定 (Esc)" aria-label="关闭">×</button></span>`
      : `<span>${esc(tooltipHeaderRight)}</span>`;
    const nextHtml = `<div class="tt-head"><span>${esc(best.dt)}</span>${rightHead}</div><div class="tt-rows">${ttRows || `<div class="tt-row"><span>当日无样本</span><b>—</b></div>`}</div>`;
    const sameContent = isRefreshRestore
      && capChartPinnedState
      && capChartPinnedState.lastHtml === nextHtml
      && tooltipEl.classList.contains("pinned");
    if (!sameContent) {
      const prevScroll = tooltipEl.scrollTop || 0;
      tooltipEl.innerHTML = nextHtml;
      const wrapRect = wrapEl.getBoundingClientRect();
      const px = (best.x / W) * svgRect.width;
      const py = relY;
      positionTooltipAvoidCursor(tooltipEl, px, py, wrapRect.width || W, wrapRect.height || H);
      tooltipEl.classList.add("show");
      tooltipEl.classList.toggle("pinned", Boolean(isPinned));
      if (isRefreshRestore) tooltipEl.scrollTop = prevScroll;
      if (isPinned) bindCapUnpinBtn();
    } else {
      tooltipEl.classList.add("show", "pinned");
    }
    if (isPinned) {
      capChartPinnedState = { dt: best.dt, relY, scope, lastHtml: nextHtml };
    }
  };

  capHit?.addEventListener("mousedown", (e) => {
    e.stopPropagation();
  });

  capHit?.addEventListener("mousemove", (e) => {
    if (capChartPinnedState) return;
    const hit = pickNearest(e);
    if (!hit) return;
    renderPoint(hit.best, hit.svgRect, e.clientY - hit.svgRect.top, false);
  });

  capHit?.addEventListener("click", (e) => {
    e.stopPropagation();
    const hit = pickNearest(e);
    if (!hit) return;
    if (capChartPinnedState && capChartPinnedState.dt === hit.best.dt) {
      hideTooltip();
    } else {
      renderPoint(hit.best, hit.svgRect, e.clientY - hit.svgRect.top, true);
    }
  });

  capHit?.addEventListener("mouseleave", () => {
    if (capChartPinnedState) return;
    hideTooltip();
  });

  const docClick = (e) => {
    if (!capChartPinnedState) return;
    if (e.target && (tooltipEl.contains?.(e.target) || capHit?.contains?.(e.target))) return;
    hideTooltip();
  };
  window.__capChartDocClick = docClick;
  document.addEventListener("click", docClick);

  if (capChartPinnedState && capChartPinnedState.scope === scope) {
    const matchItem = dateXs.find((item) => item.dt === capChartPinnedState.dt);
    if (matchItem) {
      renderPoint(matchItem, svgEl.getBoundingClientRect(), capChartPinnedState.relY, true, true);
    } else {
      capCross.style.display = "none";
      series.forEach((_, idx) => {
        const dotEl = svgEl.querySelector(`#capDot_${idx}`);
        if (dotEl) dotEl.style.display = "none";
      });
      tooltipEl.classList.add("show", "pinned");
      bindCapUnpinBtn();
    }
  }
}

function fmtLocalYmd(date) {
  const d = date instanceof Date ? date : new Date(date);
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

// 共用同一组周期、时间范围和图例。费用与 Token 分开记住勾选状态。
let capModelTokens = false;
let capLastToggle = null;
function capacityVisible(sd) {
  const key = capModelTokens ? "tokens:"+sd.key : sd.key;
  return key in capVisible ? Boolean(capVisible[key]) : (capModelTokens || !sd.isModel);
}
function capacityCutoff() {
  if (capSpanDays <= 0) return "";
  const date = new Date();
  date.setDate(date.getDate() - capSpanDays + 1);
  return fmtLocalYmd(date);
}
function capacitySpanButtons() {
  return `<div class="seg-group" id="capSpanTabs">${[[30,"近 30 天"],[90,"近 90 天"],[365,"近 1 年"],[0,"全部"]].map(([n,label])=>
    `<button type="button" class="seg-btn ${capSpanDays===n?"active":""}" data-span="${n}">${label}</button>`).join("")}</div>`;
}
function capacityControls(series, dayCount, fallbackTokens = false) {
  const periods = [...new Set(series.map(s=>s.period))];
  const presets = periods.length > 1 ? periods.map(p=>["only"+p,"仅看 "+p,s=>s.period===p]) : [];
  if (!capModelTokens && series.some(s=>s.isModel)) presets.push(["pools","池级总览",s=>!s.isModel]);
  const presetHtml = presets.map(([id,label,test])=>{
    const active = series.every(s=>capacityVisible(s)===test(s));
    return `<button type="button" class="seg-btn ${active?"active":""}" data-cappreset="${esc(id)}">${esc(label)}</button>`;
  }).join("");
  function button(s) {
    const on = capacityVisible(s);
    return `<button type="button" class="cap-leg-pill ${on?"on":""}" data-capseries="${esc(s.key)}" data-ismodel="${+s.isModel}" aria-pressed="${on}" title="${esc(s.tip || s.label)} · 单击切换，双击只看此线">
      <span style="color:${s.color};font-size:10px;">${on?"☑":"☐"}</span>
      ${window.renderSeriesLegendSwatch(s)}
      <span>${esc(s.label)}</span></button>`;
  }
  function row(label, items) {
    if (!items.length) return "";
    const grouped = new Map();
    for (const s of items) {
      const key = s.pairKey || s.key;
      if (!grouped.has(key)) grouped.set(key,[]);
      grouped.get(key).push(s);
    }
    return `<div class="cap-leg-row"><span class="cap-leg-grp-lbl">${label}</span><div class="cap-leg-bar">
      ${[...grouped.values()].map(pair=>`<span class="cap-leg-pair">${pair.map(button).join("")}</span>`).join("")}</div></div>`;
  }
  return `<div class="cap-chart-hdr">
    <div class="cap-controls">
      <div class="seg-group compact" id="capUnit">
        <button type="button" class="seg-btn ${capModelTokens?"":"active"}" data-capunit="fee" title="按天比较全池与单模型的等效费用">${fallbackTokens?"容量 · Token":"等效费用"}</button>
        <button type="button" class="seg-btn ${capModelTokens?"active":""}" data-capunit="tokens" title="按天比较各模型的满额 Token">模型 Token</button>
      </div>
      ${presetHtml?`<div class="seg-group compact" id="capQuickPresets">${presetHtml}</div>`:""}
    </div>
    <div class="cap-controls">${dayCount===1?'<span class="cap-day-hint">已记录 1 天，跨天后自动连线</span>':""}${capacitySpanButtons()}</div>
  </div><div class="cap-leg-rows" id="capLegBar">
    ${row("池级线",series.filter(s=>!s.isModel))}
    ${row("单模型参考线",series.filter(s=>s.isModel))}
    <div style="font-size:9.2px;color:var(--text-muted);text-align:right;line-height:1.4;">实线=池 · 虚线=模型 · 实心=5h · 空心=7d${series.some(s=>s.projected) ? " · 浅色线=随池换算（仅供参考）" : ""}</div>
  </div>`;
}
function bindCapacityControls(host, series, redraw) {
  const setVisible = (key, state) => { capVisible[capModelTokens?"tokens:"+key:key] = state; };
  host.querySelector(".cap-chart-hdr").onclick = e=>{
    const b = e.target.closest("button");
    if (!b) return;
    capLastToggle = null;
    const {span,capunit,cappreset} = b.dataset;
    if (span != null) capSpanDays = Number(span);
    else if (capunit) capModelTokens = capunit==="tokens";
    else if (cappreset) {
      for (const s of series) setVisible(s.key, cappreset==="pools" ? !s.isModel : cappreset==="only"+s.period);
    } else return;
    redraw();
  };
  host.querySelector("#capLegBar").onclick = e=>{
    const b = e.target.closest("[data-capseries]");
    if (!b) return;
    const key = b.dataset.capseries;
    const now = performance.now();
    if (capLastToggle?.key===key && now-capLastToggle.time<320 && e.detail) {
      for (const s of series) setVisible(s.key, s.key===key);
      capLastToggle = null;
    } else {
      setVisible(key, b.getAttribute("aria-pressed")!=="true");
      capLastToggle = e.detail ? {key,time:now} : null;
    }
    redraw();
  };
}

function renderHistoryTab(d) {
  stopFlowFiberAnim();
  saveMountedScrollPositions();
  if (activePool === "gem") {
    document.getElementById("bottomBody").innerHTML = `
      <div class="empty-box" style="flex:1;display:flex;align-items:center;justify-content:center;color:var(--text-3);font-family:var(--pill-font);font-size:12px;">
        无相关统计图表
      </div>
    `;
    return;
  }
  const showWbChart = activePool === "wb";
  const isLight = isLightTheme();

  const cutoffDateStr = capacityCutoff();
  const spanTabsHtml = capacitySpanButtons();

  if (showWbChart) {
    const wbSummary = latestWbSummary || {};
    const baseRate = Number(wbSummary.empirical_base_credits_per_m || 0);
    const wbModelsMeta = Array.isArray(wbSummary.models) ? wbSummary.models : [];
    const wbMetaMap = new Map();
    wbModelsMeta.forEach((wm) => {
      if (wm?.model) wbMetaMap.set(wm.model, wm);
      if (wm?.model_id) wbMetaMap.set(wm.model_id, wm);
    });
    const wbQualCount = wbModelsMeta.filter(
      (wm) => wm.nominal_multiplier != null && Number(wm.nominal_multiplier) > 0
        && Number(wm.fit_samples || 0) >= 6
        && wm.r_squared != null && Number(wm.r_squared) >= 0.60,
    ).length;

    const rawRates = Array.isArray(wbSummary.daily_model_rates) ? wbSummary.daily_model_rates : [];
    const filteredRates = rawRates.filter((pt) => !cutoffDateStr || String(pt.date_ymd || "") >= cutoffDateStr);
    const isValueMode = wbHistorySubTab === "value";

    const defaultRulerPack = (Array.isArray(latestPricing?.credit_packs) ? latestPricing.credit_packs : [])
      .find((p) => p.is_default_ruler) || { unit_price_cny: 0.05 };
    const wbMoneyOpts = { pool: "wb" };
    const rulerUsd = cnyToUsd(Number(defaultRulerPack.unit_price_cny || 0.05));
    const rulerLabel = "官方 API 原价 1.00x";

    const modelGroupMap = new Map();
    if (isValueMode || baseRate > 0) {
      filteredRates.forEach((pt) => {
        const mid = pt.model || "unknown";
        if (isValueMode && isWbRouteTierId(mid)) return;
        const meta = wbMetaMap.get(mid) || {};
        const rawNom = pt.nominal_multiplier ?? meta.nominal_multiplier ?? null;
        const rateQuality = String(pt.rate_quality || (pt.low_sample ? "fallback" : "measured"));
        const isLowSample = rateQuality !== "measured";
        if (isValueMode) {
          const usdPerCr = Number(pt.usd_per_credit);
          if (!Number.isFinite(usdPerCr) || usdPerCr <= 0 || rulerUsd <= 0) return;
          const apiRatio = rulerUsd / usdPerCr;
          if (!Number.isFinite(apiRatio) || apiRatio <= 0) return;
          if (!modelGroupMap.has(mid)) {
            modelGroupMap.set(mid, {
              key: mid,
              label: pt.display_name || meta.display_name || mid,
              nominalMult: null,
              totalSamples: 0,
              points: new Map(),
            });
          }
          const g = modelGroupMap.get(mid);
          g.totalSamples += Number(pt.sample_count || 0);
          g.points.set(pt.date_ymd, {
            date_ymd: pt.date_ymd,
            value: apiRatio,
            usd_per_credit: usdPerCr,
            total_credits: Number(pt.total_credits || 0),
            api_equiv_usd: Number(pt.api_equiv_usd || 0),
            sample_count: Number(pt.sample_count || 0),
            low_sample: isLowSample,
            rate_quality: rateQuality,
            nominal_multiplier: rawNom !== null && rawNom !== undefined && Number.isFinite(Number(rawNom)) ? Number(rawNom) : null,
          });
        } else {
          const compPerM = Number(pt.composite_per_m || 0);
          if (!Number.isFinite(compPerM) || compPerM <= 0) return;
          if (!modelGroupMap.has(mid)) {
            modelGroupMap.set(mid, {
              key: mid,
              label: pt.display_name || meta.display_name || mid,
              nominalMult: rawNom !== null && rawNom !== undefined && Number.isFinite(Number(rawNom)) ? Number(rawNom) : null,
              totalSamples: 0,
              points: new Map(),
            });
          }
          const g = modelGroupMap.get(mid);
          if (g.nominalMult === null && rawNom !== null && rawNom !== undefined && Number.isFinite(Number(rawNom))) {
            g.nominalMult = Number(rawNom);
          }
          g.totalSamples += Number(pt.sample_count || 0);
          g.points.set(pt.date_ymd, {
            date_ymd: pt.date_ymd,
            value: compPerM / baseRate,
            composite_per_m: compPerM,
            r_squared: Number(pt.r_squared || 0),
            sample_count: Number(pt.sample_count || 0),
            low_sample: isLowSample,
            rate_quality: rateQuality,
            nominal_multiplier: rawNom !== null && rawNom !== undefined && Number.isFinite(Number(rawNom)) ? Number(rawNom) : null,
          });
        }
      });
    }

    const isWbVis = (k) => wbRateVisible[k] !== false;
    const wbSeriesDefs = [...modelGroupMap.values()]
      .sort((a, b) => b.totalSamples - a.totalSamples)
      .map((g, idx) => {
        const color = getModelColor(idx, isLight);
        const hasPaidNom = !isValueMode && g.nominalMult !== null && g.nominalMult > 0;
        return {
          ...g,
          color,
          visible: isWbVis(g.key),
          hasHist: g.points.size > 0,
          refLineValue: wbShowNominalRef && hasPaidNom ? g.nominalMult : null,
          refDashArray: "6 4",
          singlePointText: (pt) => `${g.label}: ${pt.v.toFixed(2)}x`,
        };
      });

    const allDatesSet = new Set();
    wbSeriesDefs.forEach((sd) => {
      if (sd.visible) {
        sd.points.forEach((_, dt) => allDatesSet.add(dt));
      }
    });
    const dates = Array.from(allDatesSet).sort();

    const wbSubTabsHtml = `
      <div class="seg-group" id="wbHistSubTabs">
        <button type="button" class="seg-btn ${!isValueMode ? "active" : ""}" data-wbsub="mult">实测倍率走势</button>
        <button type="button" class="seg-btn ${isValueMode ? "active" : ""}" data-wbsub="value">相对 API 折率</button>
      </div>
    `;

    const allWbVisible = wbSeriesDefs.length > 0 && wbSeriesDefs.every((sd) => sd.visible);
    const legendHtml = wbSeriesDefs.length > 0
      ? [
          `<button type="button" class="cap-leg-pill" id="btnWbSelectToggle" title="${allWbVisible ? "清空全部折线" : "全选全部折线"}">${allWbVisible ? "清空" : "全选"}</button>`,
          ...wbSeriesDefs.map((sd) => `
            <button type="button" class="cap-leg-pill ${sd.visible ? "on" : ""}" data-wbmseries="${esc(sd.key)}" title="单击切换 · 双击独显">
              <span style="color:${sd.color};font-size:10px;line-height:1;">${sd.visible ? "☑" : "☐"}</span>
              <span>${esc(sd.label)}</span>
            </button>
          `),
        ].join("")
      : `<span style="font-size:9.6px;color:var(--text-3);">${!isValueMode && baseRate <= 0 ? `1.0x 基准校准中 (${wbQualCount}/3)` : "暂无每日模型样本"}</span>`;

    const hasDisp = wbSummary.k_dispersion_pct !== null && wbSummary.k_dispersion_pct !== undefined;
    let dispTitle = "";
    if (hasDisp) {
      const topDispModels = wbModelsMeta
        .filter((wm) => !isWbRouteTierId(wm.model)
          && Number(wm.fit_samples || 0) >= 6
          && wm.r_squared != null && Number(wm.r_squared) >= 0.60
          && wm.multiplier_dev_pct != null && Number.isFinite(Number(wm.multiplier_dev_pct)))
        .slice()
        .sort((a, b) => Math.abs(Number(b.multiplier_dev_pct)) - Math.abs(Number(a.multiplier_dev_pct)))
        .slice(0, 3);
      const dispTopLines = topDispModels.map((wm) => {
        const dev = Number(wm.multiplier_dev_pct);
        const sign = dev >= 0 ? "+" : "";
        return `· ${wm.display_name || wm.model}: ${sign}${dev.toFixed(1)}% (${Number(wm.fit_samples)} 样本)`;
      });
      dispTitle = [
        "k 离散度 = 1.4826×MAD/中位数（仅统计样本 ≥ 6 且拟合达标的直选模型）",
        "<10% 优秀 · 10~25% 正常 · >30% 波动偏大",
        ...(dispTopLines.length > 0 ? ["偏离最大模型：", ...dispTopLines] : []),
      ].join("\n");
    }

    const emptyHint = isValueMode
      ? (wbSeriesDefs.length === 0
          ? "暂无带公开 API 单价的每日积分样本（免费 x0 模型不计入）"
          : "当前未勾选模型折线 · 点击上方模型图例即可显示")
      : (baseRate <= 0
          ? `1.0x 基准校准中（达标模型 ${wbQualCount}/3）· 需 ≥3 个 R²≥60% 且样本≥6 的带标称模型后自动绘制倍率走势`
          : (wbSeriesDefs.length === 0
              ? "暂无每日模型倍率样本 · 产生带积分与 Token 记录后自动绘制防暗改折线"
              : "当前未勾选模型折线 · 点击上方模型图例即可显示"));

    const chartBlocked = isValueMode ? dates.length === 0 : (baseRate <= 0 || dates.length === 0);

    document.getElementById("bottomBody").innerHTML = `
      <div class="cap-wrap">
        <div class="cap-chart-card">
          <div class="cap-chart-hdr" style="flex-wrap:nowrap;">
            <div style="display:flex;align-items:center;gap:6px;min-width:0;overflow:hidden;">
              <span style="font-size:10px;font-weight:600;color:var(--text-2);white-space:nowrap;">${isValueMode ? "相对官方 API 折率走势" : "模型实测倍率走势"}</span>

              ${wbSubTabsHtml}
            </div>
            <div style="display:flex;align-items:center;gap:6px;flex-shrink:0;">
              ${spanTabsHtml}
            </div>
          </div>
          <div style="display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;padding:2px 0 4px;">
            <div class="cap-leg-bar" id="capLegBar">${legendHtml}</div>
            <div style="display:flex;align-items:center;gap:6px;flex-shrink:0;">
              <span style="font-size:9.2px;color:var(--text-muted);white-space:nowrap;">空心 = 低样本估算</span>
              ${dates.length === 1 ? `<span style="font-size:9.2px;color:var(--text-muted);white-space:nowrap;">已记录 1 天，跨天后自动连线</span>` : ""}
              ${!isValueMode ? `<button type="button" class="seg-btn ${wbShowNominalRef ? "active" : ""}" id="btnWbNominalToggle" style="height:18px;padding:0 8px;font-size:9.4px;border:1px solid var(--pill-bd);background:${wbShowNominalRef ? "var(--pill-act-bg)" : "var(--pill-bg)"};" title="在折线图上叠加各模型官方标称倍率同色水平虚线">显示官方标称线</button>` : ""}
            </div>
          </div>
          ${chartBlocked ? `
            <div class="cap-empty-soft">${emptyHint}</div>
          ` : `
            <div class="cap-chart-svg-wrap" id="capWrap">
              <svg id="capSvg" style="width:100%;height:100%;display:block;overflow:hidden;"></svg>
              <div class="chart-tooltip" id="capTooltip"></div>
            </div>
          `}
        </div>
        <div class="formula-strip">
          <span>${isValueMode ? "折线低于「1.00x 官方 API 原价」表示比直连 API 划算；全线集体上移说明平台整体涨价" : COMPOSITE_FORMULA_TEXT}</span>
          <span class="h-badge ok" ${dispTitle ? `title="${esc(dispTitle)}"` : ""}>${baseRate > 0 ? `x1.0 ≈ ${baseRate.toFixed(1)} 积分/M` : `基准校准 ${wbQualCount}/3`} · 共 ${Number(wbSummary.total_requests || 0)} 轮${hasDisp ? ` · k 离散度 ${Number(wbSummary.k_dispersion_pct).toFixed(1)}%` : ""}</span>
        </div>
      </div>
    `;


    document.getElementById("wbHistSubTabs")?.addEventListener("click", (e) => {
      const btn = e.target.closest("[data-wbsub]");
      if (!btn) return;
      wbHistorySubTab = btn.dataset.wbsub || "mult";
      renderHistoryTab(d);
    });
    document.getElementById("btnWbNominalToggle")?.addEventListener("click", () => {
      wbShowNominalRef = !wbShowNominalRef;
      renderHistoryTab(d);
    });
    document.getElementById("capLegBar")?.addEventListener("click", (e) => {
      const toggleAllBtn = e.target.closest("#btnWbSelectToggle");
      if (toggleAllBtn) {
        if (wbLegClickTimer) {
          clearTimeout(wbLegClickTimer);
          wbLegClickTimer = 0;
        }
        wbLegPendingKey = "";
        wbLegLastClick = { key: "", ts: 0 };
        wbPrevVisSnapshot = null;
        const nextVis = !allWbVisible;
        wbSeriesDefs.forEach((sd) => {
          wbRateVisible[sd.key] = nextVis;
        });
        renderHistoryTab(d);
        return;
      }
      const btn = e.target.closest("[data-wbmseries]");
      if (!btn) return;
      const k = btn.dataset.wbmseries;
      const now = Date.now();
      const isDouble = wbLegLastClick.key === k && (now - wbLegLastClick.ts) <= 240;
      if (wbLegClickTimer) {
        clearTimeout(wbLegClickTimer);
        wbLegClickTimer = 0;
        if (!isDouble && wbLegPendingKey && wbLegPendingKey !== k) {
          wbPrevVisSnapshot = null;
          wbRateVisible[wbLegPendingKey] = !isWbVis(wbLegPendingKey);
        }
        wbLegPendingKey = "";
      }
      if (isDouble) {
        wbLegLastClick = { key: "", ts: 0 };
        wbLegPendingKey = "";
        const isCurrentlySolo = wbSeriesDefs.every((sd) => (sd.key === k ? sd.visible : !sd.visible));
        if (isCurrentlySolo) {
          if (wbPrevVisSnapshot) {
            wbSeriesDefs.forEach((sd) => {
              wbRateVisible[sd.key] = wbPrevVisSnapshot[sd.key] !== false;
            });
            wbPrevVisSnapshot = null;
          } else {
            wbSeriesDefs.forEach((sd) => {
              wbRateVisible[sd.key] = true;
            });
          }
        } else {
          const snap = {};
          wbSeriesDefs.forEach((sd) => {
            snap[sd.key] = sd.visible;
          });
          wbPrevVisSnapshot = snap;
          wbSeriesDefs.forEach((sd) => {
            wbRateVisible[sd.key] = sd.key === k;
          });
        }
        renderHistoryTab(d);
      } else {
        wbLegLastClick = { key: k, ts: now };
        wbLegPendingKey = k;
        wbLegClickTimer = setTimeout(() => {
          const pending = wbLegPendingKey || k;
          wbLegClickTimer = 0;
          wbLegLastClick = { key: "", ts: 0 };
          wbLegPendingKey = "";
          wbPrevVisSnapshot = null;
          wbRateVisible[pending] = !isWbVis(pending);
          renderHistoryTab(d);
        }, 240);
      }
    });
    document.getElementById("capSpanTabs")?.addEventListener("click", (e) => {
      const btn = e.target.closest("[data-span]");
      if (!btn) return;
      capSpanDays = Number(btn.dataset.span);
      renderHistoryTab(d);
    });

    if (chartBlocked) {
      restoreTabScroll("history");
      return;
    }

    if (isValueMode) {
      const curCode = resolveCurrencyForPool("wb");
      const curSym = currencySymbol(wbMoneyOpts);
      renderMultiSeriesHistoryChart({
        svgEl: document.getElementById("capSvg"),
        wrapEl: document.getElementById("capWrap"),
        tooltipEl: document.getElementById("capTooltip"),
        dates,
        series: wbSeriesDefs,
        minMaxFloor: 1.0,
        globalRefLine: {
          value: 1.0,
          label: rulerLabel,
          color: "#f59e0b",
          dashArray: "5 4",
        },
        formatYTick: (v, isZero) => (isZero ? "0x" : `${v >= 10 ? v.toFixed(1) : v.toFixed(2)}x`),
        tooltipHeaderRight: "相对官方 API 折率 (1.00x = 原价)",
        renderTooltipRow: (sd, entry, pv) => {
          if (!entry || pv === undefined) return "";
          const ratio = Number(pv);
          const diffPct = Math.round((ratio - 1) * 100);
          let badgeTxt = `${ratio.toFixed(2)}x · 同价`;
          let badgeStyle = "";
          if (diffPct < 0) {
            badgeTxt = `${ratio.toFixed(2)}x · 省 ${Math.abs(diffPct)}%`;
            badgeStyle = "color:var(--c-ok-txt);";
          } else if (diffPct > 0) {
            badgeTxt = `${ratio.toFixed(2)}x · 贵 ${diffPct}%`;
            badgeStyle = "color:var(--c-warn-txt);";
          }
          const unitLine = curCode === "JPY"
            ? `每 JP¥100 API 实付 JP¥${Math.round(ratio * 100)}`
            : `每 ${curSym}1.00 API 实付 ${curSym}${ratio.toFixed(2)}`;
          const paidUsd = Number(entry.total_credits || 0) * rulerUsd;
          const rq = String(entry.rate_quality || (entry.low_sample ? "fallback" : "measured"));
          const rqTag = rq === "prior"
            ? " · 低样本·估算"
            : (rq === "fallback" ? " · 极低样本·先验估算" : "");
          const detailLine = `消耗 ${fmtWbCredits(entry.total_credits)} 积分（加量包 ${formatMoney(paidUsd, wbMoneyOpts)} · API ${formatMoney(entry.api_equiv_usd, wbMoneyOpts)}）· ${Number(entry.sample_count || 0)} 次样本${rqTag}`;
          return `<div class="tt-wb-item"><div class="tt-wb-top"><span class="tt-wb-name"><span style="display:inline-block;width:6px;height:6px;border-radius:50%;background:${sd.color};flex-shrink:0;"></span><span style="min-width:0;overflow:hidden;text-overflow:ellipsis;">${esc(sd.label)}</span></span><span class="tt-wb-val" style="${badgeStyle}">${esc(badgeTxt)}</span></div><div class="tt-wb-sub">${esc(unitLine)}</div><div class="tt-wb-sub">${esc(detailLine)}</div></div>`;
        },
      });
      restoreTabScroll("history");
      return;
    }

    const fmtNomLabel = (nom) => {
      if (nom === null || nom === undefined || !Number.isFinite(Number(nom))) return "";
      const n = Number(nom);
      if (n === 0) return "x0";
      const d1 = Math.abs(n * 10 - Math.round(n * 10)) < 0.01 ? 1 : 2;
      return `${n.toFixed(d1)}x`;
    };

    renderMultiSeriesHistoryChart({
      svgEl: document.getElementById("capSvg"),
      wrapEl: document.getElementById("capWrap"),
      tooltipEl: document.getElementById("capTooltip"),
      dates,
      series: wbSeriesDefs,
      minMaxFloor: 1.0,
      formatYTick: (v, isZero) => (isZero ? "0x" : `${v >= 10 ? v.toFixed(1) : v.toFixed(2)}x`),
      tooltipHeaderRight: "实测倍率 (x · 相对当前 1.0x 基准)",
      renderTooltipRow: (sd, entry, pv) => {
        if (!entry || pv === undefined) return "";
        const nom = entry.nominal_multiplier ?? sd.nominalMult;
        const subParts = [];
        if (nom !== null && nom !== undefined && Number.isFinite(Number(nom))) {
          const nomNum = Number(nom);
          if (nomNum === 0) {
            subParts.push("标称 x0");
          } else if (nomNum > 0) {
            const rawDev = ((pv - nomNum) / nomNum) * 100;
            const dev = Math.abs(rawDev) < 0.05 ? 0 : rawDev;
            const devStr = `${dev >= 0 ? "+" : ""}${dev.toFixed(1)}%`;
            subParts.push(`标称 ${nomNum.toFixed(2)}x (${devStr})`);
          }
        }
        subParts.push(`当日 ${Number(entry.sample_count || 0)} 次样本`);
        const rq = String(entry.rate_quality || (entry.low_sample ? "fallback" : "measured"));
        if (rq === "prior") subParts.push("低样本·估算");
        else if (rq === "fallback") subParts.push("极低样本·先验估算");
        return `<div class="tt-wb-item"><div class="tt-wb-top"><span class="tt-wb-name"><span style="display:inline-block;width:6px;height:6px;border-radius:50%;background:${sd.color};flex-shrink:0;"></span><span style="min-width:0;overflow:hidden;text-overflow:ellipsis;">${esc(sd.label)}</span></span><span class="tt-wb-val">${pv.toFixed(2)}x</span></div><div class="tt-wb-sub">${esc(subParts.join(" · "))}</div></div>`;
      },
    });
    restoreTabScroll("history");
    return;
  }

  /* ---- AGY 额度池历史折线图（纵轴美元容量 / 回退等效 Token + 模型独立折线） ---- */
  const caps5h = d?.pool_caps || {};
  const capsWk = d?.pool_caps_weekly || {};
  const discoveredPools = [activePool];
  const normPlan = (p) => String(p || "").trim().toUpperCase();
  const baseDefs = [];
  const plansByPool = new Map();
  const planColorByPool = new Map();
  discoveredPools.forEach((pid, poolIdx) => {
    const meta = getCapPoolMeta(pid);
    const c5 = caps5h[pid] || {};
    const c7 = capsWk[pid] || {};
    baseDefs.push(
      { key: `${pid}_5h`, period: "5h", pid, label: `${meta.short} 5h`, symbol: "●", color: meta.color, dashed: false, dashArray: "", strokeWidth: 2.0, lineCap: "round", capObj: c5, labelOff: -6 },
      { key: `${pid}_7d`, period: "7d", pid, label: `${meta.short} 7d`, symbol: "◌", color: meta.color, dashed: false, dashArray: "", strokeWidth: 2.0, lineCap: "round", capObj: c7, labelOff: 10 },
    );
    const planSeen = new Map();
    const dated = [];
    [c5, c7].forEach((c) => {
      (c?.daily_series || []).forEach((pt) => {
        if (!pt) return;
        const pp = resolveCapPointPlan(pt, c);
        if (pp) dated.push({ d: pt.date_ymd || "", p: pp });
      });
    });
    dated.sort((a, b) => String(a.d).localeCompare(String(b.d)));
    dated.forEach((x) => {
      const up = normPlan(x.p);
      if (up && !planSeen.has(up)) planSeen.set(up, up);
    });
    [c5, c7].forEach((c) => {
      const up = normPlan(c?.plan);
      if (up && !planSeen.has(up)) planSeen.set(up, up);
    });
    const plans = Array.from(planSeen.keys());
    plansByPool.set(pid, plans);
    const colorMap = new Map();
    plans.forEach((pl, idx) => {
      colorMap.set(
        pl,
        idx === 0 ? meta.color : getModelColor(poolIdx * 4 + idx + 2, isLight),
      );
    });
    planColorByPool.set(pid, colorMap);
  });

  const seriesDefs = [];
  baseDefs.forEach((def) => {
    const plans = plansByPool.get(def.pid) || [];
    const colorMap = planColorByPool.get(def.pid) || new Map();
    if (plans.length === 0) {
      seriesDefs.push({ ...def, plan: "", isModel: false });
      return;
    }
    plans.forEach((pl) => {
      seriesDefs.push({
        ...def,
        key: `${def.key}@${pl}`,
        label: `${def.label} · ${pl}`,
        color: colorMap.get(pl) || def.color,
        plan: pl,
        isModel: false,
      });
    });
  });

  // 叠加可选不同模型独立参考虚线（默认不勾选，各模型使用 LQCommon.getModelColor 独立色 + 多线型区分）
  const agModels = (Array.isArray(d?.models) ? d.models : []).filter(
    (m) => m.pool !== "wb" && m.source !== "wb" && discoveredPools.includes(m.pool)
      && (
        Number(m.cap_5h_tokens || 0) > 0 || Number(m.cap_5h_usd || 0) > 0 || m.daily_series?.length || m.weekly_series?.length
        || Number(m.cap_7d_tokens || 0) > 0 || Number(m.cap_7d_usd || 0) > 0
      ),
  );
  const hexHue = (hex) => {
    const m = /^#([0-9a-f]{6})$/i.exec(String(hex || "").trim());
    if (!m) return null;
    const n = parseInt(m[1], 16);
    const r = ((n >> 16) & 255) / 255, g = ((n >> 8) & 255) / 255, b = (n & 255) / 255;
    const max = Math.max(r, g, b), min = Math.min(r, g, b), d = max - min;
    if (d < 1e-6) return null;
    let h = max === r ? ((g - b) / d) % 6 : max === g ? (b - r) / d + 2 : (r - g) / d + 4;
    h *= 60;
    return h < 0 ? h + 360 : h;
  };
  const usedPoolHexes = [];
  discoveredPools.forEach((pid) => {
    const bc = window.LQCommon?.getBrandColor?.(pid, isLight);
    if (bc) usedPoolHexes.push(bc);
  });
  seriesDefs.forEach((s) => {
    if (/^#[0-9a-f]{6}$/i.test(String(s.color || "").trim())) usedPoolHexes.push(s.color);
  });
  const usedPoolHues = usedPoolHexes.map(hexHue).filter((h) => h !== null);
  const usedPoolSet = new Set(usedPoolHexes.map((c) => String(c).trim().toUpperCase()));
  const clashesWithPool = (c) => {
    const up = String(c || "").trim().toUpperCase();
    if (usedPoolSet.has(up)) return true;
    const h = hexHue(up);
    if (h === null) return false;
    return usedPoolHues.some((ph) => {
      const diff = Math.abs(h - ph);
      return Math.min(diff, 360 - diff) < 22;
    });
  };
  let nextModelColorSlot = 0;
  const pickDistinctModelColor = () => {
    for (let tries = 0; tries < 24; tries++) {
      const c = getModelColor(nextModelColorSlot++, isLight);
      if (!clashesWithPool(c)) return c;
    }
    return getModelColor(nextModelColorSlot++, isLight);
  };
  agModels.forEach((m, mIdx) => {
    const c5 = caps5h[m.pool] || {};
    const c7 = capsWk[m.pool] || {};
    const modelColor = pickDistinctModelColor();
    const st5 = MODEL_5H_STYLES[mIdx % MODEL_5H_STYLES.length];
    const st7 = MODEL_7D_STYLES[mIdx % MODEL_7D_STYLES.length];
    const baseLabel = shortModelRefLabel(m.display_name || m.model_id);
    const pairKey = `${m.pool}:${m.model_id}`;
    const has5h = Number(m.cap_5h_tokens || 0) > 0 || Number(m.cap_5h_usd || 0) > 0 || m.daily_series?.length || m.weekly_series?.length;
    const has7d = m.weekly_series?.length || Number(m.cap_7d_usd || 0) > 0 || Number(m.cap_7d_tokens || 0) > 0;
    if (has5h) {
      seriesDefs.push({
        key: `model:${m.pool}:${m.model_id}`,
        pairKey,
        pid: m.pool,
        period: "5h",
        label: `${baseLabel} 5h`,
        symbol: "┄",
        color: modelColor,
        dashed: true,
        dashArray: st5.dashArray,
        strokeWidth: st5.strokeWidth,
        lineCap: st5.lineCap,
        capObj: c5,
        modelObj: m,
        plan: normPlan(c5.plan),
        labelOff: -6,
        isModel: true,
      });
    }
    if (has7d) {
      seriesDefs.push({
        key: `model:${m.pool}:${m.model_id}:7d`,
        pairKey,
        pid: m.pool,
        period: "7d",
        label: `${baseLabel} 7d`,
        symbol: "┈",
        color: modelColor,
        dashed: true,
        dashArray: st7.dashArray,
        strokeWidth: st7.strokeWidth,
        lineCap: st7.lineCap,
        capObj: c7,
        modelObj: m,
        plan: normPlan(c7.plan),
        labelOff: 10,
        isModel: true,
      });
    }
  });

  const isSeriesVisible = capacityVisible;
  const plottedSeries = capModelTokens ? seriesDefs.filter(s=>s.isModel) : seriesDefs;
  for (const s of plottedSeries) {
    if (s.isModel && !(s.period==="7d" ? s.modelObj.weekly_series : s.modelObj.daily_series)?.length) {
      s.tip = "根据池级走势和当前模型容量换算，不能独立验证模型变化";
      s.projected = true;
    }
  }

  const STANDARD_WEIGHTED_PER_REAL = 0.0495 * 1.0 + 0.9405 * 0.1 + 0.01 * 4.0;
  const seriesMaps = new Map();
  let anyQualifiedInData = false;
  let anyVisibleUsd = false;
  const allDatesSet = new Set();

  plottedSeries.forEach((sd) => {
    const capObj = sd.capObj || {};
    const m = new Map();
    if (sd.isModel) {
      const mod = sd.modelObj;
      const is7d = sd.period === "7d";
      const direct = is7d ? mod.weekly_series : mod.daily_series;
      const hasModSeries = direct?.length>0;
      const basePts = hasModSeries ? direct : (capObj.daily_series || []);
      const poolTok = Number(capObj.est_capacity_tokens || 0);
      const poolUsd = Number(capObj.est_capacity_usd || 0);
      const modTok = Number(is7d ? (mod.cap_7d_tokens || 0) : (mod.cap_5h_tokens || 0));
      const modUsd = Number(is7d ? (mod.cap_7d_usd || 0) : (mod.cap_5h_usd || 0));
      const hasHist = basePts.length > 0 && (hasModSeries || modTok > 0 || modUsd > 0);
      if (hasHist) anyQualifiedInData = true;
      if (hasHist && isSeriesVisible(sd)) {
        basePts.forEach((p) => {
          if (!p || !p.date_ymd) return;
          if (cutoffDateStr && p.date_ymd < cutoffDateStr) return;
          const ptTok = Number(p.est_capacity_tokens || 0);
          const ptPoolUsd = Number(p.est_capacity_usd || 0);
          const ratio = (poolUsd > 0 && ptPoolUsd > 0)
            ? (ptPoolUsd / poolUsd)
            : ((poolTok > 0 && ptTok > 0) ? (ptTok / poolTok) : 1);
          const tok = hasModSeries
            ? ptTok
            : (modTok > 0 ? modTok * ratio : 0);
          const usd = hasModSeries
            ? (p.est_capacity_usd != null && Number(p.est_capacity_usd) > 0
                ? Number(p.est_capacity_usd)
                : 0)
            : (modUsd > 0 && !capObj.price_since ? modUsd * ratio : 0);
          if (tok <= 0 && usd <= 0) return;
          if (usd > 0) anyVisibleUsd = true;
          allDatesSet.add(p.date_ymd);
          m.set(p.date_ymd, {
            tok,
            usd,
            samples: Number(p.samples || mod.fit_samples || mod.sample_count || 0),
            window_samples: Number(p.window_samples || 0),
            plan: resolveCapPointPlan(p, capObj) || normPlan(capObj.plan),
          });
        });
      }
      seriesMaps.set(sd.key, { qualified: modTok > 0 || modUsd > 0, hasHist, map: m });
      return;
    }

    const curPlan = normPlan(capObj.plan);
    const curQualified = isCapQualified(capObj) && (!sd.plan || !curPlan || sd.plan === curPlan);
    const planPoints = (capObj.daily_series || []).filter((p) => {
      if (!p || (!p.est_capacity_tokens && !p.est_capacity_usd)) return false;
      if (!sd.plan) return true;
      return resolveCapPointPlan(p, capObj) === sd.plan;
    });
    const hasHist = curQualified || planPoints.length > 0;
    if (hasHist) anyQualifiedInData = true;
    const poolTok = Number(capObj.est_capacity_tokens || 0);
    const poolUsd = Number(capObj.est_capacity_usd || 0);
    const usdPerTok = poolTok > 0 && poolUsd > 0 ? (poolUsd / poolTok) : 0;

    if (planPoints.length > 0 && isSeriesVisible(sd)) {
      planPoints.forEach((p) => {
        if (!cutoffDateStr || p.date_ymd >= cutoffDateStr) {
          const weightedTok = Number(p.est_capacity_tokens || 0);
          const tok = weightedTok > 0 ? (weightedTok / STANDARD_WEIGHTED_PER_REAL) : 0;
          const ptPlan = sd.plan || resolveCapPointPlan(p, capObj);
          const usd = Number(p.est_capacity_usd || 0);
          if (usd > 0) anyVisibleUsd = true;
          allDatesSet.add(p.date_ymd);
          m.set(p.date_ymd, {
            tok,
            weightedTok,
            usd,
            samples: Number(p.samples || 0),
            window_samples: Number(p.window_samples || 0),
            plan: ptPlan,
          });
        }
      });
    }
    seriesMaps.set(sd.key, { qualified: curQualified, hasHist, map: m });
  });

  const dates = Array.from(allDatesSet).sort();
  const useUsdAxis = !capModelTokens && anyVisibleUsd;
  const getPlotVal = (entry) => {
    if (!entry) return undefined;
    if (useUsdAxis) return entry.usd > 0 ? convertUsd(entry.usd) : undefined;
    return entry.tok > 0 ? entry.tok : undefined;
  };
  const fmtAxisVal = (v) => useUsdAxis
    ? `${currencySymbol()}${v >= 100 ? Math.round(v) : v.toFixed(1)}`
    : fmtTok(v);

  const savedUsd = (() => {
    if (d?.cache_saved_usd != null && Number.isFinite(Number(d.cache_saved_usd)) && Number(d.cache_saved_usd) > 0) {
      return Number(d.cache_saved_usd);
    }
    const cacheReadTotal = Number(d?.cache_read_tokens || 0);
    if (cacheReadTotal <= 0) return 0;
    let modelSaved = 0;
    let modelHasUsd = false;
    (Array.isArray(d?.models) ? d.models : []).forEach((m) => {
      if (!m || m.pool === "wb" || m.source === "wb") return;
      if (activePool !== "all" && m.pool !== activePool) return;
      const cr = Number(m.cache_read_tokens || 0);
      const usd = Number(m.equiv_usd || 0);
      if (cr > 0 && usd > 0) {
        const wTok = Number(m.input_tokens || 0) + cr * 0.1 + Number(m.output_tokens || 0) * 4.0;
        if (wTok > 0) {
          modelSaved += (usd / wTok) * 0.9 * cr;
          modelHasUsd = true;
        }
      }
    });
    if (modelHasUsd && modelSaved > 0) return modelSaved;
    const totalUsd = Number(d?.equiv_usd || 0);
    const totalW = Number(d?.input_tokens || 0) + cacheReadTotal * 0.1 + Number(d?.output_tokens || 0) * 4.0;
    if (totalUsd > 0 && totalW > 0) {
      return (totalUsd / totalW) * 0.9 * cacheReadTotal;
    }
    let poolUsdSum = 0;
    let poolTokSum = 0;
    discoveredPools.forEach((pid) => {
      const c5 = caps5h[pid];
      if (c5 && Number(c5.est_capacity_usd || 0) > 0 && Number(c5.est_capacity_tokens || 0) > 0) {
        poolUsdSum += Number(c5.est_capacity_usd);
        poolTokSum += Number(c5.est_capacity_tokens);
      }
    });
    if (poolUsdSum > 0 && poolTokSum > 0) {
      const poolRealTokSum = poolTokSum / STANDARD_WEIGHTED_PER_REAL;
      return (poolUsdSum / poolRealTokSum) * 0.9 * cacheReadTotal;
    }
    return 0;
  })();
  const savedUsdText = savedUsd > 0 ? `（≈ ${formatMoney(savedUsd)}）` : "";
  const drops = Number(d?.cache_drop_count || 0);
  const emptyHint = !plottedSeries.some(isSeriesVisible) && plottedSeries.length ? "请选择要对比的曲线" : !anyQualifiedInData
    ? "暂无达标额度维度 · 随日常使用自动校准后自动绘制"
    : "当前勾选维度暂无跨天实测样本 · 可勾选其它标签或等待达标";

  document.getElementById("bottomBody").innerHTML = `
    <div class="cap-wrap">
      <div class="cap-chart-card">
        ${capacityControls(plottedSeries, dates.length, !useUsdAxis && !capModelTokens && dates.length>0)}
        ${dates.length === 0 ? `
          <div class="cap-empty-soft">${emptyHint}</div>
        ` : `
          <div class="cap-chart-svg-wrap" id="capWrap">
            <svg id="capSvg" style="width:100%;height:100%;display:block;overflow:hidden;"></svg>
            <div class="chart-tooltip" id="capTooltip"></div>
          </div>
        `}
      </div>

      <div class="health-strip">
        <div style="display:flex;align-items:center;gap:7px;">
          <span class="h-badge ok">节省重复输入 ${fmtTok(d?.cache_read_tokens || 0)}${savedUsdText}</span>
          <span class="h-badge warn">掉缓存 ${drops} 次</span>
        </div>
        <span style="color:var(--text-3);">同会话 5 分钟内连续追问可最大化 KV 缓存命中</span>
      </div>
    </div>
  `;



  bindCapacityControls(document.getElementById("bottomBody"),plottedSeries,()=>renderHistoryTab(d));

  if (dates.length === 0) {
    restoreTabScroll("history");
    return;
  }

  const agChartSeries = plottedSeries.map((sd) => {
    const info = seriesMaps.get(sd.key);
    const ptsMap = new Map();
    if (info?.hasHist) {
      info.map.forEach((entry, dt) => {
        const pv = getPlotVal(entry);
        if (pv !== undefined && pv > 0) {
          ptsMap.set(dt, { ...entry, value: pv });
        }
      });
    }
    return {
      ...sd,
      visible: isSeriesVisible(sd),
      hasHist: Boolean(info?.hasHist),
      points: ptsMap,
      singlePointText: (pt) => {
        const lblTxt = useUsdAxis ? `${currencySymbol()}${pt.v.toFixed(2)}` : `≈ ${fmtTok(pt.v)}`;
        const pPrefix = sd.isModel ? "" : (sd.period === "7d" ? "7d " : "5h ");
        return `${pPrefix}${lblTxt}`;
      },
    };
  });

  renderMultiSeriesHistoryChart({
    svgEl: document.getElementById("capSvg"),
    wrapEl: document.getElementById("capWrap"),
    tooltipEl: document.getElementById("capTooltip"),
    dates,
    series: agChartSeries,
    minMaxFloor: 1,
    formatYTick: (v, isZero) => (isZero ? (useUsdAxis ? `${currencySymbol()}0` : "0") : fmtAxisVal(v)),
    tooltipHeaderRight: useUsdAxis ? `等效价值 (${currencySymbol()})` : "折算总 Token",
    renderTooltipRow: (sd, entry, pv) => {
      if (!sd.hasHist) {
        const prog = window.fmtAgThresholdProgress
          ? window.fmtAgThresholdProgress(sd.capObj.total_samples || 0, sd.capObj.total_sum_pct || 0, sd.period === "7d", true)
          : `采集中 (${sd.capObj.total_samples || 0})`;
        return `<div class="tt-row-3"><span class="tt-name">${window.renderSeriesLegendSwatch(sd)}${esc(sd.label)}</span><span class="tt-val" style="color:var(--text-muted)">—</span><span class="tt-meta">${esc(prog)}</span></div>`;
      }
      if (pv !== undefined && entry) {
        const valParts = [];
        if (entry.usd > 0) valParts.push(formatMoney(entry.usd));
        if (sd.isModel) {
          if (entry.tok > 0) valParts.push(`≈${fmtTok(entry.tok)}`);
        } else if (entry.usd <= 0 && entry.tok > 0) {
          valParts.push(`≈${fmtTok(entry.tok)}`);
        }
        const samples = Number(entry.samples || 0);
        const winSamples = Number(entry.window_samples || 0);
        const winLabel = (sd.isModel && !sd.projected) ? "14日窗口" : "7日窗口";
        let metaStr = "—";
        if (sd.projected) {
          metaStr = "随池换算（仅供参考）";
        } else if (winSamples > 0 && winSamples !== samples) {
          metaStr = `${winLabel} ${winSamples} 次（当日 +${samples}）`;
        } else if (samples > 0) {
          metaStr = `当日 ${samples} 次样本`;
        }
        return `<div class="tt-row-3"><span class="tt-name">${window.renderSeriesLegendSwatch(sd)}${esc(sd.label)}</span><span class="tt-val">${valParts.join(" · ") || "—"}</span><span class="tt-meta">${metaStr}</span></div>`;
      }
      return `<div class="tt-row-3"><span class="tt-name">${window.renderSeriesLegendSwatch(sd)}${esc(sd.label)}</span><span class="tt-val" style="color:var(--text-muted)">—</span><span class="tt-meta">当日无样本</span></div>`;
    },
  });
  restoreTabScroll("history");
}
