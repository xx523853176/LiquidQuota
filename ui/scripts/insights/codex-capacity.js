// Both tabs consume one Rust report, including the same account epoch and price table.
let codexRateIndex = 0;
const cxMixedNote = "自动审批消耗暂时无法单独拆分，已并入当轮模型，按该模型的 API 单价估算。";
const cxPct = v => (v * 100).toFixed(1) + "%";
function cxWindows(report) {
  return (report?.windows || []).map(w => {
    const cap = report.capacities?.find(c => c.index === w.index);
    const ready = w.eta != null || w.count != null;
    return {...w, latest:(ready && cap?.latest) || {count:0,models:[],counts:{},reason:w.reason || "等待有效样本"},history:cap?.history || []};
  });
}
function cxOptions(items, selected, attr) {
  return `<div class="seg-group">${items.map(([k,v])=>`<button type="button" data-${attr}="${esc(String(k))}" class="seg-btn ${k===selected?"active":""}">${esc(v)}</button>`).join("")}</div>`;
}
async function renderCodexEstimate(d) {
  const body = document.getElementById("bottomBody");
  body.innerHTML = `<div class="est-wrap"><div id="codexMetrics" class="cap-top-row">正在回算容量…</div>
    <div class="est-sec" id="cxModels"></div>
    <button type="button" class="forecast-line" id="poolForecast" hidden></button>
    <div id="cxBasis" class="kpi-lbl" hidden></div></div>`;
  const top = body.querySelector("#codexMetrics");
  const table = body.querySelector("#cxModels");
  ForecastPanel.mount(body.querySelector("#poolForecast"), "codex");
  const report = await ForecastPanel.get("codex").catch(()=>null);
  if (!top.isConnected) return;
  const windows = cxWindows(report);
  if (!windows.length) {
    top.textContent = codexSource()?.error || "等待 Codex 同步额度与本机调用";
    return;
  }
  const basis = body.querySelector("#cxBasis");
  const merged = windows.filter(w=>w.latest.combinedFee || w.latest.combinedModels);
  if (merged.length) {
    basis.hidden = false;
    basis.textContent = merged.map(w=>w.label).join(" / ")+" · "+cxMixedNote;
  }
  const plan=codexSource()?.status_hint || "";
  const verifiedFee = w=>w.latest.usd>0 && !w.latest.provisional;
  const ratio = windows.length===2 && windows[0].label==="5h" && windows[1].label==="7d" && windows.every(verifiedFee) && !!windows[0].latest.combinedFee === !!windows[1].latest.combinedFee
    ? "7d/5h ≈ "+(windows[1].latest.usd/windows[0].latest.usd).toFixed(2)+"×" : "";
  const slots=windows.map(({latest:a,label,change})=>{
    const missing = [...new Set((a.missingPrices||[]).map(id=>codexLabel(id)))].join("、");
    const mix = a.reviewMix;
    const partial = a.knownOnly>0 ? "仅已定价部分 ≈ "+formatMoney(a.knownOnly) : "";
    let value = "—", hint = a.reason || "待验证";
    if (a.usd>0) {
      value = (a.provisional ? (a.feeCheck?.level||"初估")+" " : "≈ ") +formatMoney(a.usd);
      hint = (a.combinedFee ? "含审批混算 · " : "")+a.pricedCount+" 次校准 · "+(a.provisional?"待回测":(a.feeCheck?.level||"回测")+" · 误差 "+cxPct(a.feeError));
      if (a.excluded) hint+=" · 缺价排除 "+a.excluded+" 组";
    } else if (partial || mix) {
      value = partial || "费用待验证";
      hint = (partial ? "费用不含"+missing+" · " : "") + a.count+" 组";
      if (mix) hint += " · 含审批组合 ≈ "+fmtTok(mix.tokens)+" Token · 误差 "+cxPct(mix.error);
    } else if (a.pricedCount!=null && a.pricedCount<2) {
      value="采集中 "+a.pricedCount+"/2";
      hint=a.excluded?"缺价排除 "+a.excluded+" 组"+(missing?" · "+missing:""):"至少 2 组完整计价，累计达到 2 个读数步长";
    }
    if(a.priceSince>0 && a.priceSince>a.ts-14*86400) hint+=" · "+new Date(a.priceSince*1000).toLocaleDateString("zh-CN")+" 起按新价";
    if(a.feeCheck?.level==="样本分歧大") hint="两组费用相差过大，继续采集";
    if(change?.signal) hint+=" · 容量变化待核实";
    const tip = [hint, cxCoverage(a), a.feeCheck ? ("累计 "+a.feeCheck.steps+" 个步长 · 每步 "+a.feeCheck.tick+" 个百分点") : "", a.combinedFee ? cxMixedNote : "", mix?"组合容量按近期实际配比估算，含审批 Token，不能当作主模型独享容量。":"",
      partial?"仅按有单价的调用折算，未计入 "+missing+"，不参与完整费用历史。":"",
      "API 等效费用按请求折算，服务档位未记录时参考标准价。"].filter(Boolean).join("\n");
    return {label, value, tip, hint:[plan?"套餐 "+plan:"",a.pricedCount!=null?"近 14 天":"",hint].filter(Boolean).join(" · ")};
  });
  top.innerHTML = capacityCard("codex", `<span class="est-sec-sub">${esc(ratio || "实际配比")}</span>`, slots);
  const ids = new Set(windows.flatMap(w=>Object.keys(w.latest.counts)));
  for (const m of report.modes || []) ids.add(m.id);
  if (!ids.size) for (const m of d.models || []) ids.add(m.model_id || m.display_name);
  for (const id of ids) if(isCodexReview(id)) ids.delete(id);
  const cell = m => {
    if (!m) return "—";
    const note = m.usd == null ? "暂无可用单价" : m.observedUsd
      ? "费用根据同一费率段的实际消耗和额度变化估算" : "费用按标准配比与参考单价估算";
    return `<span title="满额 Token 按标准配比折算。${note}">${fmtEstCapCell(m.tokens, m.usd, "codex")}</span>`;
  };
  function draw() {
    const win = windows.find(w=>w.index===codexRateIndex) || windows[0];
    const a = win.latest;
    const rows = [...ids].map(id=>{
      const find = w => w.latest.models.find(m=>m.id===id);
      const m = find(win);
      const n = a.counts[id] || 0;
      const pure = a.pureCounts?.[id] || 0;
      const modelName = codexLabel(id,[...ids]);
      const modelCell = `<td title="${esc(modelName)}"><span class="source-logo" aria-hidden="true" style="margin-right:5px;color:var(--c-codex)">${LQCommon.logoSvg("codex")}</span>${esc(modelName)}</td>`;
      if (!m && n > pure && pure < 5 && !windows.some(w=>find(w))) {
        const reason = a.hasReview ? "混合区间含审批，暂不能分开估算" : "模型配比变化不足，暂不能分开估算";
        return `<tr>${modelCell}<td colspan="${5+windows.length}" class="cx-mixed-note">${esc(reason)} · 单独使用 ${pure} 组，混合 ${n-pure} 组</td><td>待分离</td></tr>`;
      }
      const mode = {"按价折算":"price_scale","价格辅助":"prior_ratio", "联合推断":"joint", "综合消耗":"composite_only"}[m?.mode] || "three_rate";
      const fit = a.pricedCount==null ? "待同步" : m
        ? renderFitBadgeHtml(m.r2, m.confidence, m.n, mode, m.displayR2, m.error)
        : n<5 ? `采集中 ${n}/5` : "未通过验证";
      const multiple = rateMultiplier(m?.multiple, id === a.base, a.base ? "基准模型 "+codexLabel(a.base,[...ids]) : "等待可验证的基准模型");
      const name = codexLabel(id,[...ids]).split(" · ");
      const tier = name.length>1 ? name.pop() : "";
      return `<tr><td title="${esc(codexLabel(id,[...ids]))}"><span class="source-logo" aria-hidden="true" style="margin-right:5px;color:var(--c-codex)">${LQCommon.logoSvg("codex")}</span>${esc(name.join(" · "))}${tier?`<span class="cx-speed">${esc(tier)}</span>`:""}</td>
        ${[0,1,2].map(i=>`<td>${fmtRatePerM(m?.rates?.[i],"%","三项无法独立拟合时仅展示综合消耗")}</td>`).join("")}
        <td><b>${fmtRatePerM(m?.rate,"%")}</b></td>
        <td>${multiple}</td>
        ${windows.map(w=>`<td>${cell(find(w))}</td>`).join("")}
        <td class="fit-td">${fit}</td></tr>`;
    });
    table.innerHTML = `<div class="est-sec-hdr"><span class="est-sec-title">单模型额度预估
      ${windows.length>1?cxOptions(windows.map(w=>[w.index,w.label]),win.index,"cxrate"):""}</span>
      <span class="est-sec-sub" title="综合消耗和满额 Token 按统一标准配比折算，费用优先按实际配比估算。周期按钮切换三项消耗、倍率与拟合度。">${esc(win.label)} 每百万 Token 消耗 · 标准配比（95% 命中 / 1% 输出）</span></div>
      <div class="table-box scroll-y"><table class="data-table"><thead><tr><th>模型</th>${renderRateHead(win.label,windows.map(w=>w.label))}</tr></thead>
      <tbody>${rows.join("") || `<tr><td colspan="${7+windows.length}">等待本机模型调用</td></tr>`}</tbody></table></div>`;
    table.querySelectorAll("[data-cxrate]").forEach(b=>b.onclick=()=>{codexRateIndex=Number(b.dataset.cxrate);draw()});
    restoreTabScroll("estimate");
  }
  draw();
}

function cxCoverage(a, model=false, modelId="") {
  if (a.pricedCount == null) return a.reason || "待同步";
  const total = "近 14 天已校准 "+a.count+" 组"+(a.beforePrice?" · 调价前及跨价 "+a.beforePrice+" 组另计":"");
  if (!model && a.combinedFee) return total+" · 直接计价 "+a.directCount+" 组 · 含审批混算后可用 "+a.pricedCount+" 组";
  if (model) {
    const n = modelId ? a.pureCounts?.[modelId] || 0 : Object.values(a.pureCounts || {}).reduce((v,n)=>Math.max(v,n),0);
    const suffix = n < 5 ? "至少 5 组单独使用，或混合配比可区分并通过回测" : "需通过独立回测";
    return total+" · "+(modelId ? "本模型" : "单个模型最多")+"单独使用 "+n+" 组 · "+suffix;
  }
  const missing = [...new Set((a.missingPrices||[]).map(id=>codexLabel(id)))].join("、");
  const details = a.excluded ? " · "+a.excluded+" 组因"+(missing || "部分调用")+"缺价排除" : "";
  return total+" · 完整计价 "+a.pricedCount+" 组"+details+(a.pricedCount < 5 ? " · 至少 5 组完整计价并通过回测" : a.reason ? " · "+a.reason : "");
}

async function renderCodexHistory() {
  stopFlowFiberAnim();
  saveMountedScrollPositions();
  const body = document.getElementById("bottomBody");
  body.innerHTML = '<section class="cap-wrap" id="quotaHistory">正在回算每日容量…</section>';
  const host = body.firstElementChild;
  const report = await ForecastPanel.get("codex").catch(()=>null);
  if (!host.isConnected) return;
  const windows = cxWindows(report);
  const names = [...new Set(windows.flatMap(w=>w.history.flatMap(day=>day.models.filter(m=>!isCodexReview(m.id)).map(m=>m.id))))];
  function draw() {
    const cutoff = capacityCutoff();
    const tokens = capModelTokens;
    const fmt = v=>tokens ? fmtTok(v) : formatMoney(v, {pool:"codex"});
    const series = [];
    const dates = new Set();
    for (const w of windows) {
      const week = w.label==="7d";
      const styles = week ? MODEL_7D_STYLES : MODEL_5H_STYLES;
      const models = new Set(w.history.flatMap(day=>day.models.map(m=>m.id)));
      const ids = names.filter(id=>models.has(id));
      if (!tokens) ids.unshift(null);
      for (const id of ids) {
        const isModel = id!=null;
        const idx = names.indexOf(id);
        const label = (isModel ? codexLabel(id,names) : "Codex")+" "+w.label;
        const points = new Map();
        const sd = {
          key:`codex:${w.index}:${isModel?"model:"+id:"pool"}`, period:w.label, label, isModel, points,
          pairKey:id, dashed:isModel || week, symbol:isModel?"┄":week?"◌":"●",
          color:isModel ? getModelColor(idx,isLightTheme()) : "var(--c-codex)",
          ...(isModel ? styles[idx%styles.length] : {dashArray:week?"11 6":"",strokeWidth:week?1.8:2}),
          singlePointText:p=>w.label+" "+fmt(p.v),
        };
        sd.visible = capacityVisible(sd);
        for (const day of w.history) {
          if (day.date<cutoff) continue;
          const obj = isModel ? day.models.find(m=>m.id===id) : day;
          const value = tokens ? obj?.tokens : obj?.usd;
          if (!(value>0)) continue;
          if (sd.visible) dates.add(day.date);
          const combined = !!(isModel ? day.combinedModels : day.combinedFee);
          const basis = isModel ? [combined,obj.mode,tokens || obj.observedUsd].join("/") : String(combined);
          points.set(day.date,{value,usd:obj.usd,tok:obj.tokens,n:obj.n??day.pricedCount??day.count,
            error:obj.error??day.feeError,combined,basis});
        }
        sd.hasHist = points.size>0;
        series.push(sd);
      }
    }
    const selected = series.filter(s=>s.visible);
    const days = [...dates].sort();
    const empty = !selected.length && series.length ? "请选择要对比的曲线" :
      !windows.length ? "等待 Codex 同步" : tokens || selected.length && selected.every(s=>s.isModel) ? "暂无通过回测的单模型容量" : "暂无通过回测的全池费用";
    host.innerHTML = `<div class="cap-chart-card">
      ${capacityControls(series,days.length)}
      ${!days.length ? `<div id="codexEmpty" class="cap-empty-soft">${empty}</div>` :
        `<div class="cap-chart-svg-wrap" id="codexWrap"><svg style="width:100%;height:100%;display:block;overflow:hidden" id="codexSvg"></svg><div class="chart-tooltip" id="codexTip"></div></div>`}
      </div><div class="kpi-lbl" id="codexNote"></div>`;
    bindCapacityControls(host,series,draw);
    restoreTabScroll("history");
    const note = host.querySelector("#codexNote");
    if (!days.length) {
      if (selected.length || !series.length) note.textContent = windows.map(w=>w.label+" · "+cxCoverage(w.latest,tokens || selected.length>0 && selected.every(s=>s.isModel))).join("　");
      return;
    }
    const visible = selected.filter(s=>s.hasHist);
    const summary = visible.length>2 ? [] : visible.map(s=>{
      const v = [...s.points.values()];
      if (v.some(e=>e.basis!==v[0].basis)) return s.label+" 估算口径变化，已分段";
      const diff = v.at(-1).value/v[0].value-1;
      return s.label+" "+fmt(v[0].value)+(v.length>1 ? " → "+fmt(v.at(-1).value)+"（"+(diff>0?"+":"")+cxPct(diff)+"）" : "");
    });
    const hasMixed = visible.some(s=>Array.from(s.points.values()).some(e=>e.combined));
    note.textContent = summary.concat(tokens?"标准配比":"统一单价回算",hasMixed?cxMixedNote:"估值变化不能单独证明官方调额").join("　·　");
    const timeline = [];
    for (let t=Date.parse(days[0]);t<=Date.parse(days.at(-1));t+=86400000) timeline.push(new Date(t).toISOString().slice(0,10));
    renderMultiSeriesHistoryChart({svgEl:host.querySelector("#codexSvg"),wrapEl:host.querySelector("#codexWrap"),tooltipEl:host.querySelector("#codexTip"),
      dates:timeline,series,formatYTick:fmt,tooltipHeaderRight:tokens?"折算总 Token":`等效价值 (${currencySymbol()})`,
      renderTooltipRow:(s,e,v)=>{
        const values = e ? [e.usd>0?formatMoney(e.usd,{pool:"codex"}):"",e.tok>0?"≈"+fmtTok(e.tok):""].filter(Boolean).join(" · ") : "—";
        const meta = e ? e.n+" 组"+(Number.isFinite(e.error)?" · 回测误差 "+cxPct(e.error):"")+(e.combined?" · 含审批混算":"") : "未验证";
        return `<div class="tt-row-3"><span class="tt-name"><span style="color:${s.color};margin-right:4px;">${s.symbol}</span>${esc(s.label)}</span><span class="tt-val">${esc(values)}</span><span class="tt-meta">${esc(meta)}</span></div>`;
      }});
  }
  draw();
}
