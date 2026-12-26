/* ==================== Tab 3: 额度预估（insights-tab-estimate.js） ==================== */
let wbEstSubTab = "rates";
const CAP_POOL_META = {
  ag_gem: { name: "AGY·Gemini", short: "AGY·Gem", color: "var(--c-gem)" },
  ag_cg: { name: "AGY·C&G", short: "AGY·C&G", color: "var(--c-cg)" },
};

function getCapPoolMeta(pid) {
  return CAP_POOL_META[pid] || { name: pid, short: pid, color: "var(--c-blue)" };
}

function isCapQualified(capObj) {
  return Boolean(
    capObj
    && capObj.est_capacity_tokens !== null
    && capObj.est_capacity_tokens !== undefined
    && Number(capObj.est_capacity_tokens) > 0
  );
}

function fmtRatePerM(v, suffix = "", emptyTip = "") {
  if (v === null || v === undefined || !Number.isFinite(Number(v))) {
    return `<span style="color:var(--text-muted);"${emptyTip ? ` title="${esc(emptyTip)}"` : ""}>—</span>`;
  }
  const n = Number(v);
  let str;
  if (n >= 100) str = n.toFixed(1);
  else if (n >= 1) str = n.toFixed(2);
  else if (n >= 0.01) str = n.toFixed(3);
  else str = n.toFixed(4);
  return `${str}${suffix}`;
}

function renderFitBadgeHtml(rSquared, fitConfidence, fitSamples, fitMode = "", displayRSquared = null) {
  const samples = Number(fitSamples || 0);
  const shownRaw = (displayRSquared !== null && displayRSquared !== undefined && Number.isFinite(Number(displayRSquared)))
    ? displayRSquared
    : rSquared;
  if (shownRaw === null || shownRaw === undefined || !Number.isFinite(Number(shownRaw)) || samples <= 0) {
    if (samples >= 6) {
      const failTip = fitMode === "composite_only"
        ? `已采集 ${samples} 次样本，因缓存命中率高度接近暂无法拆出三项（已用综合实测兜底）`
        : `已采集 ${samples} 次有效样本，因样本退化暂无法完成拟合`;
      return `<span class="fit-badge none" title="${esc(failTip)}">暂无法拟合</span>`;
    }
    const emptyTip = fitMode === "composite_only"
      ? `已采集 ${samples} 次样本，因缓存命中率高度接近暂无法拆出三项（已用综合实测兜底）`
      : `当前已采集 ${samples}/6 次有效样本（满 6 次后自动反推三项单价与拟合度）`;
    return `<span class="fit-badge none" title="${esc(emptyTip)}">待拟合 (${samples}/6)</span>`;
  }
  const dispR2 = Math.max(0, Math.min(1, Number(shownRaw)));
  const statR2 = (rSquared !== null && rSquared !== undefined && Number.isFinite(Number(rSquared)))
    ? Math.max(0, Math.min(1, Number(rSquared)))
    : dispR2;
  const pct = Math.round(dispR2 * 100);
  const cls = fitConfidence === "high" ? "high" : (fitConfidence === "medium" ? "med" : "low");
  const dualTip = `统计拟合度 R² = ${statR2.toFixed(2)} · 稳健吻合度 = ${Math.round(dispR2 * 100)}%`;
  if (fitMode === "prior_ratio") {
    const tip = `${dualTip}（官方比例估算）· 基于 ${samples} 次样本拟合`;
    const priorTip = "缓存命中率高度接近或样本呈台阶分布，已采用官方定价比例先验中心岭回归估算三项单价";
    return `<div class="fit-cell-stack"><span class="fit-badge ${cls}" title="${esc(tip)}">${pct}% (${samples})</span><span class="fit-prior-tag" title="${esc(priorTip)}">官方比例估算</span></div>`;
  }
  const modeTag = fitMode === "composite_only" ? "（综合实测）" : "";
  return `<span class="fit-badge ${cls}" title="${esc(`${dualTip}${modeTag} · 基于 ${samples} 次样本拟合`)}">${pct}% (${samples})</span>`;
}

function fmtEstCapCell(tok, usd, pool) {
  const t = Number(tok || 0);
  if (!Number.isFinite(t) || t <= 0) return `<span style="color:var(--text-muted);">—</span>`;
  const u = Number(usd || 0);
  return u > 0 ? `${fmtTok(t)} · ${formatMoney(u, pool ? { pool } : {})}` : fmtTok(t);
}

function staleDaysFromTs(ts) {
  const t = Number(ts || 0);
  if (!Number.isFinite(t) || t <= 0) return 0;
  const days = Math.floor((Date.now() / 1000 - t) / 86400);
  return days > 30 ? days : 0;
}

function renderEstimateTab(d) {
  stopFlowFiberAnim();
  saveMountedScrollPositions();
  if (activePool === "gem") {
    const qm = getPoolQuotaMetrics("gem");
    const curStr = qm.cur !== null ? `${qm.cur.toFixed(1)}%` : "—";
    const wkStr = qm.wk !== null ? `${qm.wk.toFixed(1)}%` : "—";
    const curW = qm.cur !== null ? Math.max(0, Math.min(100, qm.cur)) : 0;
    const wkW = qm.wk !== null ? Math.max(0, Math.min(100, qm.wk)) : 0;
    const curTone = poolQuotaTone(qm.cur, qm.curExh, "var(--c-gem-web)");
    const wkTone = poolQuotaTone(qm.wk, qm.wkExh, "var(--c-gem-web)");
    const gConvs = Number(latestGemSync?.synced_conversations || 0);
    const gTurns = Number(latestGemSync?.total_turns || d?.turns || 0);
    const gTot = Number(latestGemSync?.total_input_tokens || 0) + Number(latestGemSync?.total_output_tokens || 0);
    const avgPerTurn = gTurns > 0 ? Math.round(gTot / gTurns) : 0;
    const isSyncing = Boolean(latestGemSync?.syncing);
    const isClean = Boolean(latestGemSync?.sync_clean);
    const badgeTxt = isSyncing ? "同步中" : (isClean ? "同步完整" : "待补全");
    const badgeCls = isSyncing ? "wait" : (isClean ? "run" : "");
    const gModels = Array.isArray(d?.models) ? d.models : [];
    const gRows = gModels.length === 0
      ? `<tr><td colspan="6" style="text-align:center;color:var(--text-muted);padding:18px;">暂无 Gemini 模型估算记录</td></tr>`
      : gModels.map((m) => {
          const inTok = Number(m.input_tokens || 0);
          const outTok = Number(m.output_tokens || 0);
          const totTok = Number(m.total_tokens || (inTok + outTok));
          const mTurns = Number(m.turns || 0);
          const mAvg = mTurns > 0 ? Math.round(totTok / mTurns) : 0;
          let nameHtml = esc(m.display_name || m.model_id);
          if (typeof resolveGeminiModelDisplay === "function") {
            const info = resolveGeminiModelDisplay(m.model_id, m.display_name);
            nameHtml = info.secondary
              ? `${esc(info.primary)} <span style="font-family:var(--mono-font);font-size:9.2px;color:var(--text-3);">${esc(info.secondary)}</span>`
              : esc(info.primary);
          }
          return `
            <tr>
              <td title="${esc(m.model_id)}"><span class="pool-dot" style="display:inline-block;margin-right:5px;background:var(--c-gem-web)"></span>${nameHtml}</td>
              <td>${mTurns}</td>
              <td>${fmtTok(inTok)}</td>
              <td>${fmtTok(outTok)}</td>
              <td><b>${fmtTok(totTok)}</b></td>
              <td>${fmtTok(mAvg)}</td>
            </tr>
          `;
        }).join("");

    document.getElementById("bottomBody").innerHTML = `
      <div class="est-wrap">
        <div class="cap-top-row">
          <div class="cap-mini est-active">
            <div class="cap-mini-head">
              <span class="cap-mini-name"><span class="pool-dot" style="background:var(--c-gem-web)"></span>Gemini</span>
              <span class="pc-badge ${badgeCls}">${badgeTxt}</span>
            </div>
            <div class="cap-mini-dual" style="grid-template-columns:repeat(3,minmax(0,1fr));">
              <div class="cap-slot">
                <div class="cap-slot-top"><span class="cap-slot-lbl">5h 已用</span><span class="cap-slot-val">${esc(curStr)}</span></div>
                <div class="cap-slot-sub">重置 ${esc(qm.curReset)}</div>
              </div>
              <div class="cap-slot">
                <div class="cap-slot-top"><span class="cap-slot-lbl">7d 已用</span><span class="cap-slot-val">${esc(wkStr)}</span></div>
                <div class="cap-slot-sub">重置 ${esc(qm.wkReset)}</div>
              </div>
              <div class="cap-slot">
                <div class="cap-slot-top"><span class="cap-slot-lbl">近 30 天同步</span><span class="cap-slot-val">${gConvs} 会话</span></div>
                <div class="cap-slot-sub">共 ${gTurns} 轮 · 均值 ${fmtTok(avgPerTurn)} / 轮</div>
              </div>
            </div>
          </div>
        </div>
        <div class="est-sec">
          <div class="est-sec-hdr">
            <span class="est-sec-title">Gemini 分模型估算概览</span>
            <span class="est-sec-sub">估算输入 + 估算输出（含思考）</span>
          </div>
          <div class="table-box scroll-y">
            <table class="data-table">
              <colgroup>
                <col style="width:36%;">
                <col style="width:10%;">
                <col style="width:13%;">
                <col style="width:15%;">
                <col style="width:14%;">
                <col style="width:12%;">
              </colgroup>
              <thead>
                <tr>
                  <th>模型</th>
                  <th>轮次</th>
                  <th>估算输入</th>
                  <th>估算输出（含思考）</th>
                  <th>总估算 Token</th>
                  <th>均值/轮</th>
                </tr>
              </thead>
              <tbody>${gRows}</tbody>
            </table>
          </div>
        </div>
        <div class="formula-strip">
          <span>估算口径 · 按文本与思考内容估算，不含服务端缓存，同步完整后自动更新</span>
          <span class="est-sec-sub">自动校准</span>
        </div>
      </div>
    `;
    restoreTabScroll("estimate");
    return;
  }
  const showAg = activePool !== "wb";
  const showWb = activePool === "wb" || (activePool === "all" && wbTabEnabled);
  const caps5h = d?.pool_caps || {};
  const capsWk = d?.pool_caps_weekly || {};

  const discoveredPools = showAg
    ? (activePool === "ag_gem" || activePool === "ag_cg" ? [activePool] : ["ag_gem", "ag_cg"])
    : [];
  if (activePool === "all") {
    for (const k of [...Object.keys(caps5h), ...Object.keys(capsWk)]) {
      if (k && k !== "wb" && !discoveredPools.includes(k)) discoveredPools.push(k);
    }
  }

  const availPools = [...discoveredPools];
  if (showWb) availPools.push("wb");
  if (activePool === "all") {
    if (!availPools.includes(estFocusPool)) {
      estFocusPool = availPools[0] || "ag_gem";
    }
  }
  const resolvedEstPool = activePool === "all" ? estFocusPool : activePool;

  const capValStr = (c, isWeekly = false, pool = "") => {
    if (!isCapQualified(c)) {
      const cnt = Number(c?.total_samples || 0);
      const sumPct = Number(c?.total_sum_pct || 0);
      if (cnt < 3) return `采集中 (${cnt}/3)`;
      if (cnt < 5) return `采集中 (${cnt}/5)`;
      return `采集中 (${sumPct.toFixed(1)}%)`;
    }
    const hasUsd = c.est_capacity_usd != null && Number(c.est_capacity_usd) > 0;
    if (hasUsd) {
      return `≈ ${formatMoney(c.est_capacity_usd, pool ? { pool } : {})}`;
    }
    return `≈ ${fmtTok(c.est_capacity_tokens)}`;
  };
  const capPlanLabel = (c) => {
    if (!c || !c.plan) return "";
    const epochTxt = Number(c.plan_epoch || 0) > 1 ? ` · 纪元 ${c.plan_epoch}` : "";
    return `套餐 ${esc(c.plan)}${epochTxt}`;
  };
  const fmtWinStart = (ymd) => {
    const s = String(ymd || "").trim();
    const m = s.match(/^(\d{4})-(\d{2})-(\d{2})$/);
    if (m) return `${m[2]}/${m[3]} 至今`;
    const m2 = s.match(/^(\d{2})\/(\d{2})$/);
    if (m2) return `${m2[1]}/${m2[2]} 至今`;
    return "近 7 天";
  };
  const capSubStr = (c, isWeekly = false) => {
    const planTxt = capPlanLabel(c);
    const winTxt = fmtWinStart(c?.window_start_ymd);
    const totalCnt = Number(c?.total_samples || 0);
    const winCnt = Number(c?.window_samples || 0) > 0 ? Number(c.window_samples) : totalCnt;
    const sumPct = Number(c?.total_sum_pct || 0);
    const staleDays = staleDaysFromTs(c?.latest_sample_ts);
    const staleTxt = staleDays > 0 ? ` · 上次样本距今 ${staleDays} 天，新对话后自动重校` : "";
    if (isCapQualified(c)) {
      return `${planTxt ? planTxt + " · " : ""}${winTxt} · ${winCnt} 次校准${staleTxt}`;
    }
    const progTxt = winCnt < 3
      ? `${winCnt}/3 次校准`
      : (winCnt < 5 ? `${winCnt}/5 次校准` : `${winCnt} 次校准 (${sumPct.toFixed(1)}%)`);
    return `${planTxt ? planTxt + " · " : ""}${winTxt} · 当前 ${progTxt}${staleTxt}`;
  };
  const capSlotTip = (c, isWeekly = false) => {
    const totalCnt = Number(c?.total_samples || 0);
    const winCnt = Number(c?.window_samples || 0) > 0 ? Number(c.window_samples) : totalCnt;
    const totalSuffix = totalCnt > winCnt ? ` · 累计 ${totalCnt} 次校准` : "";
    if (isCapQualified(c)) return `${capSubStr(c, isWeekly)}${totalSuffix}`;
    const sumPct = Number(c?.total_sum_pct || 0).toFixed(1);
    const threshDesc = isWeekly
      ? "7d 需满 5 次且累计 ≥1.5%，或满 3 次且累计 ≥2.5%"
      : "5h 需满 5 次且累计 ≥3.0%，或满 3 次且累计 ≥5.0%";
    return `当前已采集 ${winCnt} 次校准（累计跳变 ${sumPct}% · ${threshDesc}）${totalSuffix}`;
  };

  const agCardsHtml = discoveredPools.map((pid) => {
    const meta = getCapPoolMeta(pid);
    const c5 = caps5h[pid] || {};
    const c7 = capsWk[pid] || {};
    const kVal = Number(c7.ratio_5h_7d_k || 0);
    const wCnt = Number(c7.window_ratio_sample_count || 0);
    const u5 = Number(c5.est_capacity_usd || 0);
    const u7 = Number(c7.est_capacity_usd || 0);
    const t5 = Number(c5.est_capacity_tokens || 0);
    const t7 = Number(c7.est_capacity_tokens || 0);
    const actualRatio = (u5 > 0 && u7 > 0)
      ? (u7 / u5)
      : ((t5 > 0 && t7 > 0) ? (t7 / t5) : 0);
    const kRefTxt = kVal > 0 ? ` · 同步掉电参考倍率 K = ${kVal.toFixed(2)}x` : "";
    const ratioTip = actualRatio > 0
      ? `实际容量比来源于 5h 与 7d 各自独立实测${kRefTxt} · 大步长窗口已采集 ${wCnt}/2`
      : `5h / 7d 容量联动倍率 K · 高精度大步长窗口已采集 ${wCnt}/2 个（单窗累计 ≥15% 计 1 次，满 2 次后优先采用窗口级联动）`;
    const kHtml = actualRatio > 0
      ? `<span class="est-sec-sub" title="${esc(ratioTip)}">7d/5h ≈ ${actualRatio.toFixed(2)}x</span>`
      : (kVal > 0
          ? `<span class="est-sec-sub" title="${esc(ratioTip)}">7d/5h 倍率 ${kVal.toFixed(2)}x</span>`
          : `<span class="est-sec-sub" title="${esc(ratioTip)}">窗口联动 ${wCnt}/2</span>`);
    const isCardAct = activePool === "all" && resolvedEstPool === pid;
    return `
      <div class="cap-mini ${isCardAct ? "est-active" : ""}" ${activePool === "all" ? `data-est-pool="${esc(pid)}"` : ""}>
        <div class="cap-mini-head">
          <span class="cap-mini-name"><span class="pool-dot" style="background:${meta.color}"></span>${esc(meta.name)}</span>
          ${kHtml}
        </div>
        <div class="cap-mini-dual">
          <div class="cap-slot" title="${esc(capSlotTip(c5, false))}">
            <div class="cap-slot-top"><span class="cap-slot-lbl">5h 容量</span><span class="cap-slot-val">${capValStr(c5, false, pid)}</span></div>
            <div class="cap-slot-sub" title="${esc(capSlotTip(c5, false))}">${capSubStr(c5, false)}</div>
          </div>
          <div class="cap-slot" title="${esc(capSlotTip(c7, true))}">
            <div class="cap-slot-top"><span class="cap-slot-lbl">7d 容量</span><span class="cap-slot-val">${capValStr(c7, true, pid)}</span></div>
            <div class="cap-slot-sub" title="${esc(capSlotTip(c7, true))}">${capSubStr(c7, true)}</div>
          </div>
        </div>
      </div>
    `;
  }).join("");

  const wbSummary = latestWbSummary || {};
  const baseRate = Number(wbSummary.empirical_base_credits_per_m || 0);
  const wbModels = showWb
    ? ((Array.isArray(wbSummary.models) && wbSummary.models.length > 0)
        ? wbSummary.models
        : (Array.isArray(d?.models) ? d.models.filter((m) => m.pool === "wb" || m.source === "wb") : []))
    : [];
  const wbQualCount = wbModels.filter(
    (wm) => wm.nominal_multiplier != null && Number(wm.nominal_multiplier) > 0
      && Number(wm.fit_samples || 0) >= 6
      && wm.r_squared != null && Number(wm.r_squared) >= 0.60,
  ).length;
  const wbPerCreditValHtml = (() => {
    if (baseRate > 0) {
      const tokPerCredit = 1_000_000 / baseRate;
      return {
        val: `≈ ${fmtTok(tokPerCredit)} Tok`,
        sub: `1M ≈ ${baseRate.toFixed(1)} 积分 · 95% 命中`,
      };
    }
    return {
      val: "校准中",
      sub: `达标模型 ${wbQualCount}/3`,
    };
  })();
  const bill = latestWbBilling;
  const wbBillOk = Boolean(bill && bill.logged_in);
  const wbSortedPkgs = wbBillOk ? sortWbPackagesByExpire(bill.packages) : [];
  const wbBatchesTip = wbBillOk && wbSortedPkgs.length > 0
    ? [
        `WorkBuddy 积分池 · 余额 ${Number(bill.remaining || 0).toFixed(1)} / 总额 ${Number(bill.total || 0).toFixed(1)} 积分`,
        ...wbSortedPkgs.map((p) => {
          const total = Number(p.total || 0);
          const used = p.used != null ? Number(p.used) : Math.max(0, total - Number(p.remaining || 0));
          const rem = p.remaining != null ? Number(p.remaining) : Math.max(0, total - used);
          const pTs = p.reset_at || p.expire_at;
          const pVerb = p.reset_at ? "刷新" : "到期";
          const exp = pTs ? `${wbBillingDate(pTs)} ${pVerb}（${wbBillingDaysLeft(pTs, Boolean(p.reset_at))}）` : "长期有效";
          return `${p.name || "积分包"} · 已用 ${fmtWbShort(used)}/${fmtWbShort(total)}（余 ${fmtWbShort(rem)}）· ${exp}`;
        }),
      ].join("\n")
    : "";
  const wbDrawerHtml = (wbBatchesDrawerOpen && wbBillOk && wbSortedPkgs.length > 0)
    ? `<div class="wb-batch-drawer">
        ${wbSortedPkgs.map((p) => {
          const total = Number(p.total || 0);
          const used = p.used != null ? Number(p.used) : Math.max(0, total - Number(p.remaining || 0));
          const pTs = p.reset_at || p.expire_at;
          const pVerb = p.reset_at ? "刷新" : "到期";
          const exp = pTs ? `${wbBillingDate(pTs)} ${pVerb} · ${wbBillingDaysLeft(pTs, Boolean(p.reset_at))}` : "长期有效";
          const tag = p.source === "paid" ? "付费" : p.source === "free" ? "免费/赠送" : "套餐";
          return `<div class="wb-batch-drawer-row">
            <span style="min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${esc(p.name || "积分包")} <span style="color:var(--text-3);">· ${tag}</span>${p.auto_renew ? ' <span style="color:var(--c-gem);">自动续</span>' : ""}</span>
            <span style="white-space:nowrap;">已用 ${fmtWbShort(used)} / ${fmtWbShort(total)} · ${esc(exp)}</span>
          </div>`;
        }).join("")}
      </div>`
    : "";
  const wbCardAct = activePool === "all" && resolvedEstPool === "wb";
  const wbCardHtml = showWb
    ? `
      <div class="cap-mini ${wbCardAct ? "est-active" : ""}" ${activePool === "all" ? `data-est-pool="wb"` : ""}${wbBatchesTip ? ` title="${esc(wbBatchesTip)}"` : ""}>
        <div class="cap-mini-head">
          <span class="cap-mini-name"><span class="pool-dot" style="background:var(--c-wb)"></span>WorkBuddy 积分池</span>
          <span style="display:inline-flex;align-items:center;gap:6px;">
            ${wbSortedPkgs.length > 0 ? `<button type="button" class="wb-batch-drawer-btn" id="btnToggleWbDrawer">${wbSortedPkgs.length} 批次 ${wbBatchesDrawerOpen ? "▴" : "▾"}</button>` : ""}
          </span>
        </div>
        <div class="cap-mini-dual">
          ${wbBillingSlotHtml()}
          <div class="cap-slot" title="基准采用当前池内 1.0x 综合基准、按标准高缓存配比（95% 命中 / 1% 输出）折算">
            <div class="cap-slot-top"><span class="cap-slot-lbl">1 积分可用 (x1.0)</span><span class="cap-slot-val">${wbPerCreditValHtml.val}</span></div>
            <div class="cap-slot-sub">${wbPerCreditValHtml.sub}</div>
          </div>
        </div>
        ${wbDrawerHtml}
      </div>
    `
    : "";

  const estPoolSwitchHtml = (activePool === "all" && availPools.length > 1)
    ? `<div class="seg-group" id="estPoolSwitch">
        ${availPools.map((pid) => {
          if (pid === "wb") {
            return `<button type="button" class="seg-btn ${resolvedEstPool === "wb" ? "active" : ""}" data-est-switch="wb"><span class="pool-dot" style="background:var(--c-wb)"></span>WorkBuddy</button>`;
          }
          const meta = getCapPoolMeta(pid);
          const lbl = pid === "ag_gem" ? "AGY·Gemini" : (pid === "ag_cg" ? "AGY·C&G" : meta.short);
          return `<button type="button" class="seg-btn ${resolvedEstPool === pid ? "active" : ""}" data-est-switch="${esc(pid)}"><span class="pool-dot" style="background:${meta.color}"></span>${esc(lbl)}</button>`;
        }).join("")}
      </div>`
    : "";

  const showAgTable = resolvedEstPool !== "wb";
  const showWbTable = resolvedEstPool === "wb";

  const agModels = showAgTable
    ? (Array.isArray(d?.models) ? d.models : []).filter((m) => m.pool !== "wb" && m.source !== "wb" && m.pool === resolvedEstPool)
    : [];
  const agTableHtml = showAgTable
    ? (() => {
        const rows = agModels.length === 0
          ? `<tr><td colspan="9" style="text-align:center;color:var(--text-muted);padding:18px;">暂无 AGY 模型预估数据</td></tr>`
          : agModels.map((m) => {
              const dotCol = m.pool === "ag_cg" ? "var(--c-cg)" : "var(--c-gem)";
              const isCollinear = m.fit_mode === "composite_only";
              const isPriorRatio = m.fit_mode === "prior_ratio";
              const fitObsCnt = Number(m.fit_samples > 0 ? m.fit_samples : (m.weight_sample_count || 0));
              const rateEmptyTip = isCollinear
                ? `已采集 ${fitObsCnt} 次样本，因缓存命中率高度接近暂无法拆出三项（已用综合实测兜底）`
                : (isPriorRatio
                    ? "官方比例估算：缓存命中率高度接近或样本呈台阶分布，已按官方定价比例先验中心岭回归测算三项单价"
                    : (m.in_per_m == null ? `当前已采集 ${fitObsCnt}/6 次有效样本（满 6 次后自动反推三项单价与拟合度）` : ""));
              const tdTipAttr = rateEmptyTip ? ` title="${esc(rateEmptyTip)}"` : "";
              let multHtml;
              if (m.est_multiplier === null || m.est_multiplier === undefined) {
                const sc = Number(m.sample_count || 0);
                const badgeTxt = sc < 3 ? `采集中 (${sc}/3)` : (sc < 5 ? `采集中 (${sc}/5)` : `采集中 (${sc}次)`);
                const multTip = `当前已采集 ${sc} 次单模型校准（5h 需满 5 次且累计 ≥3.0%，或满 3 次且累计 ≥5.0%，满足后自动计算倍率与容量）`;
                multHtml = `<span class="mult-pill pending" title="${esc(multTip)}">${badgeTxt}</span>`;
              } else if (m.is_baseline) {
                multHtml = `<span class="mult-pill base" title="1% ≈ ${fmtTok(m.tokens_per_pct)}">基准 1.0x</span>`;
              } else {
                const mv = Number(m.est_multiplier);
                const cls = mv >= 3.0 ? "high" : "gt";
                multHtml = `<span class="mult-pill ${cls}" title="1% ≈ ${fmtTok(m.tokens_per_pct)}">${mv.toFixed(2)}x</span>`;
              }
              const cap7dTip = m.cap_7d_source === "direct"
                ? "7d 实测直推（基于本机纯模型 7d 掉电样本，美元按实际缓存命中率折算）"
                : (m.cap_7d_source === "pool_ratio"
                    ? "按当前池 7d/5h 倍率推算（该模型 7d 独立样本尚不足）"
                    : "");
              const cap7dTipAttr = cap7dTip ? ` title="${esc(cap7dTip)}"` : "";
              const staleObsDays = staleDaysFromTs(m.latest_obs_ts);
              const staleObsTag = staleObsDays > 0
                ? `<div style="font-size:8.6px;color:var(--c-warn-txt);margin-top:2px;">上次样本距今 ${staleObsDays} 天，新对话后自动重校</div>`
                : "";
              return `
                <tr>
                  <td title="${esc(m.model_id)}"><span class="pool-dot" style="display:inline-block;margin-right:5px;background:${dotCol}"></span>${esc(m.display_name || m.model_id)}${staleObsTag}</td>
                  <td${tdTipAttr}>${fmtRatePerM(isCollinear ? null : m.in_per_m, "%", rateEmptyTip)}</td>
                  <td${tdTipAttr}>${fmtRatePerM(isCollinear ? null : m.cache_per_m, "%", rateEmptyTip)}</td>
                  <td${tdTipAttr}>${fmtRatePerM(isCollinear ? null : m.out_per_m, "%", rateEmptyTip)}</td>
                  <td><b>${fmtRatePerM(m.composite_per_m, "%")}</b></td>
                  <td>${multHtml}</td>
                  <td>${fmtEstCapCell(m.cap_5h_tokens, m.cap_5h_usd, m.pool)}</td>
                  <td${cap7dTipAttr}>${fmtEstCapCell(m.cap_7d_tokens, m.cap_7d_usd, m.pool)}</td>
                  <td class="fit-td">${renderFitBadgeHtml(m.r_squared, m.fit_confidence, fitObsCnt, m.fit_mode, m.display_r_squared)}</td>
                </tr>
              `;
            }).join("");
        return `
          <div class="est-sec">
            <div class="est-sec-hdr">
              <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;">
                <span class="est-sec-title">单模型额度预估</span>
                ${estPoolSwitchHtml}
              </div>
              <span class="est-sec-sub">基于近期实测加权反推</span>
            </div>
            <div class="table-box scroll-y">
              <table class="data-table">
                <colgroup>
                  <col style="width:17%;">
                  <col style="width:9.5%;">
                  <col style="width:9.5%;">
                  <col style="width:9.5%;">
                  <col style="width:10%;">
                  <col style="width:10.5%;">
                  <col style="width:12%;">
                  <col style="width:12%;">
                  <col style="width:10%;">
                </colgroup>
                <thead>
                  <tr>
                    <th>模型</th>
                    <th title="每 100 万未命中输入 Token 消耗的 5 小时额度百分比"><div class="th-dual"><span>未命中</span><span class="th-sub">5h(%)/1MToken</span></div></th>
                    <th title="每 100 万缓存命中输入 Token 消耗的 5 小时额度百分比"><div class="th-dual"><span>缓存命中</span><span class="th-sub">5h(%)/1MToken</span></div></th>
                    <th title="每 100 万输出 Token 消耗的 5 小时额度百分比"><div class="th-dual"><span>输出</span><span class="th-sub">5h(%)/1MToken</span></div></th>
                    <th title="按 95% 缓存命中、1% 输出占比折算的每 100 万 Token 5 小时额度消耗"><div class="th-dual"><span>综合消耗</span><span class="th-sub">5h(%)/1MToken</span></div></th>
                    <th title="相对池内基准模型的综合消耗倍率">综合倍率</th>
                    <th title="按综合消耗与 95% 命中混合单价折算的 5 小时周期满额可用 Token 与等效美元">单模型 5h 预估容量</th>
                    <th title="按 7 天周期联动倍率折算的 7 天周期满额可用 Token 与等效美元">单模型 7d 预估容量</th>
                    <th title="R² 拟合优度与校准样本数">拟合度</th>
                  </tr>
                </thead>
                <tbody>${rows}</tbody>
              </table>
            </div>
          </div>
        `;
      })()
    : "";

  const wbTableHtml = showWbTable
    ? (() => {
        const rows = wbModels.length === 0
          ? `<tr><td colspan="7" style="text-align:center;color:var(--text-muted);padding:18px;">暂无 WorkBuddy 模型预估数据</td></tr>`
          : wbModels.map((m) => {
              const isCollinear = m.fit_mode === "composite_only";
              const isPriorRatio = m.fit_mode === "prior_ratio";
              const fitObsCnt = Number(m.fit_samples || m.requests || 0);
              const rateEmptyTip = isCollinear
                ? `已采集 ${fitObsCnt} 次样本，因缓存命中率高度接近暂无法拆出三项（已用综合实测兜底）`
                : (isPriorRatio
                    ? "官方比例估算：缓存命中率高度接近或样本呈台阶分布，已按官方定价比例先验中心岭回归测算三项单价"
                    : (m.in_per_m == null ? `当前已采集 ${fitObsCnt}/6 次有效样本（满 6 次后自动反推三项单价与拟合度）` : ""));
              const tdTipAttr = rateEmptyTip ? ` title="${esc(rateEmptyTip)}"` : "";
              const nom = m.nominal_multiplier;
              const est = m.est_multiplier;
              const hasNom = nom !== null && nom !== undefined && Number.isFinite(Number(nom)) && Number(nom) >= 0;
              const isFreeModel = (hasNom && Number(nom) === 0)
                || (/(?:^|[-_])free(?:$|[-_\s(])/i.test(`${m.model || ""} ${m.display_name || ""}`) && Number(m.credits || 0) <= 0);
              let multHtml = `<span style="color:var(--text-muted);">—</span>`;
              if (isFreeModel) {
                multHtml = `<span class="mult-pill base" title="官方免费模型（0 积分）">免费 (x0)</span>`;
              } else if (est !== null && est !== undefined && Number.isFinite(Number(est))) {
                const estStr = `x${Number(est).toFixed(2)}`;
                if (nom !== null && nom !== undefined && Number(nom) === 0) {
                  multHtml = `<span>${estStr} <span class="mult-dev ok">(标称 x0)</span></span>`;
                } else if (nom !== null && nom !== undefined && Number(nom) > 0) {
                  const nomStr = `x${Number(nom).toFixed(2)}`;
                  const dev = m.multiplier_dev_pct !== null && m.multiplier_dev_pct !== undefined
                    ? Number(m.multiplier_dev_pct)
                    : ((Number(est) - Number(nom)) / Number(nom)) * 100;
                  const devR = Math.round(dev);
                  if (Math.abs(devR) >= 1) {
                    const sign = devR > 0 ? "+" : "";
                    const devCls = devR >= 15 ? "warn" : "ok";
                    multHtml = `<span>${estStr} <span class="mult-dev ${devCls}">(标称 ${nomStr}, ${sign}${devR}%)</span></span>`;
                  } else {
                    multHtml = `<span>${estStr} <span class="mult-dev ok">(标称 ${nomStr})</span></span>`;
                  }
                } else {
                  multHtml = `<span>${estStr} <span class="mult-dev ok">(池内相对)</span></span>`;
                }
              } else {
                const nomPill = hasNom
                  ? (Number(nom) === 0
                      ? `<span class="mult-pill base">标称 x0</span>`
                      : `<span class="mult-pill ${Number(nom) === 1 ? "base" : "gt"}">标称 x${Number(nom).toFixed(2)}</span>`)
                  : "";
                let reasonTxt;
                let reasonTip;
                if (wbQualCount < 3) {
                  reasonTxt = `达标模型 ${wbQualCount}/3`;
                  reasonTip = `当前已达标 ${wbQualCount}/3 个模型（需 ≥3 个 R²≥60% 且样本≥6 的带标称模型后自动测算实测倍率）`;
                } else if (fitObsCnt < 6) {
                  reasonTxt = `样本不足 ${fitObsCnt}/6`;
                  reasonTip = `池内已达标，当前模型已采集 ${fitObsCnt}/6 次样本（满 6 次后自动测算实测倍率）`;
                } else if (m.r_squared === null || m.r_squared === undefined || !Number.isFinite(Number(m.r_squared))) {
                  reasonTxt = "暂无法拟合";
                  reasonTip = "池内已达标，当前模型暂无有效统计拟合结果，暂不输出实测倍率";
                } else if (Number(m.r_squared) < 0.60) {
                  reasonTxt = "拟合度偏低";
                  reasonTip = "池内已达标，当前模型统计拟合度 R² 偏低（需 R² ≥ 60%），暂不输出实测倍率";
                } else if (!hasNom) {
                  reasonTxt = "无标称倍率";
                  reasonTip = "当前模型缺少官方标称倍率";
                } else {
                  reasonTxt = "待校准";
                  reasonTip = "当前模型正在等待综合费率校准";
                }
                const reasonHtml = `<span class="mult-dev ok" title="${esc(reasonTip)}">${reasonTxt}</span>`;
                multHtml = nomPill ? `${nomPill} ${reasonHtml}` : reasonHtml;
              }
              const fitCellHtml = isFreeModel
                ? `<span class="fit-badge high" title="免费模型不消耗积分，无需拟合积分单价">免费</span>`
                : renderFitBadgeHtml(m.r_squared, m.fit_confidence, fitObsCnt, m.fit_mode, m.display_r_squared);
              return `
                <tr>
                  <td title="${esc(m.model || m.model_id)}"><span class="pool-dot" style="display:inline-block;margin-right:5px;background:var(--c-wb)"></span>${esc(m.display_name || m.model || m.model_id)}</td>
                  <td${tdTipAttr}>${fmtRatePerM(isCollinear ? null : m.in_per_m, "", rateEmptyTip)}</td>
                  <td${tdTipAttr}>${fmtRatePerM(isCollinear ? null : m.cache_per_m, "", rateEmptyTip)}</td>
                  <td${tdTipAttr}>${fmtRatePerM(isCollinear ? null : m.out_per_m, "", rateEmptyTip)}</td>
                  <td><b>${fmtRatePerM(m.composite_per_m)}</b></td>
                  <td>${multHtml}</td>
                  <td class="fit-td">${fitCellHtml}</td>
                </tr>
              `;
            }).join("");

        const defaultTiers = [
          { name: "体验版", credits: 500 },
          { name: "标准版", credits: 4000 },
          { name: "高级版", credits: 9000 },
          { name: "旗舰版", credits: 50000 },
        ];
        const presets = (Array.isArray(wbSummary.tier_presets) && wbSummary.tier_presets.length > 0)
          ? wbSummary.tier_presets
          : defaultTiers;
        const tierCols = [];
        if (latestWbBilling?.logged_in) {
          const remCr = Number(latestWbBilling.remaining || 0);
          const totCr = Number(latestWbBilling.total || 0);
          if (remCr >= 0) {
            tierCols.push({ name: "当前剩余", credits: remCr, sub: `${Math.round(remCr)} 积分`, isCurrent: true });
          }
          if (totCr > 0 && Math.abs(totCr - remCr) > 0.01) {
            tierCols.push({ name: "持有总额", credits: totCr, sub: `${Math.round(totCr)} 积分`, isCurrent: true });
          }
        }
        presets.forEach((tp) => {
          const cr = Number(tp.credits || 0);
          tierCols.push({ name: tp.name, credits: cr, sub: `${cr} 积分`, isCurrent: false });
        });
        const tierColW = Math.floor(78 / Math.max(1, tierCols.length));
        const tierColgroup = `<col style="width:${100 - tierColW * tierCols.length}%;">` + tierCols.map(() => `<col style="width:${tierColW}%;">`).join("");
        const tierHeaders = tierCols.map((tc) => `<th><div class="th-dual"><span>${esc(tc.name)}</span><span class="th-sub">${esc(tc.sub)}</span></div></th>`).join("");
        const tierRows = wbModels.length === 0
          ? `<tr><td colspan="${tierCols.length + 1}" style="text-align:center;color:var(--text-muted);padding:14px;">暂无可用模型档位测算</td></tr>`
          : wbModels.map((m) => {
              const comp = Number(m.composite_per_m || 0);
              const cells = tierCols.map((tc) => {
                if (comp <= 0 || !Number.isFinite(comp)) return `<td style="color:var(--text-muted);">—</td>`;
                const mVal = tc.credits / comp;
                const txt = mVal >= 100 ? `${Math.round(mVal)}M` : `${mVal.toFixed(1)}M`;
                return `<td>${tc.isCurrent ? `<b>${txt}</b>` : txt}</td>`;
              }).join("");
              return `<tr><td title="${esc(m.model || m.model_id)}">${esc(m.display_name || m.model || m.model_id)}</td>${cells}</tr>`;
            }).join("");

        const wbSubTabsHtml = `
          <div class="seg-group" id="wbEstSubTabs">
            <button type="button" class="seg-btn ${wbEstSubTab === "rates" ? "active" : ""}" data-wb-est-tab="rates">单模型积分预估</button>
            <button type="button" class="seg-btn ${wbEstSubTab === "tiers" ? "active" : ""}" data-wb-est-tab="tiers">档位 Token 上限</button>
          </div>
        `;
        const isTiers = wbEstSubTab === "tiers";
        const activeTableHtml = isTiers
          ? `
            <div class="table-box scroll-y">
              <table class="data-table">
                <colgroup>${tierColgroup}</colgroup>
                <thead>
                  <tr>
                    <th>模型</th>
                    ${tierHeaders}
                  </tr>
                </thead>
                <tbody>${tierRows}</tbody>
              </table>
            </div>
          `
          : `
            <div class="table-box scroll-y">
              <table class="data-table">
                <colgroup>
                  <col style="width:22%;">
                  <col style="width:12%;">
                  <col style="width:12%;">
                  <col style="width:12%;">
                  <col style="width:12%;">
                  <col style="width:19%;">
                  <col style="width:11%;">
                </colgroup>
                <thead>
                  <tr>
                    <th>模型</th>
                    <th title="每 1M 未命中输入消耗的积分"><div class="th-dual"><span>未命中</span><span class="th-sub">(积分)/1MToken</span></div></th>
                    <th title="每 1M 缓存命中消耗的积分"><div class="th-dual"><span>缓存命中</span><span class="th-sub">(积分)/1MToken</span></div></th>
                    <th title="每 1M 输出消耗的积分"><div class="th-dual"><span>输出</span><span class="th-sub">(积分)/1MToken</span></div></th>
                    <th title="95% 缓存命中、1% 输出占比下的综合积分消耗"><div class="th-dual"><span>综合消耗</span><span class="th-sub">(积分)/1MToken</span></div></th>
                    <th title="基于综合消耗与 1.0x 基准反推的实测倍率，并对比官方标称倍率">实测倍率</th>
                    <th title="R² 拟合优度与校准样本数">拟合度</th>
                  </tr>
                </thead>
                <tbody>${rows}</tbody>
              </table>
            </div>
          `;

        return `
          <div class="est-sec">
            <div class="est-sec-hdr">
              <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;">
                ${wbSubTabsHtml}
                ${estPoolSwitchHtml}
              </div>
              <span class="est-sec-sub">${isTiers ? "按综合消耗折算 · 单位 M（百万 Token）" : "每 1M Token 消耗积分"}</span>
            </div>
            ${activeTableHtml}
          </div>
        `;
      })()
    : "";

  document.getElementById("bottomBody").innerHTML = `
    <div class="est-wrap">
      <div class="cap-top-row">${agCardsHtml}${wbCardHtml}</div>
      ${agTableHtml}
      ${wbTableHtml}
      <div class="formula-strip">
        <span>${COMPOSITE_FORMULA_TEXT}</span>
        <span class="est-sec-sub">自动校准</span>
      </div>
    </div>
  `;

  document.getElementById("btnToggleWbDrawer")?.addEventListener("click", (e) => {
    e.stopPropagation();
    wbBatchesDrawerOpen = !wbBatchesDrawerOpen;
    renderEstimateTab(d);
  });
  document.getElementById("wbEstSubTabs")?.addEventListener("click", (e) => {
    const btn = e.target.closest("[data-wb-est-tab]");
    if (!btn) return;
    const nextTab = btn.dataset.wbEstTab;
    if (!nextTab || nextTab === wbEstSubTab) return;
    wbEstSubTab = nextTab;
    tabScrollCache.estimate = 0;
    renderEstimateTab(d);
  });
  document.querySelectorAll("[data-est-pool]").forEach((el) => {
    el.addEventListener("click", () => {
      const pid = el.dataset.estPool;
      if (!pid || pid === estFocusPool) return;
      estFocusPool = pid;
      renderEstimateTab(d);
    });
  });
  document.getElementById("estPoolSwitch")?.addEventListener("click", (e) => {
    const btn = e.target.closest("[data-est-switch]");
    if (!btn) return;
    const pid = btn.dataset.estSwitch;
    if (!pid || pid === estFocusPool) return;
    estFocusPool = pid;
    renderEstimateTab(d);
  });
  restoreTabScroll("estimate");
}

function wbBillingSlotHtml() {
  const b = latestWbBilling;
  if (b && b.logged_in) {
    const sub = [];
    if (b.plan_name) sub.push(b.plan_name);
    if (b.nearest_expire_at) {
      const nearVerb = b.nearest_is_reset ? "刷新" : "到期";
      sub.push(`${wbBillingDate(b.nearest_expire_at)} ${nearVerb}（${wbBillingDaysLeft(b.nearest_expire_at, Boolean(b.nearest_is_reset))}）`);
    }
    return `
      <div class="cap-slot">
        <div class="cap-slot-top"><span class="cap-slot-lbl">积分余额 / 到期</span><span class="cap-slot-val">${Number(b.remaining || 0).toFixed(1)} 积分</span></div>
        <div class="cap-slot-sub">${esc(sub.join(" · ") || "暂无到期批次")}</div>
      </div>`;
  }
  return `
      <div class="cap-slot">
        <div class="cap-slot-top"><span class="cap-slot-lbl">积分余额 / 到期</span><span class="cap-slot-val">${b && b.error ? "登录已失效" : "待登录同步"}</span></div>
        <div class="cap-slot-sub">在设置 → 账号与同步中登录 WorkBuddy 账号</div>
      </div>`;
}

function wbBillingBatchesHtml() {
  const b = latestWbBilling;
  if (!b || !b.logged_in) return "";
  const sorted = sortWbPackagesByExpire(b.packages);
  if (!sorted.length) return "";
  const rows = sorted.map((p) => {
    const total = Number(p.total || 0);
    const used = p.used != null ? Number(p.used) : Math.max(0, total - Number(p.remaining || 0));
    const pTs = p.reset_at || p.expire_at;
    const pVerb = p.reset_at ? "刷新" : "到期";
    const exp = pTs ? `${wbBillingDate(pTs)} ${pVerb} · ${wbBillingDaysLeft(pTs, Boolean(p.reset_at))}` : "长期有效";
    const tag = p.source === "paid" ? "付费" : p.source === "free" ? "免费/赠送" : "套餐";
    return `<div class="wb-batch-row" style="display:flex;align-items:center;justify-content:space-between;gap:8px;padding:3px 0;font-size:11px;color:var(--text-2);font-variant-numeric:tabular-nums;">
      <span style="min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${esc(p.name || "积分包")} <span style="color:var(--text-3);">· ${tag}</span>${p.auto_renew ? ' <span style="color:var(--c-gem);">自动续</span>' : ""}</span>
      <span style="white-space:nowrap;">已用 ${fmtWbShort(used)} / ${fmtWbShort(total)} · ${esc(exp)}</span>
    </div>`;
  }).join("");
  return `<div class="wb-batch-card" style="margin-top:6px;padding:6px 8px;border-radius:8px;background:var(--bg-soft,rgba(127,127,127,.08));">
    <div style="font-size:11px;font-weight:600;color:var(--text-2);margin-bottom:2px;">积分批次与到期（余额 ${Number(b.remaining || 0).toFixed(1)} / 总额 ${Number(b.total || 0).toFixed(1)}）</div>
    ${rows}
  </div>`;
}
