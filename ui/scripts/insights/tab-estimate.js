/* ==================== Tab 3: 额度预估（insights-tab-estimate.js） ==================== */
let wbEstSubTab = "rates";
const CAP_POOL_META = {
  codex: { name: window.LQCommon?.providerShort?.("codex", "Codex") || "Codex", short: "Codex", color: "var(--c-codex)" },
  ag_gem: { name: "AGY·Gemini", short: "AGY·Gem", color: "var(--c-gem)" },
  ag_cg: { name: "AGY·Claude", short: "AGY·Claude", color: "var(--c-cg)" },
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

function capacityCard(pid, heading, slots) {
  const meta = getCapPoolMeta(pid);
  return `<div class="cap-mini"><div class="cap-mini-head">
    <span class="cap-mini-name"><span class="source-logo" aria-hidden="true" style="color:${meta.color}">${window.LQCommon.logoSvg(pid)}</span>${esc(meta.name)}</span>
    ${heading}</div>
    <div class="cap-mini-dual" style="grid-template-columns:repeat(${slots.length},minmax(0,1fr))">
      ${slots.map(s=>`<div class="cap-slot" title="${esc(s.tip)}">
        <div class="cap-slot-top"><span class="cap-slot-lbl">${esc(s.label)} 容量</span><span class="cap-slot-val">${esc(s.value)}</span></div>
        <div class="cap-slot-sub">${esc(s.hint)}</div></div>`).join("")}
    </div></div>`;
}

function renderRateHead(period, windows) {
  const cols = [["未命中","未命中输入"],["缓存命中","缓存命中输入"],["输出","输出"],["综合消耗","按 95% 缓存命中、1% 输出折算的"]];
  return `${cols.map(([label, detail]) => `<th title="每 100 万${detail} Token 消耗的 ${esc(period)} 额度百分比"><div class="th-dual"><span>${label}</span><span class="th-sub">${esc(period)}(%)/1MToken</span></div></th>`).join("")}
    <th title="相对池内基准模型的综合消耗倍率">综合倍率</th>
    ${windows.map(p=>`<th title="按标准配比折算满额 Token。等效费用优先按实际用量配比估算，具体依据见单元格。">单模型 ${esc(p)} 预估容量</th>`).join("")}
    <th>拟合度</th>`;
}

function rateMultiplier(value, baseline, tip) {
  if (value == null) return "—";
  const cls = baseline ? "base" : value >= 3 ? "high" : "gt";
  return `<span class="mult-pill ${cls}" title="${esc(tip)}">${baseline ? "基准 " : ""}${Number(value).toFixed(2)}×</span>`;
}

window.fmtAgThresholdProgress = function(samples, sumPct, is7d = false, compact = false) {
  const cnt = Number(samples || 0);
  const pct = Number(sumPct || 0);
  const pct5 = is7d ? 1.5 : 3.0;
  const pct3 = is7d ? 2.5 : 5.0;
  if (cnt < 3) {
    return compact ? `采集中 ${cnt}/3` : `采集中 ${cnt}/3 组（差 ${3 - cnt} 组）`;
  }
  if (cnt >= 5) {
    const need = Math.max(0.1, pct5 - pct).toFixed(1);
    return compact ? `采集中 差 ${need}%` : `采集中（差 ${need}% 达 ${pct5.toFixed(1)}%）`;
  }
  const needPct = Math.max(0.1, pct3 - pct).toFixed(1);
  return compact ? `采集中 ${cnt}/5` : `采集中（差 ${5 - cnt} 组或差 ${needPct}%）`;
};

function renderFitBadgeHtml(rSquared, fitConfidence, fitSamples, fitMode = "", displayRSquared = null, validationError = null, validationMeta = null) {
  const samples = Number(fitSamples || 0);
  const valid = n => n != null && Number.isFinite(Number(n));
  const r2 = valid(rSquared) ? Number(rSquared).toFixed(2) : null;
  const display = displayRSquared ?? rSquared;
  const pct = valid(display) && samples > 0 ? Math.round(Math.max(0,Math.min(1, Number(display)))*100)+"%" : null;
  const hasErr = valid(validationError);
  const tested = validationMeta && valid(validationMeta.tested) ? Number(validationMeta.tested) : 0;
  const minSamples = validationMeta && valid(validationMeta.minSamples) ? Number(validationMeta.minSamples) : null;
  const error = hasErr ? (Number(validationError)*100).toFixed(1)+"%" : null;
  const errorDisplay = hasErr
    ? (tested > 0 ? `${error}（后段 ${tested} 组）` : error)
    : (minSamples != null
        ? (samples < minSamples ? `待验证（${samples}/${minSamples} 组，还差 ${minSamples - samples} 组）` : "暂无法验证")
        : null);
  const mode = ({price_scale:"按价折算", joint:"联合推断", composite_only:"综合估算", prior_ratio:"价格比例辅助"})[fitMode] || "三项拟合";
  let label = pct ? pct+" · "+samples+" 组" : samples>=6 ? "暂无法拟合" : "待拟合 "+samples+"/6";
  let note = "根据未命中输入、缓存命中和输出的用量，分别估计三项消耗。";
  if (fitMode==="price_scale") {
    label="按价折算";
    note="不到 6 组，暂按参考单价的比例拆分三项消耗。";
  } else if (fitMode==="joint") {
    label="联合推断";
    note="用不同模型的混合比例推算综合消耗，并用后续区间检验。三项消耗暂时无法单独验证。";
  } else if (fitMode==="composite_only") {
    if (!pct && samples) label="综合估算";
    note="输入、缓存和输出的占比变化较小，目前只能估算综合消耗。";
  } else if (fitMode==="prior_ratio") {
    note="各组的用量配比接近，三项消耗参考了 API 单价比例。";
  } else if (!pct) {
    note=samples<6 ? "至少需要 6 组有效样本才能尝试三项拟合。" : "现有样本无法可靠区分三项消耗，等待更多不同配比的记录。";
  }
  if (r2!=null && pct && Math.abs(Number(r2)*100-parseFloat(pct))>20) {
    if (hasErr) {
      note+=" 各组扣额差别很小时，R² 可能偏低。吻合度反映过去的偏差，判断预测效果请看回测误差。";
    } else if (minSamples != null && samples < minSamples) {
      note+=` 各组扣额差别很小时，R² 可能偏低。当前样本尚不足以留出回测（还差 ${minSamples - samples} 组达到 ${minSamples} 组门槛），暂以历史吻合度参考。`;
    } else {
      note+=" 各组扣额差别很小时，R² 可能偏低，暂以历史吻合度参考。";
    }
  }
  const cls = pct ? (fitConfidence==="high"?"high":fitConfidence==="medium"?"med":"low") : "none";
  const data=esc(JSON.stringify({mode,samples,pct,r2,error,errorDisplay,note}));
  return `<button type="button" class="fit-toggle" aria-label="${esc(label)}，拟合详情" aria-expanded="false" data-fit="${data}">
    <span class="fit-badge ${cls}">${esc(label)}<svg width="8" height="6" viewBox="0 0 8 6" aria-hidden="true"><path d="M1 1.5 4 4.5 7 1.5" fill="none" stroke="currentColor" stroke-width="1.3"/></svg></span></button>`;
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
  if (activePool === "codex") return renderCodexEstimate(d);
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
              <td title="${esc(m.model_id)}"><span class="source-logo" aria-hidden="true" style="margin-right:5px;color:var(--c-gem-web)">${window.LQCommon.logoSvg("gem")}</span>${nameHtml}</td>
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
              <span class="cap-mini-name"><span class="source-logo" aria-hidden="true" style="color:var(--c-gem-web)">${window.LQCommon.logoSvg("gem")}</span>Gemini</span>
              <span class="pc-badge ${badgeCls}">${badgeTxt}</span>
            </div>
            <div class="cap-mini-dual" style="grid-template-columns:repeat(3,minmax(0,1fr));">
              <div class="cap-slot">
                <div class="cap-slot-top"><span class="cap-slot-lbl">5h 已用</span><span class="cap-slot-val">${esc(curStr)}</span></div>
                <div class="cap-slot-sub" data-live-reset-pool="gem" data-live-reset-text="cur">重置 ${esc(qm.curReset)}</div>
              </div>
              <div class="cap-slot">
                <div class="cap-slot-top"><span class="cap-slot-lbl">7d 已用</span><span class="cap-slot-val">${esc(wkStr)}</span></div>
                <div class="cap-slot-sub" data-live-reset-pool="gem" data-live-reset-text="wk">重置 ${esc(qm.wkReset)}</div>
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
        <button type="button" class="forecast-line" id="poolForecast" hidden></button>
      </div>
    `;
    ForecastPanel.mount(document.getElementById("poolForecast"), "gem");
    restoreTabScroll("estimate");
    return;
  }
  const showAg = activePool !== "wb";
  const showWb = activePool === "wb";
  const caps5h = d?.pool_caps || {};
  const capsWk = d?.pool_caps_weekly || {};

  const discoveredPools = showAg ? [activePool] : [];
  const resolvedEstPool = activePool;

  const capValStr = (c, isWeekly = false, pool = "") => {
    if(c?.fee_check?.usd>0 && !c.est_capacity_usd) return c.fee_check.level+" "+formatMoney(c.fee_check.usd,{pool});
    if(c?.price_since>0 && !c.est_capacity_usd) return "新价采集中";
    if(c?.est_capacity_usd>0) return "≈ "+formatMoney(c.est_capacity_usd,{pool});
    if (!isCapQualified(c)) {
      return window.fmtAgThresholdProgress(c?.total_samples || 0, c?.total_sum_pct || 0, isWeekly, false);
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
    return `套餐 ${c.plan}${epochTxt}`;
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
    const check=c?.fee_check;
    const planTxt = [capPlanLabel(c), c?.price_since>Date.now()/1000-14*86400 ? new Date(c.price_since*1000).toLocaleDateString("zh-CN")+" 起按新价" : ""].filter(Boolean).join(" · ");
    if (check && (check.count>=2 || c.price_since)) {
      const quality=check.level==="回测偏差大"?"待复核":check.level;
      return [planTxt, "近 14 天 "+check.count+" 组",quality, check.error!=null?"误差 "+(check.error*100).toFixed(1)+"%":""].filter(Boolean).join(" · ");
    }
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
    if (c?.fee_check?.count>=2) return capSubStr(c,isWeekly)+" · 累计 "+c.fee_check.steps+" 个步长，每步 "+c.fee_check.tick+" 个百分点"+totalSuffix;
    if (isCapQualified(c)) return `${capSubStr(c, isWeekly)}${totalSuffix}`;
    const sumPct = Number(c?.total_sum_pct || 0).toFixed(1);
    const threshDesc = isWeekly
      ? "7d 需满 5 次且累计 ≥1.5%，或满 3 次且累计 ≥2.5%"
      : "5h 需满 5 次且累计 ≥3.0%，或满 3 次且累计 ≥5.0%";
    return `当前已采集 ${winCnt} 次校准（累计跳变 ${sumPct}% · ${threshDesc}）${totalSuffix}`;
  };

  const agCardsHtml = discoveredPools.map((pid) => {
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
      ? `按 5h 与 7d 容量结果计算，周容量可能含联动推算${kRefTxt} · 大步长窗口已采集 ${wCnt}/2`
      : `5h / 7d 容量联动倍率 K · 高精度大步长窗口已采集 ${wCnt}/2 个（单窗累计 ≥15% 计 1 次，满 2 次后优先采用窗口级联动）`;
    const ratioLabel = actualRatio > 0 ? `7d/5h ≈ ${actualRatio.toFixed(2)}×`
      : kVal > 0 ? `7d/5h 倍率 ${kVal.toFixed(2)}×` : `窗口联动 ${wCnt}/2`;
    const heading = `<span class="est-sec-sub" title="${esc(ratioTip)}">${ratioLabel}</span>`;
    return capacityCard(pid,heading,[c5,c7].map((c,i)=>({
      label:i?"7d":"5h", tip:capSlotTip(c,!!i), value:capValStr(c,!!i,pid), hint:capSubStr(c,!!i)
    })));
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
  const wbCardHtml = showWb
    ? `
      <div class="cap-mini"${wbBatchesTip ? ` title="${esc(wbBatchesTip)}"` : ""}>
        <div class="cap-mini-head">
          <span class="cap-mini-name"><span class="source-logo" aria-hidden="true" style="color:var(--c-wb)">${window.LQCommon.logoSvg("wb")}</span>WorkBuddy 积分池</span>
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
              const rateEmptyTip = m.fit_mode === "joint"
                ? "混合用量只推断综合消耗，暂不拆分输入、缓存和输出单价"
                : isCollinear
                ? `已采集 ${fitObsCnt} 次样本，因缓存命中率高度接近暂无法拆出三项（已用综合实测兜底）`
                : (isPriorRatio
                    ? "价格比例辅助：缓存命中率高度接近或样本呈台阶分布，按参考单价比例辅助拟合三项消耗"
                    : (m.in_per_m == null ? `当前已采集 ${fitObsCnt}/6 次有效样本（满 6 次后自动反推三项单价与拟合度）` : ""));
              const tdTipAttr = rateEmptyTip ? ` title="${esc(rateEmptyTip)}"` : "";
              let multHtml;
              if (m.est_multiplier === null || m.est_multiplier === undefined) {
                const sc = Number(m.sample_count || 0);
                const sp = Number(m.sum_pct || 0);
                const badgeTxt = window.fmtAgThresholdProgress(sc, sp, false, true);
                const fullProg = window.fmtAgThresholdProgress(sc, sp, false, false);
                const multTip = m.tokens_per_pct != null
                  ? "已锁定的基准模型暂无有效估算，等待新样本"
                  : `${fullProg}。5h 满 5 组且累计 ≥3%，或满 3 组且累计 ≥5% 后可直算。混用时需至少 8 个配比有变化的有效区间并通过预测检验。`;
                multHtml = `<span class="mult-pill pending" title="${esc(multTip)}">${badgeTxt}</span>`;
              } else {
                multHtml = rateMultiplier(m.est_multiplier, m.is_baseline, `${m.is_baseline ? "本周期基准已锁定，" : ""}1% ≈ ${fmtTok(m.tokens_per_pct)} 加权 Token`);
              }
              const cap7dTip = m.cap_7d_source === "direct"
                ? "7d 实测直推（Token 按标准配比归一化，样本不足 15 组时结合 5h×K 平滑；美元按实际缓存命中率折算）"
                : m.cap_7d_source === "joint"
                  ? "由本池 7d 混合用量独立推断"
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
                  <td title="${esc(m.model_id)}"><span class="source-logo" aria-hidden="true" style="margin-right:5px;color:${dotCol}">${window.LQCommon.logoSvg(m.pool)}</span>${esc(m.display_name || m.model_id)}${staleObsTag}</td>
                  <td${tdTipAttr}>${fmtRatePerM(isCollinear ? null : m.in_per_m, "%", rateEmptyTip)}</td>
                  <td${tdTipAttr}>${fmtRatePerM(isCollinear ? null : m.cache_per_m, "%", rateEmptyTip)}</td>
                  <td${tdTipAttr}>${fmtRatePerM(isCollinear ? null : m.out_per_m, "%", rateEmptyTip)}</td>
                  <td><b>${fmtRatePerM(m.composite_per_m, "%")}</b></td>
                  <td>${multHtml}</td>
                  <td title="5h 满额 Token 按标准配比折算，费用优先按实际消耗计算">${fmtEstCapCell(m.cap_5h_tokens, m.cap_5h_usd, m.pool)}</td>
                  <td${cap7dTipAttr}>${fmtEstCapCell(m.cap_7d_tokens, m.cap_7d_usd, m.pool)}</td>
                  <td class="fit-td">${renderFitBadgeHtml(m.r_squared, m.fit_confidence, fitObsCnt, m.fit_mode, m.display_r_squared, m.validation_error, { tested: m.validation_tested, minSamples: m.validation_min_samples || 8 })}</td>
                </tr>
              `;
            }).join("");
        return `
          <div class="est-sec">
            <div class="est-sec-hdr">
              <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;">
                <span class="est-sec-title">单模型额度预估</span>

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
                    ${renderRateHead("5h", ["5h","7d"])}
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
                    ? "价格比例辅助：缓存命中率高度接近或样本呈台阶分布，按参考单价比例辅助拟合三项消耗"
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
                ? `<span class="fit-badge high">免费</span>`
                : renderFitBadgeHtml(m.r_squared, m.fit_confidence, fitObsCnt, m.fit_mode, m.display_r_squared, m.validation_error, { tested: m.validation_tested, minSamples: m.validation_min_samples || 8 });
              return `
                <tr>
                  <td title="${esc(m.model || m.model_id)}"><span class="source-logo" aria-hidden="true" style="margin-right:5px;color:var(--c-wb)">${window.LQCommon.logoSvg("wb")}</span>${esc(m.display_name || m.model || m.model_id)}</td>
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
                    <th>拟合度</th>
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
      <button type="button" class="forecast-line" id="poolForecast" hidden></button>
    </div>
  `;

  ForecastPanel.mount(document.getElementById("poolForecast"),resolvedEstPool,caps5h[resolvedEstPool]);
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
