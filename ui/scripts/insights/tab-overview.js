/* ==================== 概览占比与趋势折线 + 模型日志明细（insights-tab-overview.js） ==================== */
let mainChartPinnedState = null; // { key: string, scope: string, lastHtml: string }

function renderRatioAndLineChart(d) {
  const tot = Math.max(1, Number(d?.total_tokens || 0));
  const has = Boolean(d?.has_data);
  const inP = has ? (Number(d.input_tokens || 0) / tot) * 100 : 0;
  const crP = has ? (Number(d.cache_read_tokens || 0) / tot) * 100 : 0;
  const outP = has ? (Number(d.output_tokens || 0) / tot) * 100 : 0;

  document.getElementById("ratioTrack").innerHTML = `
    <div class="ratio-seg in" style="width:${inP.toFixed(2)}%"></div>
    <div class="ratio-seg cr" style="width:${crP.toFixed(2)}%"></div>
    <div class="ratio-seg out" style="width:${outP.toFixed(2)}%"></div>
  `;
  document.getElementById("ratioLegend").innerHTML = `
    <span class="leg-item"><span class="leg-dot" style="background:var(--c-in)"></span>未命中 ${inP.toFixed(1)}%</span>
    <span class="leg-item"><span class="leg-dot" style="background:var(--c-cr)"></span>缓存命中 ${crP.toFixed(1)}%</span>
    <span class="leg-item"><span class="leg-dot" style="background:var(--c-out)"></span>输出 ${outP.toFixed(1)}%</span>
  `;

  syncGranTabs(d);
  const svg = document.getElementById("chartSvg");
  const tooltip = document.getElementById("chartTooltip");
  const wrap = document.getElementById("chartWrap");
  // 清理 WB 积分视图遗留在 svg 上的事件处理器（否则回到额度池后悬停提示会被旧处理器立刻隐藏）
  svg.onmousemove = null;
  svg.onmouseleave = null;
  const scope = `${activePool}|${activeWin}|${activeGran}`;
  if (mainChartPinnedState && mainChartPinnedState.scope !== scope) {
    mainChartPinnedState = null;
  }
  if (!mainChartPinnedState) {
    tooltip.classList.remove("show", "pinned");
  }

  const series = Array.isArray(d?.series) ? d.series : [];
  const W = Math.max(240, Math.round(wrap.clientWidth || 840));
  const H = Math.max(72, Math.round(wrap.clientHeight || 112));
  svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
  const padL = 42, padR = 16, padT = 8, padB = 20;
  const plotW = W - padL - padR, plotH = H - padT - padB;

  if (series.length === 0) {
    mainChartPinnedState = null;
    tooltip.classList.remove("show", "pinned");
    svg.innerHTML = `
      <line x1="${padL}" y1="${padT + plotH}" x2="${W - padR}" y2="${padT + plotH}" stroke="var(--grid-line)" stroke-width="1"/>
      <text x="${W / 2}" y="${padT + plotH / 2 + 3}" text-anchor="middle" class="chart-grid-txt">该时间范围暂无数据</text>
    `;
    return;
  }

  const maxVal = Math.max(1, ...series.map((s) => Number(s.total_tokens || 0))) * 1.14;
  const accent = activePool === "codex" ? "var(--c-codex)" : activePool === "ag_gem"
    ? "var(--c-gem)"
    : activePool === "ag_cg"
      ? "var(--c-cg)"
      : activePool === "wb"
        ? "var(--c-wb)"
        : "var(--c-blue)";
  const isNativeLight = document.body.classList.contains("native-light") || document.body.classList.contains("lg-light");
  const gradTopOp = isNativeLight ? "0.16" : "0.34";

  let html = `
    <defs>
      <linearGradient id="areaGrad" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0%" stop-color="${accent}" stop-opacity="${gradTopOp}"/>
        <stop offset="100%" stop-color="${accent}" stop-opacity="0"/>
      </linearGradient>
      <filter id="lineGlow" x="-10%" y="-20%" width="120%" height="140%">
        <feGaussianBlur stdDeviation="2.0" result="blur"/>
        <feMerge><feMergeNode in="blur"/><feMergeNode in="SourceGraphic"/></feMerge>
      </filter>
    </defs>
  `;

  for (const f of [0, 0.25, 0.5, 0.75, 1.0]) {
    const y = padT + plotH * (1 - f);
    const isSub = f === 0.25 || f === 0.75;
    html += `<line x1="${padL}" y1="${y.toFixed(1)}" x2="${W - padR}" y2="${y.toFixed(1)}" stroke="var(--grid-line)" stroke-width="1" ${f > 0 ? `stroke-dasharray="${isSub ? "2 4" : "3 3"}"` : ''} ${isSub ? 'opacity="0.58"' : ''} />`;
    if (!isSub) {
      const lbl = f === 0 ? "0" : fmtTok(maxVal * f);
      html += `<text x="${padL - 6}" y="${(y + 3).toFixed(1)}" text-anchor="end" class="chart-grid-txt">${lbl}</text>`;
    }
  }

  const pts = series.map((b, i) => {
    const x = series.length === 1 ? padL + plotW / 2 : padL + (plotW * i) / (series.length - 1);
    const y = padT + plotH - (Number(b.total_tokens || 0) / maxVal) * plotH;
    return { x, y, b };
  });

  const lineD = buildMonotoneCubicPath(pts);
  const yBase = padT + plotH;

  const curG = d?.granularity || "minute";
  const isSubDay = curG === "minute" || curG === "hour";
  const targetTicks = Math.max(5, Math.min(10, Math.floor(plotW / 76)));
  const stepX = Math.max(1, Math.ceil(Math.max(1, pts.length - 1) / Math.max(1, targetTicks - 1)));
  let prevDateStr = "";
  let xAxisHtml = "";
  pts.forEach((p, i) => {
    const showTick = i === 0 || i === pts.length - 1 || (i % stepX === 0 && (pts.length - 1 - i) >= Math.ceil(stepX * 0.45));
    if (showTick) {
      if (pts.length > 1 && i > 0 && i < pts.length - 1) {
        html += `<line x1="${p.x.toFixed(1)}" y1="${padT}" x2="${p.x.toFixed(1)}" y2="${yBase}" stroke="var(--grid-line)" stroke-width="1" stroke-dasharray="2 3" opacity="0.68" />`;
      }
      let xLbl = p.b.label || "";
      if (isSubDay && p.b.full_label && p.b.full_label.length >= 11) {
        const dPart = p.b.full_label.slice(0, 5);
        if (dPart !== prevDateStr) {
          xLbl = p.b.full_label;
          prevDateStr = dPart;
        }
      }
      const anchor = pts.length === 1 ? "middle" : (i === 0 ? "start" : (i === pts.length - 1 ? "end" : "middle"));
      xAxisHtml += `<text x="${p.x.toFixed(1)}" y="${H - 4}" text-anchor="${anchor}" class="chart-x-txt">${esc(xLbl)}</text>`;
    }
  });

  if (pts.length >= 2) {
    const areaD = `${lineD} L ${pts[pts.length - 1].x.toFixed(1)} ${yBase.toFixed(1)} L ${pts[0].x.toFixed(1)} ${yBase.toFixed(1)} Z`;
    html += `<path d="${areaD}" fill="url(#areaGrad)" />`;
    html += `<path d="${lineD}" fill="none" stroke="${accent}" stroke-width="2" stroke-linecap="round"${isNativeLight ? "" : ' filter="url(#lineGlow)"'} />`;
  }
  pts.forEach((p) => {
    html += `<circle cx="${p.x.toFixed(1)}" cy="${p.y.toFixed(1)}" r="${pts.length === 1 ? 3.5 : 2.2}" fill="${accent}" opacity="0.88" />`;
  });
  html += xAxisHtml;

  html += `<line id="hoverCross" x1="0" y1="${padT}" x2="0" y2="${yBase}" stroke="var(--text-2)" stroke-width="1" stroke-dasharray="2 2" opacity="0.65" style="display:none;"/>`;
  html += `<circle id="hoverDot" cx="0" cy="0" r="4.2" fill="${accent}" stroke="#FFFFFF" stroke-width="1.5" style="display:none;"/>`;
  html += `<rect id="chartHitOverlay" x="${padL}" y="${padT}" width="${plotW}" height="${plotH + padB}" fill="transparent" style="cursor:crosshair;" />`;
  svg.innerHTML = html;

  const hitEl = document.getElementById("chartHitOverlay");
  const crossEl = document.getElementById("hoverCross");
  const dotEl = document.getElementById("hoverDot");
  if (typeof window.__mainChartDocClick === "function") {
    document.removeEventListener("click", window.__mainChartDocClick);
  }
  const bucketKey = (b) => String(b?.full_label || b?.label || "");
  const pickIdx = (e) => {
    const svgRect = svg.getBoundingClientRect();
    const relX = ((e.clientX - svgRect.left) / Math.max(1, svgRect.width)) * W;
    let bestIdx = 0;
    let bestDist = Infinity;
    pts.forEach((p, i) => {
      const dist = Math.abs(p.x - relX);
      if (dist < bestDist) {
        bestDist = dist;
        bestIdx = i;
      }
    });
    return { bestIdx, svgRect };
  };
  const hideMainTooltip = () => {
    mainChartPinnedState = null;
    crossEl.style.display = "none";
    dotEl.style.display = "none";
    tooltip.classList.remove("show", "pinned");
  };
  window.__unpinMainChartTooltip = hideMainTooltip;
  const bindMainUnpinBtn = () => {
    document.getElementById("btnMainTtUnpin")?.addEventListener("click", (ev) => {
      ev.stopPropagation();
      hideMainTooltip();
    });
  };
  const renderMainPoint = (bestIdx, svgRect, isPinned, isRefreshRestore = false) => {
    const pt = pts[bestIdx];
    if (!pt) return;
    crossEl.setAttribute("x1", pt.x.toFixed(1));
    crossEl.setAttribute("x2", pt.x.toFixed(1));
    crossEl.style.display = "";
    dotEl.setAttribute("cx", pt.x.toFixed(1));
    dotEl.setAttribute("cy", pt.y.toFixed(1));
    dotEl.style.display = "";

    const b = pt.b;
    const rightHead = isPinned
      ? `<span style="display:inline-flex;align-items:center;gap:6px;"><span style="color:var(--c-ok-txt);font-family:var(--mono-font)">${fmtTok(b.total_tokens)}</span><button type="button" class="tt-pin-close" id="btnMainTtUnpin" title="解除锁定 (Esc)" aria-label="关闭">×</button></span>`
      : `<span style="color:var(--c-ok-txt);font-family:var(--mono-font)">${fmtTok(b.total_tokens)}</span>`;
    const nextHtml = `
      <div class="tt-head">
        <span>${b.full_label || b.label}</span>
        ${rightHead}
      </div>
      <div class="tt-row"><span>缓存命中</span><b>${fmtTok(b.cache_read_tokens)} (${Number(b.cache_hit_pct || 0).toFixed(2)}%)</b></div>
      <div class="tt-row"><span>未命中</span><b>${fmtTok(b.input_tokens)}</b></div>
      <div class="tt-row"><span>输出</span><b>${fmtTok(b.output_tokens)}</b></div>
      <div class="tt-row"><span>估算价值${b.unpriced ? "（仅计已定价）" : ""}</span><b>${activePool==="gem" && !b.equiv_usd ? "未提供" : b.unpriced && !b.equiv_usd ? "缺价" : formatMoney(b.equiv_usd || 0, activePool === "all" ? {} : { pool: activePool })}</b></div>
      ${Number(b.wb_credits || 0) > 0 ? `<div class="tt-row"><span>WB 积分</span><b>${fmtWbCredits(b.wb_credits)} 积分</b></div>` : ""}
    `;
    const sameContent = isRefreshRestore
      && mainChartPinnedState
      && mainChartPinnedState.lastHtml === nextHtml
      && tooltip.classList.contains("pinned");
    if (!sameContent) {
      const prevScroll = tooltip.scrollTop || 0;
      tooltip.innerHTML = nextHtml;
      const wrapRect = wrap.getBoundingClientRect();
      const px = (pt.x / W) * svgRect.width;
      const py = (pt.y / H) * svgRect.height;
      positionTooltipAvoidCursor(tooltip, px, py, wrapRect.width || W, wrapRect.height || H);
      tooltip.classList.add("show");
      tooltip.classList.toggle("pinned", Boolean(isPinned));
      if (isRefreshRestore) tooltip.scrollTop = prevScroll;
      if (isPinned) bindMainUnpinBtn();
    } else {
      tooltip.classList.add("show", "pinned");
    }
    if (isPinned) {
      mainChartPinnedState = { key: bucketKey(b), scope, lastHtml: nextHtml };
    }
  };

  hitEl.addEventListener("mousedown", (e) => {
    e.stopPropagation();
  });

  hitEl.addEventListener("mousemove", (e) => {
    if (mainChartPinnedState) return;
    const hit = pickIdx(e);
    renderMainPoint(hit.bestIdx, hit.svgRect, false);
  });

  hitEl.addEventListener("click", (e) => {
    e.stopPropagation();
    const hit = pickIdx(e);
    const clickedKey = bucketKey(pts[hit.bestIdx]?.b);
    if (mainChartPinnedState && mainChartPinnedState.key === clickedKey) {
      hideMainTooltip();
    } else {
      renderMainPoint(hit.bestIdx, hit.svgRect, true);
    }
  });

  hitEl.addEventListener("mouseleave", () => {
    if (mainChartPinnedState) return;
    hideMainTooltip();
  });

  const mainDocClick = (e) => {
    if (!mainChartPinnedState) return;
    if (e.target && (tooltip.contains?.(e.target) || hitEl.contains?.(e.target))) return;
    hideMainTooltip();
  };
  window.__mainChartDocClick = mainDocClick;
  document.addEventListener("click", mainDocClick);

  if (mainChartPinnedState && mainChartPinnedState.scope === scope) {
    const matchIdx = pts.findIndex((p) => bucketKey(p.b) === mainChartPinnedState.key);
    if (matchIdx >= 0) {
      renderMainPoint(matchIdx, svg.getBoundingClientRect(), true, true);
    } else {
      crossEl.style.display = "none";
      dotEl.style.display = "none";
      tooltip.classList.add("show", "pinned");
      bindMainUnpinBtn();
    }
  }
}

/* ==================== Tab 2: 模型日志（统一 8 列主表 + 8 列严格对齐逐轮明细） ==================== */
const MODEL_LOG_COLGROUP_HTML = `
  <colgroup>
    <col style="width:23%;">
    <col style="width:6%;">
    <col style="width:9%;">
    <col style="width:10%;">
    <col style="width:9%;">
    <col style="width:13%;">
    <col style="width:10%;">
    <col style="width:20%;">
  </colgroup>
`;

function renderTurnExpandHtml(m, d, expKey) {
  const allTurns = Array.isArray(d?.turn_details) ? d.turn_details : [];
  const modelTurns = allTurns
    .filter((t) => t.model_id === m.model_id && t.pool === m.pool)
    .sort((a, b) => Number(b.ts || 0) - Number(a.ts || 0));
  const codex = m.pool === "codex" ? codexCallView(modelTurns, expKey) : null;
  const turns = codex?.turns || modelTurns;
  const sessMap = new Map();
  (Array.isArray(d?.sessions) ? d.sessions : []).forEach((row) => {
    if (row.short_id) sessMap.set(row.short_id, row);
    if (row.session_id) sessMap.set(row.session_id, row);
    if (row.pool === "codex") for (const inst of row.instances || []) sessMap.set(inst.session_id, row);
  });
  if (!turns.length) {
    return `<div class="turn-note">该时间范围内暂无明细（或超出 365 天保留范围）</div>`;
  }

  const shownLimit = Number(expandedModelLimits.get(expKey) || 10);
  const shown = turns.slice(0, shownLimit);
  const remainingCount = Math.max(0, turns.length - shown.length);
  const isWb = m.source === "wb" || m.pool === "wb";
  // The header covers the filtered list, not just its first page.
  const sums = codex && turns.reduce((v,t) => {
    v.hit += t.cache_read_tokens;
    v.prompt += t.input_tokens + t.cache_read_tokens;
    if (t.unpriced) v.missing++;
    else v.usd += t.equiv_usd;
    return v;
  }, { hit: 0, prompt: 0, missing: 0, usd: 0 });
  const webText = m.pool === "gem";
  const avgHit = webText ? null : sums ? (sums.prompt ? 100 * sums.hit / sums.prompt : null) : Number(m.cache_hit_pct || 0);
  const defaultRulerPack = (Array.isArray(latestPricing?.credit_packs) ? latestPricing.credit_packs : [])
    .find((p) => p.is_default_ruler) || { unit_price_cny: 0.05 };
  const wbPackUsdPerCredit = cnyToUsd(Number(defaultRulerPack.unit_price_cny || 0.05));
  const fmtRoutedModelName = (raw) => {
    let s = String(raw || "").trim();
    if (!s) return "";
    s = s.split("::")[0].trim();
    if (s.includes("/")) s = s.split("/").pop().trim();
    const low = s.toLowerCase();
    const wbMatch = (Array.isArray(latestWbSummary?.models) ? latestWbSummary.models : [])
      .find((wm) => String(wm?.model || "").split("::")[0].trim().toLowerCase() === low);
    if (wbMatch?.display_name && wbMatch.display_name.trim() && wbMatch.display_name.trim().toLowerCase() !== low) {
      return wbMatch.display_name.trim();
    }
    if (low === "hy4-flash-free") return "Hy4 flash";
    if (low === "hy4") return "Hy4";
    if (low.startsWith("hy4-")) return `Hy4 ${s.slice(4).replace(/-free$/i, "").replace(/-/g, " ").trim()}`;
    if (low.startsWith("glm-")) return `GLM-${s.slice(4)}`;
    if (low.startsWith("minimax-")) return `MiniMax-${s.slice(8)}`;
    if (low.startsWith("deepseek-")) return `DeepSeek-${s.slice(9)}`;
    if (low.startsWith("kimi-")) return `Kimi-${s.slice(5)}`;
    if (low.startsWith("qwen")) return `Qwen${s.slice(4)}`;
    return s.charAt(0).toUpperCase() + s.slice(1);
  };
  const routedDotColor = (key) => {
    const str = String(key || "").toLowerCase();
    let h = 0;
    for (let i = 0; i < str.length; i += 1) h = (h * 31 + str.charCodeAt(i)) >>> 0;
    return getModelColor(h % 16);
  };
  const hasRoutedTurns = isWb && turns.some((t) => Boolean(String(t.routed_model || "").trim()));
  let routeAggHtml = "";
  if (hasRoutedTurns && wbPackUsdPerCredit > 0) {
    const pricedTurns = turns.filter((t) => Number(t.equiv_usd || 0) > 0 && Number(t.credits || 0) > 0);
    const sumCreditsUsd = pricedTurns.reduce((acc, t) => acc + Number(t.credits || 0) * wbPackUsdPerCredit, 0);
    const sumEquivUsd = pricedTurns.reduce((acc, t) => acc + Number(t.equiv_usd || 0), 0);
    if (pricedTurns.length > 0 && sumEquivUsd > 0) {
      const aggRatio = sumCreditsUsd / sumEquivUsd;
      const aggTag = aggRatio > 1.02 ? "更贵" : (aggRatio < 0.98 ? "更省" : "同价");
      routeAggHtml = ` · 相对底层 API ${aggRatio.toFixed(2)}×（${aggTag}）· 覆盖 ${pricedTurns.length}/${turns.length} 轮有价样本`;
    }
  }
  const unit = codex ? "次调用" : "轮";
  const roundNote = codex && !isCodexReview(m.model_id) && turns.length && turns.every(t => t.session_id && t.turn)
    ? "，涉及 " + new Set(turns.map(t => JSON.stringify([t.session_id, t.turn]))).size + " 轮" : "";
  const summaryCost = isWb
    ? `累计 ${fmtWbCredits(m.credits || 0)} 积分${Number(m.equiv_usd || 0) > 0 ? ` · 估算 ${formatMoney(m.equiv_usd, { pool: "wb" })}` : ""}`
    : `累计估算 ${formatMoney(m.equiv_usd || 0, { pool: m.pool })}`;
  const title = codex && isCodexReview(m.model_id) ? "自动审批 · 系统" : m.display_name || m.model_id;
  const hitSummary = avgHit == null ? "—" : avgHit.toFixed(1) + "%";
  const cost = webText && !m.equiv_usd ? "费用未提供" : !sums ? summaryCost : sums.missing === turns.length ? "缺价，未计入费用"
    : `累计估算 ${formatMoney(sums.usd, { pool: m.pool })}${sums.missing ? " · " + sums.missing + " 次缺价未计入" : ""}`;
  const summaryBar = `
    <div class="turn-summary-bar">
      <span>${esc(title)} · 近 ${shown.length} ${unit}明细（${modelTurns.length !== turns.length ? "筛选后" : ""}共 ${turns.length} ${unit}${roundNote} · 平均命中率 ${hitSummary} · ${cost}${esc(routeAggHtml)}）</span>
      ${codex?.filter || ""}
    </div>
  `;

  const rows = shown.map((t) => {
    const sess = sessMap.get(t.session_id) || sessMap.get(t.session_short) || sessMap.get(`wb:${t.session_short}`);
    const title = sess && sess.title ? sess.title : "";
    const rawShort = t.session_short || sess?.short_id || "—";
    const hasDistinctTitle = Boolean(title && title !== rawShort && title !== `会话 ${rawShort}`);
    const taskLabel = (hideTitles || !hasDistinctTitle) ? rawShort : `${rawShort} ${title}`.trim();
    const stepTag = Number(t.steps || 0) > 1 ? ` · ${Number(t.steps)}步` : "";
    const rmRaw = isWb ? String(t.routed_model || "").trim() : "";
    const rmPretty = rmRaw ? fmtRoutedModelName(rmRaw) : "";
    const isMissingDetail = Boolean(isWb && t.missing_detail);
    const missingDetailTitle = "跨端同步或本地缺明细日志，时间显示为会话同步时间，仅计入总积分（不影响倍率校准）";
    const routeSubHtml = rmPretty
      ? `<div class="turn-sub-route" title="实际路由模型: ${esc(rmPretty)} (${esc(rmRaw)})"><span class="turn-route-dot" style="background:${routedDotColor(rmRaw)}"></span>${esc(rmPretty)}</div>`
      : (isMissingDetail
        ? `<div class="turn-sub-route" title="${esc(missingDetailTitle)}">同步时间 · 缺明细</div>`
        : "");
    const turnIn = Number(t.input_tokens || 0);
    const turnCr = Number(t.cache_read_tokens || 0);
    const turnOut = Number(t.output_tokens || 0);
    const turnTot = Number(t.total_tokens || (turnIn + turnCr + turnOut));
    const hitHtml = webText ? "—" : `${Number(t.cache_hit_pct || 0).toFixed(1)}%${t.is_cache_drop ? '<span class="drop-tag">掉缓存</span>' : ""}`;
    let costHtml;
    let costTitle;
    if (webText && !t.equiv_usd) {
      costHtml = "—";
      costTitle = "网页对话缺少完整的计费信息";
    } else if (codex) {
      costHtml = t.unpriced ? "缺价" : "≈ " + getActiveModelCostStr(t.equiv_usd, 4);
      costTitle = t.unpriced ? "无对应模型单价" : "按输入、缓存和输出折算 · " + (codexSpeedNames[t.speed] || "未记录服务档位，参考标准价");
    } else if (isWb && rmPretty) {
      const creditsStr = `${fmtWbCredits(t.credits || 0)} 积分`;
      const eqUsd = Number(t.equiv_usd || 0);
      const crVal = Number(t.credits || 0);
      let ratioStr = "—";
      if (eqUsd > 0 && crVal > 0 && wbPackUsdPerCredit > 0) {
        const ratio = (crVal * wbPackUsdPerCredit) / eqUsd;
        const tag = ratio > 1.02 ? "更贵" : (ratio < 0.98 ? "更省" : "同价");
        ratioStr = `${formatMoney(eqUsd, { pool: "wb" })} · ${ratio.toFixed(2)}×${tag}`;
      }
      costHtml = `${creditsStr}<div class="turn-sub-ratio" title="相对底层 API 折率 = (积分×加量包单价) / 底层模型公开 API 价">${esc(ratioStr)}</div>`;
      costTitle = `${creditsStr} · ${ratioStr}`;
    } else if (isWb) {
      costHtml = `${fmtWbCredits(t.credits || 0)} 积分${Number(t.equiv_usd || 0) > 0 ? ` (≈${getActiveModelCostStr(t.equiv_usd)})` : ""}`;
      costTitle = costHtml;
    } else {
      costHtml = `≈ ${getActiveModelCostStr(t.equiv_usd)}`;
      costTitle = costHtml;
    }
    const tdTitle = rmRaw
      ? `${taskLabel} · 路由: ${rmPretty} (${rmRaw})`
      : (isMissingDetail ? `${taskLabel} · ${missingDetailTitle}` : taskLabel);
    return `<tr>
      <td title="${esc(tdTitle)}">${esc(fmtWbClock(t.ts))}${esc(stepTag)} · ${esc(taskLabel)}${routeSubHtml}</td>
      ${codex ? `<td title="${esc(t.effort || "强度未记录")}">${esc(codexEffortNames[t.effort] || "—")}${codex.hasSpeed ? `<div class="turn-sub-ratio">${esc(codexSpeedNames[t.speed] || "—")}</div>` : ""}</td>` : "<td></td>"}
      <td>${fmtTok(turnIn)}</td>
      <td>${webText ? "—" : fmtTok(turnCr)}</td>
      <td>${fmtTok(turnOut)}${codex ? `<div class="turn-sub-ratio" title="推理已含在输出中">推理 ${t.reasoning_tokens == null ? "—" : fmtTok(t.reasoning_tokens)}</div>` : ""}</td>
      <td style="overflow:visible;text-overflow:clip;white-space:nowrap;padding-left:4px;">${hitHtml}</td>
      <td>${fmtTok(turnTot)}</td>
      <td style="overflow:visible;text-overflow:clip;white-space:nowrap;padding-left:4px;" title="${esc(costTitle)}">${costHtml}</td>
    </tr>`;
  }).join("");

  const collapseBtnHtml = shownLimit > 10
    ? `<button type="button" class="tool-btn" data-collapse-turns="${esc(expKey)}">收起至 10 ${unit}</button>`
    : "";
  const footerMoreHtml = remainingCount > 0
    ? `<div class="turn-more-row">
        <span style="font-size:9.6px;color:var(--text-muted);">当前展示最近 ${shown.length} / ${turns.length} ${unit}，缓存命中率 = 缓存命中 / (未命中 + 缓存命中)</span>
        <span style="display:inline-flex;align-items:center;gap:6px;">
          ${collapseBtnHtml}
          <button type="button" class="tool-btn" data-expand-more-turns="${esc(expKey)}">加载更多 100 ${unit}（剩余 ${remainingCount} ${unit}）</button>
        </span>
      </div>`
    : `<div class="turn-more-row">
        <span style="font-size:9.6px;color:var(--text-muted);">共 ${turns.length} ${unit} · 缓存命中率 = 缓存命中 / (未命中 + 缓存命中)</span>
        ${collapseBtnHtml}
      </div>`;

  return `
    ${summaryBar}
    <table class="turn-table">
      ${MODEL_LOG_COLGROUP_HTML}
      <thead>
        <tr>
          <th title="请求时间与所属任务会话（多步自动合并会标注步数）">时间 · 任务</th>
          ${codex ? '<th title="本次调用的思考强度">强度</th>' : "<th></th>"}
          <th title="未命中 KV 缓存、需重新处理的输入 Token">未命中</th>
          <th title="命中 KV 缓存直接复用的输入 Token">缓存命中</th>
          <th title="模型生成的 Token">输出</th>
          <th title="缓存命中占总输入的比例；出现异常骤降时会高亮掉缓存">命中率</th>
          <th title="总 Token（未命中 + 缓存命中 + 输出）">总 Token</th>
          <th title="估算成本或积分消耗">${codex ? "本次消耗" : "本轮消耗"}</th>
        </tr>
      </thead>
      <tbody>${rows}</tbody>
    </table>
    ${footerMoreHtml}
  `;
}

function filterModelRows(rawModels) {
  const q = modelFilterText.trim().toLowerCase();
  return rawModels.filter((m) => {
    if (modelVendorFilter !== "all" && classifyModelVendor(m.model_id, m.display_name) !== modelVendorFilter) return false;
    if (hideLowModels && Number(m.turns || 0) < 5) return false;
    if (q && !(m.display_name || "").toLowerCase().includes(q) && !(m.model_id || "").toLowerCase().includes(q)) return false;
    return true;
  });
}

function renderModelsTab(d) {
  // 后台刷新会替换整个表格。用户选择档位时保留原生下拉菜单。
  if (document.activeElement?.matches("select[data-codex-mode]")) return;
  stopFlowFiberAnim();
  saveMountedScrollPositions();
  const rawModels = Array.isArray(d?.models) ? d.models : [];
  const vendorOrder = window.LQCommon.VENDOR_ORDER;
  const vendorCounts = new Map();
  rawModels.forEach((m) => {
    const v = classifyModelVendor(m.model_id, m.display_name);
    vendorCounts.set(v, (vendorCounts.get(v) || 0) + 1);
  });
  const presentVendors = vendorOrder.filter((v) => (vendorCounts.get(v) || 0) > 0);
  if (modelVendorFilter !== "all" && !presentVendors.includes(modelVendorFilter)) {
    modelVendorFilter = "all";
  }

  const models = filterModelRows(rawModels);

  const vendorTabsHtml = [
    `<button type="button" class="seg-btn ${modelVendorFilter === "all" ? "active" : ""}" data-vendor="all">全部${rawModels.length > 0 ? ` (${rawModels.length})` : ""}</button>`,
    ...presentVendors.map((v) => `<button type="button" class="seg-btn ${modelVendorFilter === v ? "active" : ""}" data-vendor="${esc(v)}">${esc(v)} (${vendorCounts.get(v)})</button>`),
  ].join("");

  const viewMode = activePool === "wb" ? "wb" : (activePool === "all" ? "all" : (activePool === "gem" ? "gem" : "ag"));

  const rowsHtml = models.length === 0
    ? `<tr><td colspan="8" style="text-align:center;color:var(--text-muted);padding:24px;">暂无匹配的模型记录</td></tr>`
    : models.map((m) => {
        const isWb = m.source === "wb" || m.pool === "wb";
        const isGem = m.source === "gem" || m.pool === "gem";
        const dotCol = m.pool === "codex" ? "var(--c-codex)" : isWb ? "var(--c-wb)" : (isGem ? "var(--c-gem-web)" : (m.pool === "ag_cg" ? "var(--c-cg)" : "var(--c-gem)"));
        const hitPctStr = isGem ? "—" : `${Number(m.cache_hit_pct || 0).toFixed(1)}%`;
        const hitTipAttr = isGem ? ` title="官方未上报缓存 · 估算口径"` : "";
        const inTok = Number(m.input_tokens || 0);
        const crTok = Number(m.cache_read_tokens || 0);
        const outTok = Number(m.output_tokens || 0);
        const totTok = Number(m.total_tokens || (inTok + crTok + outTok));
        const usdVal = Number(m.equiv_usd || 0);
        const avgCr = Number(m.turns || 0) > 0 ? Number(m.credits || 0) / Number(m.turns) : 0;
        const costHtml = m.pool === "codex" ? (m.unpriced === m.turns ? "缺价" : `<span title="${m.unpriced ? m.unpriced + " 次缺价未计入" : "按 API 单价折算"}">${formatMoney(m.equiv_usd, {pool:m.pool})}</span>`) : isGem
          ? `<span title="估算口径 · 不含隐藏成本">—</span>`
          : (isWb
              ? (usdVal > 0
                  ? `<span title="均次 ${fmtWbCredits(avgCr)} 积分">${formatMoney(usdVal, { pool: "wb" })} · ${fmtWbCredits(m.credits || 0)} 积分</span>`
                  : `<span title="均次 ${fmtWbCredits(avgCr)} 积分">${fmtWbCredits(m.credits || 0)} 积分</span>`)
              : formatMoney(usdVal, { pool: m.pool }));

        const expKey = `${m.pool}:${m.model_id}`;
        const isOpen = expandedModels.has(expKey);
        const badgeHtml = sourceBadge(m);
        let nameHtml = esc(m.display_name || m.model_id);
        if (m.pool==="codex" && isCodexReview(m.model_id)) nameHtml = '自动审批<span class="system-model">系统</span>';
        let editBtnHtml = "";
        if (isGem && typeof resolveGeminiModelDisplay === "function") {
          const info = resolveGeminiModelDisplay(m.model_id, m.display_name);
          nameHtml = info.secondary
            ? `${esc(info.primary)} <span style="font-family:var(--mono-font);font-size:9.2px;color:var(--text-3);">${esc(info.secondary)}</span>`
            : esc(info.primary);
          if (info.hex) {
            editBtnHtml = ` <button type="button" class="gem-alias-edit-btn" data-gem-alias-edit="${esc(m.model_id)}" title="设置模型别名">✎</button>`;
          }
        }
        const mainRow = `
          <tr class="${isOpen ? "model-row-open" : ""}">
            <td title="${esc(m.model_id)}"><button type="button" class="model-toggle" data-model-toggle="${esc(expKey)}">${isOpen ? "▾" : "▸"}</button><span class="source-logo" aria-hidden="true" style="margin-right:5px;color:${dotCol}">${window.LQCommon.logoSvg(m.pool)}</span>${badgeHtml}${nameHtml}${editBtnHtml}</td>
            <td>${m.turns}</td>
            <td>${fmtTok(inTok)}</td>
            <td>${fmtTok(crTok)}</td>
            <td>${fmtTok(outTok)}${m.pool === "codex" ? `<div class="turn-sub-ratio">推理 ${codexReasoningSummary(m)}</div>` : ""}</td>
            <td${hitTipAttr}>${hitPctStr}</td>
            <td>${fmtTok(totTok)}</td>
            <td style="overflow:visible;text-overflow:clip;white-space:nowrap;padding-left:4px;">${costHtml}</td>
          </tr>`;
        if (!isOpen) return mainRow;
        return mainRow + `<tr class="turn-expand-row"><td colspan="8">${renderTurnExpandHtml(m, d, expKey)}</td></tr>`;
      }).join("");

  document.getElementById("bottomBody").innerHTML = `
    <div style="flex:1 1 auto;min-height:0;display:flex;flex-direction:column;">
      <div class="models-toolbar">
        <div class="models-toolbar-left">
          <div class="seg-group" id="modelVendorTabs">${vendorTabsHtml}</div>
        </div>
        <div class="models-toolbar-right">
          <input type="text" class="search-input" id="modelSearchInp" placeholder="筛选模型..." value="${modelFilterText.replace(/"/g, "&quot;")}" />
          <label class="chk-label">
            <input type="checkbox" id="chkHideLow" ${hideLowModels ? "checked" : ""} />
            <span>隐藏低用量 (&lt;5${activePool === "codex" ? "次调用" : activePool === "all" ? "条" : "轮"})</span>
          </label>
        </div>
      </div>
      <div class="table-box scroll-y">
        <table class="data-table">
          ${MODEL_LOG_COLGROUP_HTML}
          <thead>
            <tr>
              <th title="点击箭头展开最近 10 条明细">模型</th>
              <th title="Codex 按模型调用计数">${activePool === "codex" ? "调用" : activePool === "all" && d.pool_badges?.codex ? "次数" : "轮次"}</th>
              <th title="未命中 KV 缓存、需重新处理的输入 Token">未命中</th>
              <th title="命中 KV 缓存直接复用的输入 Token">缓存命中</th>
              <th title="模型生成的 Token">输出</th>
              <th title="缓存命中 / (未命中 + 缓存命中)">命中率</th>
              <th title="总 Token（未命中 + 缓存命中 + 输出）">总 Token</th>
              <th title="按公开 API 单价折算，缺价调用不计入，WorkBuddy 另列积分">估算费用</th>
            </tr>
          </thead>
          <tbody id="modelTableBody">${rowsHtml}</tbody>
        </table>
      </div>
    </div>
  `;

  document.getElementById("modelTableBody")?.addEventListener("change", (e) => {
    const filter = e.target.closest("[data-codex-mode]");
    if (!filter) return;
    const key = filter.dataset.codexMode;
    if (filter.value) codexModeFilter.set(key, filter.value);
    else codexModeFilter.delete(key);
    expandedModelLimits.delete(key);
    filter.blur();
    renderModelsTab(latestUnified || d);
  });
  document.getElementById("modelTableBody")?.addEventListener("click", (e) => {
    const moreBtn = e.target.closest("[data-expand-more-turns]");
    if (moreBtn) {
      const k = moreBtn.dataset.expandMoreTurns;
      const cur = Number(expandedModelLimits.get(k) || 10);
      expandedModelLimits.set(k, cur + 100);
      renderModelsTab(d);
      return;
    }
    const collapseBtn = e.target.closest("[data-collapse-turns]");
    if (collapseBtn) {
      expandedModelLimits.delete(collapseBtn.dataset.collapseTurns);
      renderModelsTab(d);
      return;
    }
    const btn = e.target.closest("[data-model-toggle]");
    if (!btn) return;
    const key = btn.dataset.modelToggle;
    if (expandedModels.has(key)) expandedModels.delete(key);
    else expandedModels.add(key);
    renderModelsTab(d);
  });
  document.getElementById("modelVendorTabs")?.addEventListener("click", (e) => {
    const btn = e.target.closest("[data-vendor]");
    if (!btn) return;
    modelVendorFilter = btn.dataset.vendor || "all";
    renderModelsTab(d);
  });
  document.querySelectorAll("[data-gem-alias-edit]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      if (typeof openGeminiAliasModal === "function") {
        openGeminiAliasModal(btn.dataset.gemAliasEdit);
      }
    });
  });
  document.getElementById("modelSearchInp")?.addEventListener("input", (e) => {
    modelFilterText = e.target.value || "";
    const pos = e.target.selectionStart;
    renderModelsTab(d);
    const nextInp = document.getElementById("modelSearchInp");
    if (nextInp) {
      nextInp.focus();
      if (pos !== null) nextInp.setSelectionRange(pos, pos);
    }
  });
  document.getElementById("chkHideLow")?.addEventListener("change", (e) => {
    hideLowModels = Boolean(e.target.checked);
    renderModelsTab(d);
  });
  restoreTabScroll("models");
}
