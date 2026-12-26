// One compact line on the quota page. The dialog is a snapshot so that a
// background refresh cannot change the target while editing the baseline.
const ForecastPanel = (() => {
  const names = {ag_gem:"AGY·Gemini", ag_cg:"AGY·Claude", codex:"Codex", gem:"Gemini Web", wb:"WorkBuddy"};
  const dialog = document.getElementById("forecastDialog");
  const pending = new Map();
  const cache = new Map();
  const fmt = n => Number.isFinite(n) ? fmtTok(n) : "—";
  const pct = n => (100*n).toFixed(1) + "%";
  const when = ts => {
    if (!Number.isFinite(ts) || ts<=0) return "—";
    const d=new Date(ts*1000);
    const year=d.getFullYear()===new Date().getFullYear()?"":d.getFullYear()+"年";
    const pad=n=>String(n).padStart(2,"0");
    return year+(d.getMonth()+1)+"月"+d.getDate()+"日 "+pad(d.getHours())+":"+pad(d.getMinutes());
  };
  const sampleProgress = w => w.count<5 ? w.count+"/5" : String(w.count);
  const duration = seconds => {
    const mins=Math.max(1,Math.round(seconds/60));
    if (mins<60) return mins+" 分钟";
    if (mins>=1440) return (mins/1440).toFixed(1)+" 天";
    return Math.floor(mins/60)+" 小时"+(mins%60 ? " "+mins%60+" 分" : "");
  };
  const etaText = (w,wb) => {
    if (!w.eta) return "—";
    switch(w.eta.state) {
      case "empty": return "已用尽";
      case "estimate": return "约 "+duration(w.eta.secondsLeft)+"后用尽";
      case "reset": return wb ? "先到批次变动日" : "预计先重置";
      case "idle": return "近期无持续消耗";
      default: return "等待连续读数";
    }
  };

  function currentFor(pool) {
    if (pool==="wb") {
      const b=latestWbBilling;
      if (!b?.logged_in || !(b.total>0)) return null;
      return {ts:b.updated_at, windows:[{label:"积分",used:b.used*100/b.total,reset:b.nearest_expire_at}],
        total:b.total, stale:!!b.error};
    }
    const s=latestSnap?.sources?.find(s=>s.id===pool);
    if (!s?.has_data) return null;
    const windows=["cur","wk"].map((field,i)=>{
      if (s[field]==null) return null;
      const label = pool==="codex" ? s[field+"_label"] : (i?"7d":"5h");
      const match=/^(\d+)([mhd])$/.exec(label);
      const minutes=label==="Weekly" ? 10080 : match ? Number(match[1])*({m:1,h:60,d:1440})[match[2]] : null;
      return {label: label==="Weekly"?"7d":label,minutes,used:s[field],reset:s[field+"_reset_ts"]};
    });
    return {ts:s.updated_at,windows,stale:s.stale};
  }

  // The backend holds all raw observations. Send only the selected reference.
  // A changed epoch invalidates every cached reference, including on first open.
  const epochs = new Map();
  function load(pool,current) {
    const webReady=pool!=="gem" || !!latestGemSync?.sync_clean && !latestGemSync?.syncing;
    const key=JSON.stringify([pool,current,webReady]);
    const last=cache.get(pool);
    if (last?.key===key && Date.now()-last.at<30000) return Promise.resolve(last.data);
    if (!pending.has(key)) {
      const task=compute(pool,current,webReady).then(data=>{
        if (data?.windows?.length && currentFor(pool)?.ts===current.ts) cache.set(pool,{key,at:Date.now(),data});
        return data;
      }).finally(()=>pending.delete(key));
      pending.set(key,task);
    }
    return pending.get(key);
  }

  function readReference(key) {
    try {
      const stored=JSON.parse(localStorage.getItem(key));
      return stored?.parts?.length && stored.parts.every(p=>typeof p.id==="string" && p.share>0) ? stored : null;
    } catch { return null; }
  }
  function saveReference(key,parts,old) {
    const ref={ts:Date.now()/1000,version:(old?.version||0)+1,parts,
      history:old ? [...(old.history||[]),{version:old.version,ts:old.ts,parts:old.parts}].slice(-12) : []};
    try { localStorage.setItem(key,JSON.stringify(ref)); return ref; } catch { return null; }
  }

  async function compute(pool,current,webReady) {
    const keysFor=epoch=>current.windows.map((w,i)=>["lq.forecast.v1",pool,epoch,i,w?.minutes||0].join("."));
    const fetchReport=epoch=>invoke("get_forecast_samples",{pool,request:{
      current,webReady,epoch,references:keysFor(epoch).map(k=>readReference(k)?.parts||null)
    }});
    const known=epochs.get(pool)||0;
    let report=await fetchReport(known);
    if (!report) return null;
    const epoch=report.epoch;
    epochs.set(pool,epoch);
    const keys=keysFor(epoch);
    const references=keys.map(readReference);
    if (known!==epoch && references.some(Boolean)) {
      report=await fetchReport(epoch);
      if (report?.epoch!==epoch) return null;
    }
    if (currentFor(pool)?.ts!==current.ts) return null;
    for (const w of report.windows) {
      if (!references[w.index] && w.canLock) references[w.index]=saveReference(keys[w.index],w.proposed,null);
    }
    return {...report,keys,references,current};
  }

  function compact(report) {
    const {pool,windows,limiting}=report;
    const urgent=windows.filter(w=>w.eta?.state==="estimate")
      .sort((a,b)=>a.eta.secondsLeft-b.eta.secondsLeft)[0];
    const primary=windows.find(w=>w.eta?.state==="empty") || urgent || limiting || windows[0];
    if (!primary) return "暂无可用周期";
    const time=etaText(primary,pool==="wb");
    const lead=primary.label+" · "+(primary.eta?.state==="empty" ? "已用尽" :
      primary.remaining!=null ? "约余 "+fmt(primary.remaining)+" Token" : primary.reason||"采集中");
    const hint=windows.some(w=>w.reconciled?.mismatch) ? "账单有差异" :
      windows.some(w=>w.change?.signal) ? "容量变化待核实" :
      primary.check ? "可信度"+primary.confidence+" · 误差 "+pct(primary.check.error) :
      primary.count!=null ? "有效样本 "+sampleProgress(primary) : "";
    return [lead, time!=="—" && primary.eta.state!=="empty"?time:"",hint].filter(Boolean).join("　·　");
  }

  function changeText(w) {
    const c=w.change;
    if ((w.trendPriceSince||w.priceSince)>Date.now()/1000-35*86400) return "参考单价已变，分段比较";
    if (w.events?.length) return "出现恢复或改期，待核对";
    if (!c) return "样本或可比性不足";
    const sign=c.delta>0?"+":"";
    const note=c.methodChanged?"模型或拟合方式有变":c.habit?"使用习惯有变":c.signal?"疑似容量变化，待核实":"未见持续偏移";
    return sign+pct(c.delta)+" · "+note;
  }
  function referenceText(ref) {
    return ref.parts.map(p=>codexLabel(p.id,ref.parts.map(x=>x.id))+" "+pct(p.share)).join("、");
  }
  function mixHtml(p) {
    if (!p) return '<p>暂无可配对的用量记录。</p>';
    const colors=["#5286ed","#22b69b","#a081dc","#d49a3c","#d06a8f","#67829c"];
    return `<div class="mix-track" aria-hidden="true">${p.parts.map((m,i)=>
      `<i style="flex:${m.share};background:${colors[i%colors.length]}"></i>`).join("")}</div>
      <div class="mix-legend">${p.parts.map((m,i)=>`<span><i style="background:${colors[i%colors.length]}"></i>${esc(codexLabel(m.id,p.parts.map(x=>x.id)))} <b>${pct(m.share)}</b></span>`).join("")}</div>`;
  }

  function modelReference(pool,cap) {
    if (!pool.startsWith("ag_") || !cap?.reference_options?.length) return "";
    const history=cap.reference_history||[];
    const options=cap.reference_options.map(m=>`<option value="${esc(m)}" ${m===cap.reference_id?"selected":""}>${esc(m)}</option>`).join("");
    return `<div class="forecast-base"><label>5h 倍率基准 <select id="refModel">
      ${cap.reference_id?"":'<option value="" disabled selected>原基准暂缺样本</option>'}${options}</select></label>
      <button class="tool-btn" data-apply-model>设为 1×</button>
      <span>只改变倍率参照，保留实际用量</span></div>
      ${history.length?`<details><summary>基准切换记录（${history.length}）</summary>
      ${history.slice().reverse().map(h=>`<p>${when(h.ts)}　${esc(h.from||"自动")} → ${esc(h.to)}</p>`).join("")}</details>`:""}`;
  }

  function ratesHtml(windows,wb) {
    const ids=[...new Set(windows.flatMap(w=>w.modelRates?.filter(r=>!isCodexReview(r.id)).map(r=>r.id)||[]))];
    if (!ids.length) return "";
    return `<details><summary>按模型查看标准配比下每百万 Token 的消耗</summary>
      <table><thead><tr><th>模型</th>${windows.map(w=>`<th>${esc(w.label)}</th>`).join("")}</tr></thead>
      <tbody>${ids.map(id=>`<tr><td class="model-name">${esc(codexLabel(id,ids))}</td>${windows.map(w=>{
        const r=w.modelRates?.find(x=>x.id===id);
        if (!r) return "<td>—</td>";
        if (r.perMillion==null) return `<td>预测误差 ${pct(r.error)}，暂停估算</td>`;
        const rate=wb ? (r.perMillion*w.full/100).toFixed(2)+" 积分" : r.perMillion.toFixed(3)+"%";
        const detail=r.rates ? "<br>输入 / 缓存 / 输出　"+r.rates.map(n=>(wb?n*w.full/100:n).toFixed(3)).join(" / ") : "";
        return `<td>${rate} · ${r.samples} 样本<br>${esc(r.mode)}${detail}<br>标准满池 ${fmt(r.standardTokens)} Token<br>${r.error==null?"缺少独立验证":r.tested+" 次验证 · 误差 "+pct(r.error)}</td>`;
      }).join("")}</tr>`).join("")}</tbody></table>
      <p>按近期可配对用量推断。混合区间可能同时包含多个模型，样本数不可相加。</p></details>`;
  }

  function show(report,cap) {
    const {pool,windows,personal,current,references}=report;
    const combined = w=>report.capacities?.some(c=>c.index===w.index && c.latest.combinedFee);
    const wb=pool==="wb", web=pool==="gem";
    const row=(label,fn,cls="")=>`<tr class="${cls}"><th>${label}</th>${windows.map(w=>`<td>${esc(fn(w))}</td>`).join("")}</tr>`;
    const eq=windows[0]?.reconciled;
    const wbNote=eq ? `近 ${eq.count} 个有效区间，余额减少 ${eq.billed.toFixed(2)} 积分，本机记录 ${eq.local.toFixed(2)}，差额 ${eq.gap.toFixed(2)}。${eq.mismatch?"请核对其他设备用量或入账延迟。":"在容差内。"}` :
      "需至少两次同批次账单且余额下降，才能对账。积分包变更会重新起算。";
    const sourceNote=web ? "仅按同步到的网页对话文本估算，不包含不可见的缓存和系统开销。同步未完成时暂停容量推断。" :
      wb ? "只用有完整 Token 明细的付费调用计算容量。批次变动前的消耗速度不外推到新批次。" :
      pool==="codex" ? "额度覆盖整个账号，用量来自本机。未记录的服务档位仅按标准价参考。推理已含在输出中。归属不明或其他缺价区间不参与满池费用估算，已定价部分只作参考。" :
      "只使用当前额度池的本机记录。Gemini 和 Claude 两池、短周期和周周期分别估算。";
    const note=web?"使用固定模型配比，按可见文本 Token 估算。":
      "固定模型配比，参考输入缓存命中 95%、输出占比 1%。优先使用三项拟合值。标注「价格比例辅助」或「按价折算」时使用参考单价比例。仅有综合消耗时按 1、0.1、4 加权未命中、缓存、输出，再换算回实际 Token。";
    const fixed=windows.map(w=>{
      const ref=references[w.index];
      if (!ref) return `<p>${esc(w.label)} · 等待可验证的样本，再锁定标准配比。</p>`;
      const canUpdate=w.canLock && (w.proposed.length!==ref.parts.length || w.proposed.some(p=>Math.abs(p.share-(ref.parts.find(q=>q.id===p.id)?.share||0))>0.0005));
      return `<p>${esc(w.label)} · 第 ${ref.version} 版 · ${when(ref.ts)}　${esc(referenceText(ref))}
        ${canUpdate?`<button type="button" class="tool-btn" data-rebase="${w.index}">使用当前配比</button>`:""}</p>
        ${ref.history?.length?`<details><summary>历史配比</summary>${ref.history.slice().reverse().map(h=>`<p>第 ${h.version} 版 · ${when(h.ts)}　${esc(referenceText(h))}</p>`).join("")}</details>`:""}`;
    }).join("");
    dialog.innerHTML=`<header><h2>${esc(names[pool])} · 全池估算</h2>
      <small>额度读数 ${when(current.ts)}</small><button type="button" class="tool-btn" data-rules="5">计算说明</button><button type="button" class="tool-btn" data-close aria-label="关闭">关闭</button></header>
      <section class="forecast-scroll scroll-y">
      <table><thead><tr><th>周期</th>${windows.map(w=>`<th>${esc(w.label)} · 已用 ${w.used.toFixed(1)}%</th>`).join("")}</tr></thead><tbody>
      ${row("预计剩余 Token",w=>w.eta?.state==="empty"?"0":w.remaining==null?w.reason||"—":fmt(w.remaining),"forecast-main")}
      ${row("按近期速度",w=>etaText(w,wb))}
      ${row("按日常用量",w=>w.daily?.state==="collect"?"需 3 个消耗日":etaText({...w,eta:w.daily},wb))}
      ${web?row("预计剩余对话轮次",w=>w.turns?(w.turns[0]===w.turns[1]?"约 "+w.turns[0]:w.turns.join("–"))+" 轮":w.reason||"需 8 轮可见文本"):""}
      ${row("每小时消耗",w=>w.eta?.perHour ? (wb?(w.eta.perHour*w.full/100).toFixed(2)+" 积分":w.eta.perHour.toFixed(2)+" 个百分点"):"—")}
      ${row(wb?"最近批次变动":"重置时间",w=>w.reset?when(w.reset):"—")}
      ${row(pool==="codex" && personal?.parts?.some(p=>isCodexReview(p.id))?"个人满池 Token（含审批）":"个人满池 Token",w=>fmt(w.personal))}
      ${windows.some(w=>w.apiCapacity)?row("API 等效满池",w=>w.apiCapacity?formatMoney(w.apiCapacity,{pool})+(combined(w)?"（含审批混算）":""):"未验证"):""}
      ${windows.some(w=>w.feeTokens)?row("按费用换算满池",w=>fmt(w.feeTokens)):""}
      ${row("标准满池 Token",w=>fmt(w.standard)+(w.standard && !references[w.index]?"（暂估）":""))}
      ${row("有效样本",w=>w.count==null?"—":sampleProgress(w)+(w.count<5?" · 至少还需 "+(5-w.count)+" 个":" 个"))}
      ${windows.some(w=>w.unmatched>0)?row("未配对区间",w=>w.unmatched??"—"):""}
      ${row("历史预测平均误差",w=>w.check?pct(w.check.error)+" · "+w.check.tested+" 次":"等待验证")}
      ${row("可信度",w=>(w.confidence||"—")+(w.pooled?" · 仅综合配比":""))}
      ${windows.some(w=>w.events?.length)?row("最近额度调整",w=>w.events?.length?when(w.events[0][0])+" · "+w.events[0][1]:"未观察到"):""}
      ${row("近 7 天标准容量变化",changeText)}
      </tbody></table>
      ${windows.some(w=>w.count!=null && w.count<5)?`<p>${wb?"每次有完整 Token 明细的付费调用计 1 个样本。":"同一周期的已用额度累计增加 "+windows.map(w=>esc(w.label)+" ≥ "+(w.index?0.3:0.5)+" 个百分点").join("、")+"，并能匹配本机用量，才计 1 个样本。重复刷新不增加样本。"}每个周期至少 5 个样本，预测验证通过后再显示剩余量。</p>`:""}
      ${windows.some(w=>w.change)?windows.map(w=>w.change?`<p>${esc(w.label)} · 前期 ${fmt(w.change.oldCap)} → 近期 ${fmt(w.change.newCap)} Token，分别 ${w.change.prior}、${w.change.recent} 个样本。</p>`:"").join(""):""}
      ${wb?`<h3>积分对账</h3><p>${esc(wbNote)}</p>`:""}
      <h3>近 14 天个人配比${personal?" · "+fmt(personal.tokens)+" Token":""}</h3>
      ${mixHtml(personal)}
      ${personal?`<p>${web?"":("缓存命中 "+pct(personal.hit)+"　·　")}输出占比 ${pct(personal.output)}</p>`:""}
      ${pool==="codex" ? "<p>会话日志补充或提前定位了 "+Number(report.logChanges || 0)+" 次额度变化。相同读数只计一次，不在读数之间插值。</p>" : ""}
      ${pool==="codex" && windows.some(combined) ? "<p>"+esc(cxMixedNote)+"</p>" : ""}
      <p>${esc(sourceNote)}</p>
      ${windows.some(w=>w.apiCapacity)?'<p>API 等效满池按本机记录的价格版本分段估算，再按个人配比折算 Token，供交叉核对。缺少对应价格时不换算。</p>':""}
      <h3>标准配比</h3><p>${note}</p>${fixed}
      ${ratesHtml(windows,wb)}
      ${report.modes?.some(m=>!isCodexReview(m.id))?`<details><summary>思考强度与速度 · 每次调用均值</summary><table><thead><tr><th>模型与速度</th><th>强度</th><th>调用次数</th><th>总 Token</th><th>输出 Token</th></tr></thead><tbody>
        ${report.modes.filter(m=>!isCodexReview(m.id)).map(m=>`<tr><td class="model-name">${esc(codexLabel(m.id,report.modes.map(x=>x.id)))}</td><td>${esc(m.effort)}</td><td>${m.n}</td><td>${fmt(m.mean)}</td><td>${fmt(m.output)}</td></tr>`).join("")}</tbody></table><p>按原始记录分组，任务难度也会影响均值。</p></details>`:""}
      ${modelReference(pool,cap)}
      ${windows.filter(w=>w.link).map(({link:l})=>`<details><summary>周额度联动 · ${l.weight>0?"已融合":"偏差过大，沿用周实测"}</summary><p>独立估算 ${fmt(l.raw)} Token，短周期推算 ${fmt(l.derived)} Token。用 ${l.pairs} 个同期${l.large?"大窗口":"区间"}估计倍率 ${l.ratio.toFixed(2)}×，短周期权重 ${pct(l.weight)}。历史比较保留独立估算。</p></details>`).join("")}
      <details><summary>计算和变化判断依据</summary>
      ${windows.filter(w=>w.rebounds).map(w=>`<p>${esc(w.label)} 有 ${w.rebounds} 次小幅回落。保留原高点，恢复到高点前不重复计入消耗。</p>`).join("")}
      <p>个人容量按近 14 天各模型用量折算，越近的记录权重越高（5 天衰减时间常数），总量仍是实际记录。剩余量按个人容量乘以当前剩余百分比。双周期分别约束可用量，不能相加。配比无法拆分时，只估与样本配比接近的组合。</p>
      <p>每个周期至少 5 个有效样本，模型另按最多 3 段纯模型记录滚动验证。全池最后约 20%（至少 2 个）用于检验前段预测。误差为平均绝对百分比误差。误差超过 35% 或未配对比例超过 15%时暂停容量预估。耗尽时间根据同周期近期读数独立计算，空闲后停止外推。日常用量取近 14 天有消耗记录的日均值。网页剩余轮次按近期每轮可见文本量的上下四分位数折算，仅供参考。</p>
      <p>近 7 天与此前 28 天用同一配比比较，前后至少 8、6 个样本且各覆盖 3 天。变化达到 20%、方向持续一致且习惯相近才提示。设备、同步延迟、模型切换都可能影响结果，无法据此断定官方调额。</p>
      <p>标准配比保存在本机，更新时保留最近 12 版。切换套餐或检测到账户变化后分开采样。未提供账号标识的平台无法自动识别所有换号情况。</p></details>
      <p role="status" id="forecastStatus"></p></section>`;
    dialog.querySelector("[data-close]").onclick=()=>dialog.close();
    dialog.querySelector("[data-apply-model]")?.addEventListener("click",async e=>{
      const model=dialog.querySelector("#refModel").value;
      if (!model || model===cap.reference_id) return;
      e.currentTarget.disabled=true;
      try {
        await invoke("select_ag_baseline",{pool,model,epoch:cap.plan_epoch});
        dialog.close();
        refreshInsights();
      } catch(err) {
        dialog.querySelector("#forecastStatus").textContent=String(err);
      }
    });
    dialog.querySelectorAll("[data-rebase]").forEach(el=>el.onclick=()=>{
      const index=Number(el.dataset.rebase);
      const w=windows.find(x=>x.index===index);
      if (!w?.canLock || currentFor(pool)?.ts!==current.ts ||
          !saveReference(report.keys[index], w.proposed, references[index])) {
        dialog.querySelector("#forecastStatus").textContent="未能更新，请重新打开估算页。";
        return;
      }
      cache.delete(pool);
      dialog.close();
      applyUnifiedRender();
    });
    if (!dialog.open) dialog.showModal();
    dialog.querySelector(".forecast-scroll").scrollTop=0;
  }

  async function mount(button,pool,cap) {
    if (!button || !names[pool]) return;
    const cur=currentFor(pool);
    button.hidden=false;
    button.onclick=null;
    const title=`<strong>${esc(names[pool])} · 全池估算</strong>`;
    button.disabled=true;
    const render=msg=>{button.innerHTML=title+"<span>"+esc(msg)+"</span>";};
    if (!cur || !cur.windows.some(Boolean)) {
      render(pool==="wb"?"等待账单同步":"等待额度同步");
      return;
    }
    if (button.dataset.forPool!==pool || !button.textContent) render("正在读取本机记录…");
    button.dataset.forPool=pool;
    const rev=String(Number(button.dataset.rev||0)+1);
    button.dataset.rev=rev;
    try {
      const report=await load(pool,cur);
      if (!button.isConnected || rev!==button.dataset.rev || currentFor(pool)?.ts!==cur.ts) return;
      if (!report) {render("等待额度采样");return;}
      render(compact(report));
      button.insertAdjacentHTML("beforeend","<b>查看依据 ›</b>");
      button.disabled=false;
      button.onclick=()=>show(report,cap);
    } catch (err) {
      if (rev===button.dataset.rev) render("暂时无法读取估算数据");
    }
  }
  dialog.addEventListener("click",e=>{
    if (e.target!==dialog) return;
    const r=dialog.getBoundingClientRect();
    if (e.clientX<r.left || e.clientX>r.right || e.clientY<r.top || e.clientY>r.bottom) dialog.close();
  });
  return {mount,when,get(pool) { const cur=currentFor(pool); return cur ? load(pool,cur) : Promise.resolve(null); }};
})();
