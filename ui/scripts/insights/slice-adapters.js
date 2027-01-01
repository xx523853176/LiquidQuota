/* ==================== 多源时间片适配与合并（slice-adapters.js） ==================== */
// F1 新平台扩展落点：在此新增 adapt<Platform>Slice 并接入 buildUnifiedInsights / mergeUsageSlices。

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
      return new Date(d.getFullYear(), d.getMonth(), d.getDate()-29).getTime()/1000;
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
  return adaptRequestSlice(summary, winKey, granKey, "wb");
}

function adaptRequestSlice(summary, winKey, granKey, source) {
  const s = summary || {};
  const cycleStart = source === "codex" ? codexCycleStart(winKey) : null;
  const cutoff = cycleStart ?? wbWindowCutoff(winKey);
  const gran = wbResolveGranularity(winKey, granKey);
  const allReqs = Array.isArray(s.requests) ? s.requests : [];
  const requests = allReqs.filter((r) => cutoff === null || Number(r.ts || 0) >= cutoff);
  const metaByModel = new Map();
  (Array.isArray(s.models) ? s.models : []).forEach((m) => metaByModel.set(m.model, m));

  const activeSidSet = new Set(Array.isArray(s.active_session_ids) ? s.active_session_ids.map(String) : []);
  const sessStates = (s.session_states && typeof s.session_states === "object") ? s.session_states : {};
  const sessMetaMap = (s.session_meta_map && typeof s.session_meta_map === "object") ? s.session_meta_map : {};
  const isSessionActive = (rawSid) => activeSidSet.has(rawSid)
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
    const disp = source==="codex" && isCodexReview(mid) ? "自动审批" : r.display_name || meta.display_name || mid;
    const isDrop = source === "wb" && Boolean(r.is_cache_drop ?? (hit === 0 && miss >= 20000));
    const sid = r.session_id || "未归属会话";
    const shortId = source === "codex" ? sid.slice(-8) : sid.length > 12 ? `${sid.slice(0, 8)}…` : sid;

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
    if (source === "codex" && r.api_equiv_usd == null) b.unpriced = (b.unpriced || 0) + 1;
    b.wb_credits += cr;
    b.turns += 1;

    let sa = sessMap.get(sid);
    if (!sa) {
      const saWorking = isSessionActive(sid);
      sa = {
        raw_sid: sid,
        session_id: `${source}:${sid}`,
        short_id: shortId,
        title: (r.title || r.session_title || "").trim() || shortId,
        workspace_name: String(r.workspace_name || r.project_name || r.cwd || "").trim() || null,
        last_ts: 0,
        is_active: saWorking,
        pool: source,
        pools_used: [source],
        source,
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
    if(source==="codex" && r.api_equiv_usd==null) sa.unpriced=(sa.unpriced||0)+1;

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
        source,
        pool: source,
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
    if (source === "codex" && r.api_equiv_usd == null) ma.unpriced = (ma.unpriced || 0) + 1;
    ma.input_tokens += miss;
    ma.cache_read_tokens += hit;
    ma.output_tokens += comp;
    ma.total_tokens += miss + hit + comp;
    if (source === "codex" && r.reasoning_tokens != null) {
      // 推理是输出的子集，只做分类展示，不重复计入输出或总量。
      ma.reasoning_tokens = (ma.reasoning_tokens || 0) + r.reasoning_tokens;
      ma.reasoning_count = (ma.reasoning_count || 0) + 1;
    }
    ma.credits += cr;
    ma.equiv_usd += usd;
    ma.steps += steps;

    const hitDenR = miss + hit;
    turnDetails.push({
      ts,
      model_id: mid,
      pool: source,
      source,
      session_id: `${source}:${sid}`,
      session_short: shortId,
      turn: r.turn,
      ...(source === "codex" ? {
        effort: r.effort ?? null,
        speed: r.speed ?? null,
        reasoning_tokens: r.reasoning_tokens ?? null,
        unpriced: r.api_equiv_usd == null,
      } : {}),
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
    const topModel = source==="codex" ? breakdown.find(m=>!isCodexReview(m.model_id)) : breakdown[0];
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
      pool: source,
      pools_used: [source],
      source,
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
      unpriced: sa.unpriced || 0,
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

  if (
    source === "wb"
    && Number(s.done_until || 0) > (Date.now() / 1000)
    && activeSidSet.size === 0
    && Number(s.working_sessions || 0) === 0
  ) {
    const latestDone = sessions.find((item) => !item.is_active && !item.interrupted);
    if (latestDone) {
      latestDone.work_state = "just_done";
      latestDone.action_label = "已完成";
    }
  }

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
    cycle_aligned: cycleStart != null,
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
    restoreAllTab();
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
    cutoff = wbWindowCutoff("month");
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
  if (pool === "codex") return adaptCodexSlice(winKey, granKey);
  let ag = agData || {};
  if (pool === "all" && codexSource() && latestCodexLocal) {
    const cx = adaptCodexSlice(winKey, ag.granularity || granKey);
    ag = mergeUsageSlices(ag, cx, winKey, cx.granularity);
  }
  // Web text estimates belong in the model list. The KPI shows them separately.
  if (pool === "all" && Number(latestGemSync?.total_turns || 0) > 0) {
    const web = adaptGeminiSlice(latestGemSync, winKey, granKey);
    ag = {...ag, models: [...(ag.models || []), ...web.models]};
  }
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
  return mergeUsageSlices(ag, wb, winKey, resolvedGran);
}

function mergeUsageSlices(base, extra, winKey, resolvedGran) {

  const input = Number(base.input_tokens || 0) + extra.input_tokens;
  const cache = Number(base.cache_read_tokens || 0) + extra.cache_read_tokens;
  const output = Number(base.output_tokens || 0) + extra.output_tokens;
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
    b.unpriced = (b.unpriced || 0) + Number(src.unpriced || 0);
    b.wb_credits += Number(src.wb_credits || 0);
  };
  (Array.isArray(base.series) ? base.series : []).forEach(addBucket);
  extra.series.forEach(addBucket);

  const series = [...bucketMap.values()]
    .sort((a, b) => isDayOrMonth
      ? String(a.full_label || "").localeCompare(String(b.full_label || ""))
      : (a.ts - b.ts))
    .map((b) => {
      const den = b.input_tokens + b.cache_read_tokens;
      return { ...b, cache_hit_pct: den > 0 ? (b.cache_read_tokens / den) * 100 : 0 };
    });

  const sessions = [
    ...(Array.isArray(base.sessions) ? base.sessions : []),
    ...extra.sessions,
  ].sort((a, b) => {
    const aBusy = isBusyWorkState(a.work_state) || (!a.work_state && a.is_active) ? 1 : 0;
    const bBusy = isBusyWorkState(b.work_state) || (!b.work_state && b.is_active) ? 1 : 0;
    if (aBusy !== bBusy) return bBusy - aBusy;
    return Number(b.last_ts || 0) - Number(a.last_ts || 0);
  });

  const modelTotal = (m) => Number(m.total_tokens || (Number(m.input_tokens || 0) + Number(m.cache_read_tokens || 0) + Number(m.output_tokens || 0)));
  const models = [
    ...(Array.isArray(base.models) ? base.models : []),
    ...extra.models,
  ].sort((a, b) => (Number(b.equiv_usd || 0) - Number(a.equiv_usd || 0)) || (modelTotal(b) - modelTotal(a)));

  const turnDetails = [
    ...(Array.isArray(base.turn_details) ? base.turn_details : []),
    ...extra.turn_details,
  ].sort((a, b) => Number(b.ts || 0) - Number(a.ts || 0));

  return {
    ...base,
    pool: "all",
    window: base.window || winKey,
    granularity: resolvedGran,
    cycle_aligned: false,
    has_data: Boolean(base.has_data) || extra.has_data,
    input_tokens: input,
    cache_read_tokens: cache,
    output_tokens: output,
    total_tokens: total,
    cache_hit_pct: hitDen > 0 ? (cache / hitDen) * 100 : 0,
    cache_drop_count: Number(base.cache_drop_count || 0) + extra.cache_drop_count,
    turns: Number(base.turns || 0) + extra.turns,
    active_secs: Number(base.active_secs || 0) + Number(extra.active_secs || 0),
    equiv_usd: Number(base.equiv_usd || 0) + extra.equiv_usd,
    pool_badges: { ...base.pool_badges, ...extra.pool_badges },
    wb_credits: Number(base.wb_credits || 0) + extra.wb_credits,
    task_count: Number(base.task_count || 0) + extra.task_count,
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
    restoreAllTab();
    document.querySelectorAll("#poolTabs .seg-btn").forEach((b) => b.classList.toggle("active", b.dataset.pool === "all"));
    syncWinTabsState();
    refreshInsights();
    return;
  }
  if (!skipRefresh && prev !== wbTabEnabled && activePool === "all" && latestUnified) {
    scheduleRefreshInsights(50);
  }
}
