// The engine operates on one source/account/plan epoch at a time.
// Quota is measured in percentage points. All capacity outputs are real tokens.
const QuotaForecast = (() => {
  const DAY = 86400;
  const STANDARD = 0.99 * (0.05 + 0.95 * 0.1) + 0.01 * 4;
  const sum = (items, fn) => items.reduce((n, t) => n + fn(t), 0);
  const median = xs => {
    const a = xs.slice().sort((a, b) => a - b);
    return a.length ? (a[Math.floor(a.length / 2)] + a[Math.floor((a.length - 1) / 2)]) / 2 : null;
  };
  const positive = n => Number.isFinite(n) && n > 0;
  const total = t => t.i + t.c + t.o;
  const weighted = t => t.i + t.c * 0.1 + t.o * 4;

  function callsFor(pool, source) {
    const rows = [];
    for (const item of source || []) {
      let ts, model, i, c, o, credits, speed;
      if (Array.isArray(item)) {
        [ts, model, i, c, o, credits] = item;
      } else if (pool === "gem") {
        ({ ts, model_id: model, input_tokens: i, output_tokens: o } = item);
        c = 0;
      } else {
        ({ ts, model, completion_tokens: o, credits, speed } = item);
        c = Math.min(item.cache_hit_tokens || 0, item.prompt_tokens || 0);
        i = (item.prompt_tokens || 0) - c;
        if (pool === "wb") model = item.routed_model || model;
      }
      if (![ts, i, c, o].every(x => Number.isFinite(x) && x >= 0) || !ts) continue;
      if (!i && !c && !o && !positive(credits)) continue;
      const unknown = !model || /^(unknown|n\/a|unknown[_-]model)$/i.test(model);
      const id = pool === "codex" ? (model || "?") + " · " +
        ({fast:"快速", standard:"标准", ultrafast:"超快"}[speed] || "速度未知") : model || "?";
      const t = {ts, id, i, c, o, credits, unknown, missing: !!item.missing_detail};
      // Gemini Web exposes estimated visible tokens only. Do not invent a cache.
      t.w = pool === "gem" ? total(t) : weighted(t);
      rows.push(t);
    }
    return rows.sort((a,b) => a.ts - b.ts);
  }

  function profile(calls) {
    const byId = new Map();
    const tokens = sum(calls, total);
    if (!tokens) return null;
    for (const t of calls) {
      const m = byId.get(t.id) || {id:t.id, tokens:0, w:0};
      m.tokens += total(t);
      m.w += t.w;
      byId.set(t.id, m);
    }
    const output = sum(calls, t => t.o);
    const parts = [...byId.values()].map(m => ({...m, share:m.tokens/tokens}))
      .sort((a,b) => b.share - a.share || a.id.localeCompare(b.id));
    return {tokens, parts, hit:sum(calls,t=>t.c) / Math.max(1,tokens-output), output:output/tokens};
  }

  function distance(a,b) {
    const weights = new Map(b.map(x => [x.id,x.share]));
    return Math.max(0,1-sum(a,x => Math.min(x.share,weights.get(x.id)||0)));
  }

  // A flat reading has two timestamps. The right edge measures recent speed.
  // Accumulate small changes and delayed local calls until a measurable step.
  function intervals(points, index, calls, wb, now) {
    let anchor = null, prev = null, ptr = 0, unmatched = 0, increases = 0, skipped = 0;
    const rows = [], pace = [], bills = [];
    const trendWindows = [{missing:0,count:0},{missing:0,count:0}];
    const minStep = index ? 0.3 : 0.5;
    const restart = p => { anchor = p; prev = p; pace.length = 0; };
    for (const [first,last,windows] of points) {
      const w = windows[index];
      if (!w || !Number.isFinite(w.used_pct) || first > now + 5 ||
          (!wb && (!positive(w.minutes) || !positive(w.reset_ts) ||
            first < w.reset_ts - w.minutes * 60 - 1 || last >= w.reset_ts))) {
        restart(null);
        continue;
      }
      const p = {first,last,used:w.used_pct,reset:w.reset_ts,minutes:w.minutes};
      if (!prev || p.first < prev.last || p.minutes !== prev.minutes || p.reset !== prev.reset ||
          p.used < prev.used || (wb && p.reset && p.first >= p.reset)) {
        restart(p);
        continue;
      }
      const step = p.used - prev.used;
      if (step > 0 && p.first > prev.last) {
        pace.push({start:prev.last,end:p.first,delta:step});
      }
      prev = p;
      const delta = p.used - anchor.used;
      if (delta <= 0 || (!wb && delta + 1e-8 < minStep)) continue;
      const start = anchor.first;
      anchor = p;
      if (p.first <= start || p.first - start > (wb ? 2*DAY : 6*3600) || (!wb && p.used >= 99.9)) {
        skipped++;
        continue;
      }
      const recent = p.first >= now - 14*DAY;
      if (recent) increases++;
      const trend = p.first >= now - 35*DAY ? trendWindows[Number(p.first >= now - 7*DAY)] : null;
      if (trend) trend.count++;
      while (ptr < calls.length && calls[ptr].ts <= start) ptr++;
      const from = ptr;
      while (ptr < calls.length && calls[ptr].ts <= p.first) ptr++;
      const local = calls.slice(from, ptr);
      if (wb) bills.push({ts:p.first,delta,credits:sum(local,t=>t.credits||0)});
      const mix = local.length && !local.some(t => t.unknown || t.missing) ? profile(local) : null;
      if (!mix) {
        if (recent) unmatched++;
        if (trend) trend.missing++;
        continue;
      }
      rows.push({ts:p.first, delta, mix, credits:sum(local, t=>t.credits || 0)});
    }
    const trendReliable = trendWindows.every(w => w.missing <= 0.15*w.count);
    return {rows, pace, unmatched, increases, skipped, bills, trendReliable};
  }

  // Fit consumption per million weighted tokens, using one equation per
  // interval. If model shares never vary, estimate only the observed mix.
  function solve(xs, n) {
    const a = Array.from({length:n}, () => Array(n+1).fill(0));
    for (const {x,y} of xs) {
      for (let i=0; i<n; i++) {
        for (let j=0; j<n; j++) a[i][j] += x[i]*x[j];
        a[i][n] += x[i]*y;
      }
    }
    const scale = Math.max(...a.map((r,i)=>r[i]));
    for (let i=0;i<n;i++) {
      const pivot = a[i][i];
      if (pivot < Math.max(0.15,0.015*scale)) return null;
      for (let j=i;j<=n;j++) a[i][j] /= pivot;
      for (let k=0;k<n;k++) if (k!==i) {
        const f = a[k][i];
        for (let j=i;j<=n;j++) a[k][j] -= f*a[i][j];
      }
    }
    const rates = a.map(r => r[n]);
    return rates.every(positive) ? rates : null;
  }

  function fit(rows) {
    if (rows.length < 3) return null;
    const counts = new Map();
    for (const r of rows) for (const m of r.mix.parts) counts.set(m.id,(counts.get(m.id)||0)+1);
    const ids = [...counts].filter(([,n])=>n>=3).map(([id])=>id);
    const data = [];
    for (const r of rows) {
      if (r.mix.parts.some(m=>!ids.includes(m.id))) continue;
      const w = sum(r.mix.parts,m=>m.w);
      const x = ids.map(id=>(r.mix.parts.find(m=>m.id===id)?.w || 0)/w);
      data.push({x,y:r.delta*1e6/w});
    }
    if (!data.length) return null;
    const central = median(data.map(d=>d.y));
    let coeff;
    if (ids.length === 1) coeff = [central];
    else if (ids.length<=10 && data.length>=2*ids.length+2) {
      coeff = solve(data, ids.length);
      if (coeff) {
        const clean = data.filter(d=>Math.abs(d.x.reduce((s,x,i)=>s+x*coeff[i],0)/d.y-1)<0.55);
        if (clean.length >= Math.max(2*ids.length+2,data.length*0.8)) coeff = solve(clean,ids.length);
      }
    }
    const mean = ids.map((id,i)=>({id,share:sum(data,d=>d.x[i])/data.length}));
    return {
      count:data.length, pooled:!coeff, ids,
      cost(parts) {
        if (!parts.length || parts.some(m=>!ids.includes(m.id))) return null;
        const w = sum(parts,m=>m.w);
        if (!positive(w)) return null;
        if (coeff) return sum(parts,m=>m.w*coeff[ids.indexOf(m.id)])/1e6;
        const shares = parts.map(m=>({id:m.id,share:m.w/w}));
        return distance(shares,mean) <= 0.1 ? central*w/1e6 : null;
      },
    };
  }

  function validate(rows) {
    const n = Math.max(2,Math.ceil(rows.length*0.2));
    const train = fit(rows.slice(0,-n));
    if (!train) return null;
    const ratios = rows.slice(-n).map(r=>train.cost(r.mix.parts)/r.delta).filter(positive);
    if (ratios.length<Math.max(2,Math.ceil(n*0.8))) return null;
    return {tested:ratios.length,error:sum(ratios,x=>Math.abs(x-1))/ratios.length};
  }

  function capacity(fit,parts,tokens) {
    const cost = fit?.cost(parts);
    return positive(cost) ? tokens*100/cost : null;
  }

  function standardParts(reference, web) {
    return reference.map(m=>({id:m.id,w:m.share*1e6*(web?1:STANDARD)}));
  }

  function change(rows, reference, now, web) {
    const cut = now - 7*DAY;
    const before = rows.filter(r=>r.ts<cut && r.ts>=cut-28*DAY);
    const after = rows.filter(r=>r.ts>=cut);
    const days = rs => new Set(rs.map(r=>Math.floor(r.ts/DAY))).size;
    if (before.length<8 || after.length<6 || days(before)<3 || days(after)<3) return null;
    const base=fit(before), recent=fit(after);
    if (!base || !recent || base.pooled || recent.pooled) return null;
    const ref = standardParts(reference,web);
    const oldCap=capacity(base,ref,1e6), newCap=capacity(recent,ref,1e6);
    if (!oldCap || !newCap) return null;
    const delta = newCap/oldCap-1;
    const ratio = r => base.cost(r.mix.parts)/r.delta;
    const ratios = after.map(ratio).filter(positive);
    const error = validate(before), recentError=validate(after);
    if (ratios.length < 0.9*after.length || !error || error.error > 0.2 ||
        !recentError || recentError.error > 0.25) return null;
    const consistent=sum(ratios,x=>Math.sign(x-1)===Math.sign(delta) && Math.abs(x-1)>0.1?1:0)/ratios.length;
    const mean = (rs,field) => sum(rs,r=>r.mix[field])/rs.length;
    const habit = Math.abs(mean(before,"hit")-mean(after,"hit"))>0.08 ||
      Math.abs(mean(before,"output")-mean(after,"output"))>0.04;
    const signal = Math.abs(delta)>=0.2 && consistent>=0.8 && !habit;
    return {delta,signal,habit,oldCap,newCap,prior:before.length,recent:after.length};
  }

  function eta(steps,used,reset,now,wb) {
    if (used >= 100) return {state:"empty"};
    const horizon=wb ? DAY : 3*3600;
    const last=steps.at(-1);
    if (!last || now-last.end > (wb ? 3600 : 1200)) return {state:"idle"};
    const recent = steps.filter(p=>p.start>=now-horizon && p.end<=now+5 && p.end>p.start);
    if (recent.length<2) return {state:"collect"};
    const start=recent[0].start;
    const span=now-start;
    if (span<60) return {state:"collect"};
    // Integrate over elapsed time including idle gaps. Recent consumption has greater weight.
    const decay = t=>Math.exp((t-now)*Math.LN2/(horizon/3));
    const seconds=(1-decay(start))*horizon/(3*Math.LN2);
    const pace=sum(recent,r=>r.delta*decay((r.start+r.end)/2))/seconds;
    if (!positive(pace)) return {state:"collect"};
    const secondsLeft=(100-used)/pace;
    const state=reset && now+secondsLeft>=reset ? "reset" : "estimate";
    return {state,secondsLeft,perHour:pace*3600,span};
  }

  function reconcile(rows,full) {
    if (!rows.length) return null;
    const recent=rows.slice(-12);
    const billed=sum(recent,r=>r.delta)*full/100;
    const local=sum(recent,r=>r.credits);
    const gap=billed-local;
    return {billed,local,gap,count:recent.length,mismatch:Math.abs(gap)>Math.max(0.5,billed*0.15)};
  }

  function analyze({pool, samples, source, now, current, webReady=true, stale=false, references=[]}) {
    const wb=pool==="wb", web=pool==="gem";
    const points=samples?.points || [];
    const epoch=samples?.epoch || 0;
    const all=callsFor(pool,source).filter(t=>t.ts>=Math.max(epoch,now-42*DAY) && t.ts<=now);
    const calls=wb ? all.filter(t=>positive(t.credits) && !t.missing && !t.unknown && total(t)>0) : all;
    const personal=profile(calls.filter(t=>t.ts>=now-14*DAY));
    const full=wb ? current.total : 100;
    const windows=[];
    for (const [index,w] of current.windows.entries()) {
      if (!w || !Number.isFinite(w.used)) continue;
      const result={index,label:w.label,used:w.used,reset:w.reset,full};
      windows.push(result);
      const latest=points.at(-1);
      const reading=latest?.[2]?.[index];
      if (stale || (w.reset && w.reset<=now) || current.ts<now-(wb?6:2)*3600) {
        const subject=wb?"账单":"额度";
        result.reason=w.reset && w.reset<=now
          ? (wb?"积分批次已变动，请刷新账单":"已到重置时间，请刷新额度")
          : stale ? subject+"为缓存，请重新同步"
          : subject+"已超过 "+(wb?6:2)+" 小时未更新";
        continue;
      }
      if (!wb && (!positive(w.reset) || !positive(w.minutes))) {
        result.reason="周期不明";
        continue;
      }
      if (!reading || !epoch || (pool==="codex" && !samples.verified) ||
          Math.abs(latest[1]-current.ts)>1 || Math.abs(reading.used_pct-w.used)>0.11 ||
          (!wb && (reading.minutes!==w.minutes || reading.reset_ts!==w.reset))) {
        result.reason=pool==="codex" && !samples?.verified ? "账号待确认" : "等待额度采样";
        continue;
      }
      const measured=intervals(points,index,all,wb,now);
      result.used=reading.used_pct;
      result.eta=eta(measured.pace,result.used,w.reset,now,wb);
      result.unmatched=measured.unmatched;
      result.increases=measured.increases;
      if (web && !webReady) {result.reason="等待对话同步"; continue;}
      const reconciled=wb ? reconcile(measured.bills,full) : null;
      result.reconciled=reconciled;
      // Billing already records per-call credits. Never turn a balance drop into a model price.
      const rows=wb ? calls.map(t=>({ts:t.ts,delta:t.credits*100/full,mix:profile([t])})) : measured.rows;
      const recent=rows.filter(r=>r.ts>=now-14*DAY);
      result.count=recent.length;
      const check=validate(recent);
      result.check=check;
      const valid=fit(recent);
      const uncertain = measured.unmatched>0 && measured.unmatched/Math.max(1,measured.increases)>0.15;
      result.unreliable=uncertain || !!reconciled?.mismatch;
      const reliable = check && check.error<=0.25 && valid?.count>=5;
      result.confidence=!check ? "采集中" : check.error>0.35 || result.unreliable ? "低" :
        check.tested>=5 && check.error<=0.15 && !web && (pool!=="codex" || !personal?.parts.some(m=>m.id.endsWith("速度未知"))) ? "较高" : "一般";
      if (result.unreliable) {result.reason=wb ? "账单待核对" : "存在未配对用量"; continue;}
      if (!personal || !recent.length) {result.reason=wb ? "等待付费明细" : "等待用量配对"; continue;}
      if (recent.length<5) {result.reason="样本不足"; continue;}
      if (!check || !valid) {result.reason="样本已达 5 个，待验证模型配比"; continue;}
      const proposed=personal.parts.map(({id,share})=>({id,share}));
      const saved=references[index];
      const reference=saved?.parts || proposed;
      result.proposed=proposed;
      result.reference=reference;
      result.pooled=valid.pooled;
      result.change=measured.trendReliable ? change(rows,reference,now,web) : null;
      if (check.error>0.35) {result.reason="预测偏差较大";continue;}
      const cap=capacity(valid,personal.parts,personal.tokens);
      if (cap) {
        result.personal=cap;
        result.remaining=cap*Math.max(0,100-result.used)/100;
      }
      result.standard=capacity(valid,standardParts(reference,web),1e6);
      if (!valid.pooled && reliable) {
        result.modelRates=valid.ids.map(id=>({
          id, perMillion:valid.cost(standardParts([{id,share:1}],web)),
          samples:recent.filter(r=>r.mix.parts.some(m=>m.id===id)).length
        }));
      }
      result.canLock=!!(reliable && cap && result.standard);
      if (!cap) result.reason="配比覆盖不足";
    }
    const available=windows.filter(w=>Number.isFinite(w.remaining));
    const limiting=available.sort((a,b)=>a.remaining-b.remaining)[0];
    return {pool,epoch,personal,windows,limiting};
  }

  return {analyze, profile, callsFor, intervals, fit, validate, change, eta, reconcile};
})();
if (typeof module !== "undefined") module.exports = QuotaForecast;
