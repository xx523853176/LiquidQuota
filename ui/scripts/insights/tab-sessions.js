/* ==================== Tab 1: 任务关系流（AG + WB 统一三栏框架） ==================== */
const sourceMarks = {
  codex:["CODEX", window.LQCommon?.providerLabel?.("codex", "Codex") || "Codex", "--c-codex"],
  gem:["GEM", window.LQCommon?.providerLabel?.("gem", "Gemini Web") || "Gemini Web", "--c-gem-web"],
  ag_gem:["AGY", "Antigravity · Gemini", "--c-gem"],
  ag_cg:["AGY", "Antigravity · Claude", "--c-cg"],
  wb:["WB", window.LQCommon?.providerLabel?.("wb", "WorkBuddy") || "WorkBuddy", "--c-wb"]
};
function sourceBadge(s) {
  if (activePool!=="all") return "";
  const meta = sourceMarks[s.pool] || sourceMarks[s.source] || ["AGY","Antigravity","--c-gem"];
  return '<span class="src-badge" title="'+meta[1]+'" style="--source-ink:var('+meta[2]+')">'+meta[0]+'</span>';
}

function renderFlowTab(d) {
  stopFlowFiberAnim();
  saveMountedScrollPositions();

  const sessions = Array.isArray(d?.sessions) ? d.sessions : [];
  if (sessions.length === 0) {
    const reason = activePool === "codex"
      ? latestCodexLocal?.error || (!latestCodexLocal ? "正在读取本机 Codex 会话…" : "所选时段没有本机 Codex 调用记录。可切换时间范围或查看额度预估。")
      : "该范围暂无本地会话流记录";
    document.getElementById("bottomBody").innerHTML = `<div class="empty-box">${esc(reason)}</div>`;
    return;
  }

  if (!sessions.some((s) => s.session_id === selectedSessionId)) {
    selectedSessionId = sessions[0].session_id;
  }
  if (focusedSessionId && !sessions.some((s) => s.session_id === focusedSessionId)) {
    focusedSessionId = "";
    selectedInstanceId = "";
  }
  const activeFilter = activePool !== "all" ? activePool : flowPoolHighlight;
  const focusedTask = focusedSessionId ? sessions.find((s) => s.session_id === focusedSessionId) : null;

  let spotlightPools = null;
  if (focusedTask) {
    if (selectedInstanceId && Array.isArray(focusedTask.instances)) {
      const hitInst = focusedTask.instances.find((i) => i.session_id === selectedInstanceId);
      spotlightPools = hitInst?.pool ? [hitInst.pool] : getTaskPools(focusedTask);
    } else {
      spotlightPools = getTaskPools(focusedTask);
    }
  }

  const poolBadges = d?.pool_badges || {};
  const bySourceLive = latestWorkSummary?.by_source || {};
  const hasWbPool = activePool === "wb" || (activePool === "all" && (wbTabEnabled || sessions.some((s) => s.pool === "wb")));
  const poolDefs = [];
  if (activePool === "gem") {
    poolDefs.push({ id: "gem", name: "Gemini 云端 (估算)", col: "var(--c-gem-web)" });
  } else {
    if (activePool !== "wb" && activePool !== "codex") {
      poolDefs.push(
        { id: "ag_gem", name: "AGY·Gemini", col: "var(--c-gem)" },
        { id: "ag_cg", name: "AGY·Claude", col: "var(--c-cg)" },
      );
    }
    if (activePool === "codex" || (activePool === "all" && poolBadges.codex && sessions.some(s => s.pool === "codex"))) {
      poolDefs.push({ id: "codex", name: "Codex", col: "var(--c-codex)" });
    }
    if (hasWbPool) {
      poolDefs.push({ id: "wb", name: "WorkBuddy 积分池", col: "var(--c-wb)" });
    }
  }

  const poolHtml = poolDefs.map((p) => {
    const pTasks = sessions.filter((s) => getTaskPools(s).includes(p.id));
    const isSpot = spotlightPools ? spotlightPools.includes(p.id) : false;
    const isDim = spotlightPools
      ? !isSpot
      : ((activePool !== "all" && activePool !== p.id) || (activeFilter !== "all" && activeFilter !== p.id));
    const isAct = spotlightPools ? isSpot : (activeFilter === p.id);

    if (p.id === "gem") {
      const qm = getPoolQuotaMetrics("gem");
      const curStr = qm.cur !== null ? `${qm.cur.toFixed(1)}%` : "—";
      const wkStr = qm.wk !== null ? `${qm.wk.toFixed(1)}%` : "—";
      const curW = qm.cur !== null ? Math.max(0, Math.min(100, qm.cur)) : 0;
      const wkW = qm.wk !== null ? Math.max(0, Math.min(100, qm.wk)) : 0;
      const curTone = poolQuotaTone(qm.cur, qm.curExh, p.col);
      const wkTone = poolQuotaTone(qm.wk, qm.wkExh, p.col);
      const gLive = bySourceLive.gem;
      const gBadge = gLive
        ? `<div class="pc-live-row"><div class="pc-live-badges"><span class="pc-badge ${gLive.top_state === "running" ? "run" : ""}">${gLive.top_state === "running" ? "桌面端活跃" : "桌面端在线"}</span></div></div>`
        : "";
      return `
        <div class="pool-card active" id="poolCard_gem" data-pool-card="gem">
          <div class="pc-top">
            <span style="display:inline-flex;align-items:center;gap:5px;min-width:0;"><span class="source-logo" aria-hidden="true" style="color:${p.col}">${window.LQCommon.logoSvg(p.id)}</span>${p.name}</span>
            <span style="font-family:var(--mono-font);font-size:9.4px;color:var(--text-3);flex-shrink:0;">${fmtTok(d?.total_tokens || 0)}</span>
          </div>
          <div class="pc-quota-rows">
            <div class="pc-q-row" data-live-reset-pool="gem" data-live-reset-title="cur" title="5h 重置 ${esc(qm.curReset)}">
              <span class="pc-q-lbl">5h</span>
              <div class="pc-bar"><div class="pc-bar-fill" style="width:${curW}%;background:${curTone.bar}"></div></div>
              <span class="pc-q-pct" style="color:${curTone.txt}">${curStr}</span>
            </div>
            <div class="pc-q-row" data-live-reset-pool="gem" data-live-reset-title="wk" title="7d 重置 ${esc(qm.wkReset)}">
              <span class="pc-q-lbl">7d</span>
              <div class="pc-bar"><div class="pc-bar-fill" style="width:${wkW}%;background:${wkTone.bar}"></div></div>
              <span class="pc-q-pct" style="color:${wkTone.txt}">${wkStr}</span>
            </div>
          </div>
          <div class="pc-bot">
            <span>${pTasks.length} 会话</span>
            <span>估算口径</span>
          </div>
          ${gBadge}
        </div>
      `;
    }

    if (p.id === "wb") {
      const wbCredits = pTasks.reduce((sum, s) => sum + Number(s.credits || 0), 0);
      const wbPrompt = pTasks.reduce((sum, s) => sum + Number(s.input_tokens || 0) + Number(s.cache_read_tokens || 0), 0);
      const wbCache = pTasks.reduce((sum, s) => sum + Number(s.cache_read_tokens || 0), 0);
      const wbHitPct = wbPrompt > 0 ? (wbCache / wbPrompt) * 100 : 0;
      const bill = latestWbBilling;
      const billOk = Boolean(bill && bill.logged_in);
      const rem = billOk ? Number(bill.remaining || 0) : 0;
      const tot = billOk ? Number(bill.total || 0) : 0;
      const remPct = tot > 0 ? Math.max(0, Math.min(100, (rem / tot) * 100)) : 0;
      const expStr = billOk && bill.nearest_expire_at
        ? `${wbBillingDate(bill.nearest_expire_at)} ${bill.nearest_is_reset ? "刷新" : "到期"}`
        : "";
      const wbReqsCnt = pTasks.reduce((sum, s) => sum + Number(s.turns || 0), 0);
      const wbRunCnt = pTasks.filter((s) => (s.work_state || (s.is_active ? "running" : "idle")) === "running").length;
      const sortedPkgs = billOk ? sortWbPackagesByExpire(bill.packages) : [];
      const allPkgsTip = sortedPkgs.length > 0
        ? [
            `WorkBuddy 积分池 · 总余额 ${rem.toFixed(1)} / 总额 ${tot.toFixed(1)} 分`,
            ...sortedPkgs.map((pkg) => {
              const pTot = Number(pkg.total || 0);
              const pUsed = pkg.used != null ? Number(pkg.used) : Math.max(0, pTot - Number(pkg.remaining || 0));
              const pRem = pkg.remaining != null ? Number(pkg.remaining) : Math.max(0, pTot - pUsed);
              const pkgTs = pkg.reset_at || pkg.expire_at;
              const pkgVerb = pkg.reset_at ? "刷新" : "到期";
              const expTxt = pkgTs
                ? `${wbBillingDate(pkgTs)} ${pkgVerb}（${wbBillingDaysLeft(pkgTs, Boolean(pkg.reset_at))}）`
                : "长期有效";
              return `${pkg.name || "积分包"} · 已用 ${pUsed.toFixed(1)} / ${pTot.toFixed(1)}（余 ${pRem.toFixed(1)}）· ${expTxt}`;
            }),
          ].join("\n")
        : "";
      const renderWbBatchSlot = (pkg) => {
        const pTot = Number(pkg.total || 0);
        const pUsed = pkg.used != null ? Number(pkg.used) : Math.max(0, pTot - Number(pkg.remaining || 0));
        const usedPct = pTot > 0 ? Math.max(0, Math.min(100, (pUsed / pTot) * 100)) : 0;
        const barCol = usedPct >= 90 ? "var(--c-bar-crit)" : (usedPct >= 80 ? "var(--c-bar-warn)" : "var(--c-wb)");
        const pkgTs = pkg.reset_at || pkg.expire_at;
        const pkgVerb = pkg.reset_at ? "刷新" : "到期";
        const expShort = pkgTs ? `${wbBillingMd(pkgTs)} ${pkgVerb}` : "长期";
        const slotLbl = `${expShort} · ${pkg.name || "积分包"}`;
        const slotVal = `已用 ${fmtWbShort(pUsed)} / ${fmtWbShort(pTot)}`;
        return `
          <div class="pc-wb-slot">
            <div class="pc-wb-slot-top"><span class="pc-wb-slot-lbl">${esc(slotLbl)}</span><span class="pc-wb-slot-val">${esc(slotVal)}</span></div>
            <div class="pc-bar"><div class="pc-bar-fill" style="width:${usedPct}%;background:${barCol}"></div></div>
          </div>
        `;
      };
      let slotsHtml = "";
      let extraMoreHtml = "";
      if (billOk && sortedPkgs.length >= 2) {
        slotsHtml = renderWbBatchSlot(sortedPkgs[0]) + renderWbBatchSlot(sortedPkgs[1]);
        if (sortedPkgs.length > 2) {
          extraMoreHtml = `<div class="pc-wb-more" title="${esc(allPkgsTip)}">另有 ${sortedPkgs.length - 2} 个后续批次</div>`;
        }
      } else if (billOk && sortedPkgs.length === 1) {
        slotsHtml = `
          <div class="pc-wb-slot">
            <div class="pc-wb-slot-top"><span class="pc-wb-slot-lbl">总剩余</span><span class="pc-wb-slot-val">${fmtWbShort(rem)} / ${fmtWbShort(tot)}</span></div>
            <div class="pc-bar"><div class="pc-bar-fill" style="width:${remPct}%;background:#4cc9a7"></div></div>
          </div>
          ${renderWbBatchSlot(sortedPkgs[0])}
        `;
      } else if (billOk) {
        slotsHtml = `
          <div class="pc-q-row" title="余额 ${fmtWbCredits(rem)} / 总额 ${fmtWbCredits(tot)}${expStr ? ` · ${expStr}` : ""}">
            <span class="pc-q-lbl">余额</span>
            <div class="pc-bar"><div class="pc-bar-fill" style="width:${remPct}%;background:var(--c-wb)"></div></div>
            <span class="pc-q-pct">${fmtWbCredits(rem)}</span>
          </div>
          <div class="pc-q-row" title="缓存命中率 = 缓存命中 / (未命中 + 缓存命中)">
            <span class="pc-q-lbl">命中</span>
            <div class="pc-bar"><div class="pc-bar-fill" style="width:${Math.max(0, Math.min(100, wbHitPct))}%;background:#4cc9a7"></div></div>
            <span class="pc-q-pct">${wbHitPct.toFixed(1)}%</span>
          </div>
        `;
      } else {
        slotsHtml = `
          <div class="pc-q-row" title="本机累计消耗积分（登录后显示云端批次）">
            <span class="pc-q-lbl">本机</span>
            <div class="pc-bar"><div class="pc-bar-fill" style="width:${Math.min(100, wbHitPct)}%;background:var(--c-wb)"></div></div>
            <span class="pc-q-pct">${fmtWbCredits(wbCredits)}分</span>
          </div>
          <div class="pc-q-row" title="缓存命中率 = 缓存命中 / (未命中 + 缓存命中)">
            <span class="pc-q-lbl">命中</span>
            <div class="pc-bar"><div class="pc-bar-fill" style="width:${Math.max(0, Math.min(100, wbHitPct))}%;background:#4cc9a7"></div></div>
            <span class="pc-q-pct">${wbHitPct.toFixed(1)}%</span>
          </div>
        `;
      }
      const wbCompleted = wbRunCnt === 0 && Number(latestWbSummary?.done_until || 0) > (Date.now() / 1000);
      const wbLiveRowHtml = wbRunCnt > 0
        ? `<div class="pc-live-row"><div class="pc-live-badges"><span class="pc-badge run">${wbRunCnt} 运行</span></div></div>`
        : wbCompleted
          ? `<div class="pc-live-row"><div class="pc-live-badges"><span class="pc-badge run">✓ 已完成</span></div></div>`
          : "";
      return `
        <div class="pool-card ${isAct ? "active" : ""} ${isSpot ? "spotlight" : ""} ${isDim ? "dimmed" : ""}" id="poolCard_wb" data-pool-card="wb">
          <div class="pc-top">
            <span style="display:inline-flex;align-items:center;gap:5px;"><span class="source-logo" aria-hidden="true" style="color:var(--c-wb)">${window.LQCommon.logoSvg("wb")}</span>${p.name}</span>
            <span style="font-family:var(--mono-font);font-size:9.4px;color:var(--text-3);">${billOk ? `余 ${fmtWbShort(rem)} 分` : `${fmtWbCredits(wbCredits)} 分`}</span>
          </div>
          <div class="pc-quota-rows"${allPkgsTip ? ` title="${esc(allPkgsTip)}"` : ""}>${slotsHtml}</div>
          ${extraMoreHtml}
          <div class="pc-bot">
            <span>${pTasks.length} 主任务</span>
            <span>${esc(expStr || `${wbReqsCnt} 轮`)}</span>
          </div>
          ${wbLiveRowHtml}
        </div>
      `;
    }

    const b = poolBadges[p.id] || {};
    const pTok = Number(b.total_tokens || 0);
    const qm = getPoolQuotaMetrics(p.id);
    const curStr = qm.cur !== null ? `${qm.cur.toFixed(1)}%` : "—";
    const wkStr = qm.wk !== null ? `${qm.wk.toFixed(1)}%` : "—";
    const curW = qm.cur !== null ? Math.max(0, Math.min(100, qm.cur)) : 0;
    const wkW = qm.wk !== null ? Math.max(0, Math.min(100, qm.wk)) : 0;
    const curTone = poolQuotaTone(qm.cur, qm.curExh, p.col);
    const wkTone = poolQuotaTone(qm.wk, qm.wkExh, p.col);

    const sLive = bySourceLive[p.id];
    const runCnt = Number(sLive?.running_count ?? b.running_count ?? 0);
    const waitCnt = sLive ? Number(sLive.waiting_count || 0) : Number(b.attention_count || 0);
    const stallCnt = sLive ? Number(sLive.stalled_count || 0) : 0;
    const rateStr = (runCnt > 0 && Number(b.burn_rate_tpm || 0) > 0)
      ? fmtRateTpm(b.burn_rate_tpm)
      : "";
    const completed = !runCnt && !waitCnt && !stallCnt && (sLive ? sLive.top_state === "just_done" : b.just_done_count > 0);
    const liveRowHtml = (completed || runCnt > 0 || waitCnt > 0 || stallCnt > 0 || rateStr)
      ? `
        <div class="pc-live-row">
          <div class="pc-live-badges">
            ${completed ? '<span class="pc-badge run">✓ 已完成</span>' : ""}
            ${runCnt > 0 ? `<span class="pc-badge run">${runCnt} 运行</span>` : ""}
            ${waitCnt > 0 ? `<span class="pc-badge wait">${waitCnt} 等待</span>` : ""}
            ${stallCnt > 0 ? `<span class="pc-badge warn">${stallCnt} 卡顿</span>` : ""}
          </div>
          ${rateStr ? `<span class="pc-rate" title="近 5 分钟总 Token 吞吐（含缓存读取）">吞吐 ${rateStr}</span>` : ""}
        </div>
      `
      : "";

    const srcMeta = Array.isArray(latestSnap?.sources)
      ? latestSnap.sources.find((s) => s.id === p.id)
      : null;
    const isPoolStale = Boolean(srcMeta) && (
      srcMeta.status === "need_login"
      || (Boolean(srcMeta.stale) && (srcMeta.status === "cache" || Boolean(String(srcMeta.error || "").trim())))
    );
    const staleTip = p.id === "codex"
      ? "请在 Codex CLI 检查 ChatGPT 登录状态"
      : `${p.name} 登录已过期（当前显示旧缓存）。右键挂件 → 偏好设置 → 点击蓝色「登录 / 切换账号」重新登录即可恢复`;
    const staleBadgeHtml = isPoolStale
      ? `<span class="pool-stale-badge" title="${esc(staleTip)}">旧缓存 · 需重登</span>`
      : "";

    const soonestReset = window.LQCommon.pickSoonestResetWindow(qm, p.id);

    return `
      <div class="pool-card ${isAct ? "active" : ""} ${isSpot ? "spotlight" : ""} ${isDim ? "dimmed" : ""}" id="poolCard_${p.id}" data-pool-card="${p.id}">
        <div class="pc-top">
          <span style="display:inline-flex;align-items:center;gap:5px;min-width:0;"><span class="source-logo" aria-hidden="true" style="color:${p.col}">${window.LQCommon.logoSvg(p.id)}</span>${p.name}${staleBadgeHtml}</span>
          <span style="font-family:var(--mono-font);font-size:9.4px;color:var(--text-3);flex-shrink:0;">${fmtTok(pTok)}</span>
        </div>
        <div class="pc-quota-rows">
          <div class="pc-q-row" data-live-reset-pool="${p.id}" data-live-reset-title="cur" style="${p.id === "codex" && qm.cur == null ? "display:none" : ""}" title="5h 重置 ${esc(qm.curReset)}">
            <span class="pc-q-lbl">5h</span>
            <div class="pc-bar"><div class="pc-bar-fill" style="width:${curW}%;background:${curTone.bar}"></div></div>
            <span class="pc-q-pct" style="color:${curTone.txt}">${curStr}</span>
          </div>
          <div class="pc-q-row" data-live-reset-pool="${p.id}" data-live-reset-title="wk" style="${p.id === "codex" && qm.wk == null ? "display:none" : ""}" title="7d 重置 ${esc(qm.wkReset)}">
            <span class="pc-q-lbl">7d</span>
            <div class="pc-bar"><div class="pc-bar-fill" style="width:${wkW}%;background:${wkTone.bar}"></div></div>
            <span class="pc-q-pct" style="color:${wkTone.txt}">${wkStr}</span>
          </div>
        </div>
        <div class="pc-bot">
          <span>${pTasks.length} 主任务</span>
          <span data-live-reset-pool="${p.id}" data-live-reset-soonest="1">${esc(soonestReset.text)}</span>
        </div>
        ${liveRowHtml}
      </div>
    `;
  }).join("");

  const gemDesktopLive = ["gem","codex"].includes(activePool) ? null : bySourceLive.gem;
  const gemDesktopCardHtml = (gemDesktopLive && (gemDesktopLive.top_state === "running" || gemDesktopLive.top_state === "idle"))
    ? (() => {
        const isGemRun = gemDesktopLive.top_state === "running";
        const gemLabel = isGemRun ? "桌面端活跃" : "桌面端在线";
        return `
          <div class="pool-card" id="poolCard_gem_desktop" style="cursor:default;">
            <div class="pc-top">
              <span style="display:inline-flex;align-items:center;gap:5px;min-width:0;"><span class="source-logo" aria-hidden="true" style="color:var(--c-gem)">${window.LQCommon.logoSvg("gem")}</span>Gemini 桌面端</span>
              <span class="pc-badge ${isGemRun ? "run" : ""}" style="${isGemRun ? "" : "opacity:.78;"}">${isGemRun ? "活跃" : "在线"}</span>
            </div>
            <div class="pc-bot">
              <span>${esc(gemLabel)}</span>
            </div>
          </div>
        `;
      })()
    : "";

  // 跨工具按规范化项目文件夹归并（忽略大小写与末尾斜杠）
  const groups = [];
  const groupMap = new Map();
  sessions.forEach((s) => {
    const folder = normalizeProjectFolder(s.workspace_name);
    const key = folder ? folder.toLowerCase() : "__independent__";
    if (!groupMap.has(key)) {
      const grp = { key, ws: folder, items: [] };
      groupMap.set(key, grp);
      groups.push(grp);
    }
    groupMap.get(key).items.push(s);
  });

  const taskHtml = groups.map((grp) => {
    const grpKey = grp.key;
    const isCollapsed = collapsedGroups.has(grpKey);
    const hdrLabel = grp.ws ? `📁 ${esc(grp.ws)}` : "💬 独立会话";
    const activeCnt = grp.items.filter((s) => isBusyWorkState(s.work_state) || (!s.work_state && s.is_active)).length;
    const cntText = activeCnt > 0 ? `${grp.items.length} · ${activeCnt} 活跃` : `${grp.items.length}`;

    const cards = isCollapsed ? "" : grp.items.map((s) => {
      const isWb = s.source === "wb" || s.pool === "wb";
      const isFocused = s.session_id === focusedSessionId;
      const isSoftSel = !focusedSessionId && s.session_id === selectedSessionId;
      const pools = getTaskPools(s);
      const isMatch = activeFilter === "all" || pools.includes(activeFilter);
      const isDim = focusedSessionId ? !isFocused : !isMatch;
      const displayTitle = hideTitles ? `任务 ${s.short_id}` : s.title;
      const lvl = (s.thinking_level || "").trim();
      const hasLvlAlready = Boolean(lvl && (s.primary_display || "").toLowerCase().includes(lvl.toLowerCase()));
      const modelStr = (lvl && !hasLvlAlready) ? `${s.primary_display} · ${lvl}` : s.primary_display;
      const ctxLimit = Number(s.context_limit || 0);
      const ctxPct = Number(s.context_pct || 0).toFixed(1);

      const wState = s.work_state || (s.is_active ? "running" : "idle");
      const ledCls = stateLedClass(wState, s.is_active);
      const pillCls = statePillClass(wState);
      const isAttn =
        wState === "waiting_input"
        || wState === "waiting_approval"
        || wState === "net_retry"
        || wState === "error_retrying"
        || wState === "possibly_stalled"
        || wState === "stalled"
        || wState === "rate_limited";
      const showAction = wState !== "idle" && Boolean(s.action_label);
      const statePillHtml = showAction
        ? renderStatePillHtml(pillCls, wState, s.action_label, s.state_secs, isAttn && Number(s.state_secs || 0) >= 5)
        : "";
      const rateStr = (wState === "running" && Number(s.burn_rate_tpm || 0) > 0)
        ? fmtRateTpm(s.burn_rate_tpm)
        : "";
      const errStreak = Number(s.error_streak || 0);
      const hasDrop = Boolean(s.recent_cache_drop);
      const wbThoughtLvl = isWb ? String(s.thought_level || "").trim() : "";
      const isInterrupted = (isWb || s.pool === "codex") && !isBusyWorkState(wState) && Boolean(s.interrupted);
      const ctxLimitHint = (lim) => Number(lim || 0) === 512000
        ? "按 512K 窗口估算：Antigravity 客户端内实际可用窗口通常为 512K，本地日志未记录官方实时上限，百分比仅作参考（接近 80% 建议 /compact 压缩）"
        : "按模型经验窗口估算，百分比仅作参考";
      const compactCount = Number(s.compact_count || 0);
      const compactPillHtml = compactCount > 0
        ? `<span class="tk-anom-pill" title="该会话已执行全量上下文压缩 ${compactCount} 次（统计 /compact 等 CHECKPOINT 事件，不含客户端后台局部裁剪）">已压缩 ${compactCount} 次</span>`
        : "";
      const showFlags = showAction || Boolean(rateStr) || errStreak >= 3 || hasDrop || Boolean(wbThoughtLvl) || isInterrupted;

      const flagsHtml = showFlags
        ? `
          <div class="tk-flags">
            ${statePillHtml}
            ${isInterrupted ? `<span class="tk-anom-pill err" title="该会话在上一轮生成时已中断">⏹ 已中断</span>` : ""}
            ${wbThoughtLvl ? `<span class="tk-thought-pill" title="思考深度: ${esc(wbThoughtLvl)}">思考 · ${esc(wbThoughtLvl)}</span>` : ""}
            ${errStreak >= 3 ? `<span class="tk-anom-pill err">⚠ 连错 ${errStreak}</span>` : ""}
            ${hasDrop ? `<span class="tk-anom-pill drop">⚡ 缓存断裂</span>` : ""}
            ${rateStr ? `<span class="tk-rate-pill" title="近 5 分钟总 Token 吞吐（含缓存读取）">吞吐 ${rateStr}</span>` : ""}
          </div>
        `
        : "";

      const srcBadgeHtml = sourceBadge(s);
      const ledOrDotHtml = `<span class="status-led ${ledCls}" title="${esc(s.action_label || (s.is_active ? "活跃中" : "已静默"))}"></span>`;
      const subParts = [`${Number(s.turns || 0)} ${s.pool === "codex" ? "次调用" : "轮"}`];
      const totalSubs = Number(s.subagent_count || 0);
      const activeSubs = Number(s.active_subagent_count || 0);
      if (totalSubs > 0) {
        if (activeSubs > 0) {
          subParts.push(activeSubs === totalSubs ? `${activeSubs} 活跃子代理` : `${activeSubs}/${totalSubs} 子代理`);
        } else {
          subParts.push(`${totalSubs} 子代理`);
        }
      }
      subParts.push(fmtTok(s.total_tokens || 0));
      const costVal = Number(s.equiv_usd || 0);
      const isGemSess = s.source === "gem" || s.pool === "gem";
      if (isWb) {
        subParts.push(`${fmtWbCredits(s.credits || 0)} 积分`);
      } else if (!isGemSess && costVal > 0) {
        subParts.push(formatMoney(costVal, { pool: s.pool }));
      }
      const subPillHtml = subParts.join(" · ");
      const subPillTip = (!isWb && !isGemSess && costVal > 0)
        ? ` title="按 API 单价折算，缺价调用未计入"`
        : "";
      const bottomLineHtml = ctxLimit <= 0
        ? `
          <div class="tk-ctx" style="justify-content:space-between;">
            <span class="tk-ctx-txt">未命中 ${fmtTok(s.input_tokens)} · 缓存命中 ${fmtTok(s.cache_read_tokens)} · 输出 ${fmtTok(s.output_tokens)}</span>
            <span class="tk-ctx-txt">命中 ${Number(s.cache_hit_pct || 0).toFixed(1)}%</span>
          </div>
        `
        : `
          <div class="tk-ctx" title="${esc(ctxLimitHint(ctxLimit))}" style="cursor:help;">
            ${renderCtxBarHtml("tk-ctx-bar", "tk-ctx-fill", ctxPct, wState === "running")}
            <span class="tk-ctx-txt">${ctxPct}% · ${fmtTok(s.context_tokens)}/${fmtTok(ctxLimit)}</span>
          </div>
        `;

      return `
        <div class="task-card ${isFocused ? "selected" : (isSoftSel ? "soft-selected" : "")} ${isDim ? "dimmed" : ""}" data-sess-id="${esc(s.session_id)}" data-pool="${esc(s.pool)}" data-active="${wState === "running" ? "1" : "0"}" data-work-state="${esc(wState)}">
          <div class="tk-row1">
            <div class="tk-title-wrap">
              ${ledOrDotHtml}
              ${srcBadgeHtml}
              <span class="tk-title" title="${hideTitles ? "" : esc(s.title)}">${esc(displayTitle)}</span>
              ${!isWb && s.short_id ? `<span class="tk-sid">${esc(s.short_id)}</span>` : ""}
            </div>
            <span class="tk-time-id">${isWb ? esc(fmtWbClock(s.last_ts)) : fmtTsTime(s.last_ts)}</span>
          </div>
          <div class="tk-row2">
            <span style="display:inline-flex;align-items:center;gap:5px;min-width:0;overflow:hidden;"><span class="tk-model">${esc(modelStr)}</span>${compactPillHtml}</span>
            <span class="tk-sub-pill"${subPillTip}>${subPillHtml}</span>
          </div>
          ${flagsHtml}
          ${bottomLineHtml}
        </div>
      `;
    }).join("");

    return `
      <div class="task-group-hdr ${isCollapsed ? "collapsed" : ""}" data-group-key="${esc(grpKey)}">
        <span class="tg-left">
          <svg class="tg-chevron" width="10" height="10" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M3 4.5L6 7.5L9 4.5"/></svg>
          <span>${hdrLabel}</span>
        </span>
        <span class="tg-cnt ${activeCnt > 0 ? "has-active" : ""}">${cntText}</span>
      </div>
      ${cards}
    `;
  }).join("");

  const detailTargetId = focusedSessionId || selectedSessionId;
  const sel = sessions.find((s) => s.session_id === detailTargetId) || sessions[0];
  const selIsWb = sel.source === "wb" || sel.pool === "wb";
  const selTitle = hideTitles ? `任务 ${sel.short_id}` : sel.title;
  const instances = (Array.isArray(sel.instances) && sel.instances.length > 0)
    ? sel.instances
    : [{
        kind: "main",
        label: "主对话",
        session_id: sel.session_id,
        short_id: sel.short_id,
        pool: sel.pool,
        is_active: sel.is_active,
        work_state: sel.work_state,
        action_label: sel.action_label,
        state_secs: sel.state_secs,
        last_output_tps: sel.last_output_tps,
        burn_rate_tpm: sel.burn_rate_tpm,
        error_streak: sel.error_streak,
        recent_cache_drop: sel.recent_cache_drop,
        turns: sel.turns,
        total_tokens: sel.total_tokens,
        cache_hit_pct: sel.cache_hit_pct,
        last_turn_hit_pct: sel.last_turn_hit_pct,
        context_tokens: sel.context_tokens,
        context_limit: sel.context_limit,
        context_pct: sel.context_pct,
        compact_count: sel.compact_count || 0,
        thought_level: sel.thought_level || "",
        interrupted: Boolean(sel.interrupted),
        credits: sel.credits,
        models: Array.isArray(sel.breakdown) ? sel.breakdown : [],
      }];

  if (selectedInstanceId && !instances.some((i) => i.session_id === selectedInstanceId)) {
    selectedInstanceId = "";
  }

  const nodesHtml = instances.map((inst) => {
    const instLabel = (hideTitles && inst.kind === "subagent") ? "子代理" : inst.label;
    const isSub = inst.kind === "subagent";
    const instPool = inst.pool || sel.pool;
    const instIsWb = instPool === "wb";
    const iState = inst.work_state || (inst.is_active ? "running" : "idle");
    const iRunning = iState === "running";
    const iLedCls = stateLedClass(iState, inst.is_active);
    const iPillCls = statePillClass(iState);
    const isInstSel = Boolean(selectedInstanceId && inst.session_id === selectedInstanceId);
    const isInstDim = Boolean(selectedInstanceId && !isInstSel);

    const showInstAct = iState !== "idle" && Boolean(inst.action_label);
    const instDetail = (!hideTitles && iState !== "idle") ? String(inst.action_detail || "").trim() : "";
    const instPillHtml = showInstAct
      ? renderStatePillHtml(`inst-state-pill ${iPillCls}`, iState, inst.action_label, inst.state_secs, iState !== "just_done" && iState !== "aborted" && Number(inst.state_secs || 0) > 0)
      : "";
    const instDetailHtml = instDetail
      ? `<span class="inst-sid" title="${esc(instDetail)}" style="max-width:140px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">${esc(instDetail)}</span>`
      : "";
    const tps = Number(inst.last_output_tps || 0);
    const tpsFormatted = tps > 0 ? `输出 ${tps >= 10 ? Math.round(tps) : tps.toFixed(1)} tok/s` : "";
    const tpsStr = iRunning ? tpsFormatted : "";
    const cardTip = [
      (iState === "just_done" && tpsFormatted) ? `${instLabel} · 最近${tpsFormatted}` : instLabel,
      instDetail,
    ].filter(Boolean).join(" · ");
    const iErr = Number(inst.error_streak || 0);
    const iDrop = Boolean(inst.recent_cache_drop);
    const iThoughtLvl = instIsWb ? String(inst.thought_level || "").trim() : "";
    const iInterrupted = (instIsWb || instPool === "codex") && !isBusyWorkState(iState) && Boolean(inst.interrupted);
    const showLiveRow = showInstAct || Boolean(instDetailHtml) || Boolean(tpsStr) || iErr >= 2 || iDrop || Boolean(iThoughtLvl) || iInterrupted;
    const instLiveHtml = showLiveRow
      ? `
        <div class="inst-live-row">
          ${instPillHtml}
          ${instDetailHtml}
          ${iInterrupted ? `<span class="tk-anom-pill err" title="该会话在上一轮生成时已中断">⏹ 已中断</span>` : ""}
          ${iThoughtLvl ? `<span class="tk-thought-pill" title="思考深度: ${esc(iThoughtLvl)}">思考 · ${esc(iThoughtLvl)}</span>` : ""}
          ${iErr >= 2 ? `<span class="tk-anom-pill err">⚠ 连错 ${iErr}</span>` : ""}
          ${iDrop ? `<span class="tk-anom-pill drop">⚡ 掉缓存</span>` : ""}
          ${tpsStr ? `<span class="inst-tps" title="最近一轮模型纯输出速度（仅 Output Tokens）">${tpsStr}</span>` : ""}
        </div>
      `
      : "";

    const mRows = (Array.isArray(inst.models) ? inst.models : []).map((m) => `
      <div class="inst-m-row">
        <div class="inst-m-top">
          <span class="inst-m-name" title="${esc(m.model_id)}">${instPool==="codex" && isCodexReview(m.model_id)?"自动审批 · 系统":esc(m.display_name)}</span>
          <span class="inst-m-mono">${m.turns}${instPool === "codex" ? "次" : "轮"} · ${fmtTok(m.total_tokens)} · ${Number(m.cache_hit_pct || 0).toFixed(1)}%${Number(m.credits || 0) > 0 ? ` · ${fmtWbCredits(m.credits)}分` : ""}</span>
        </div>
        <div class="inst-m-split">
          <span>未命中 ${fmtTok(m.input_tokens)}</span>
          <span>缓存命中 ${fmtTok(m.cache_read_tokens)}</span>
          <span>输出 ${fmtTok(m.output_tokens)}</span>
        </div>
      </div>
    `).join("");

    const instAvgHit = Number(inst.cache_hit_pct || 0);
    const hasLastTurnHit = inst.last_turn_hit_pct !== null && inst.last_turn_hit_pct !== undefined && Number(inst.turns || 0) >= 2;
    const lastHitVal = hasLastTurnHit ? Number(inst.last_turn_hit_pct) : 0;
    const isLastHitDrop = hasLastTurnHit && (instAvgHit - lastHitVal) > 25;
    const lastHitHtml = hasLastTurnHit
      ? ` · <span class="inst-last-hit ${isLastHitDrop ? "drop" : ""}">末轮 ${lastHitVal.toFixed(1)}%</span>`
      : "";

    const iCtxLimit = Number(inst.context_limit || 0);
    const iCtxTok = Number(inst.context_tokens || 0);
    const iCtxPct = Number(inst.context_pct || 0).toFixed(1);
    const iCtxTip = iCtxLimit === 512000
      ? "按 512K 窗口估算：Antigravity 客户端内实际可用窗口通常为 512K，本地日志未记录官方实时上限，百分比仅作参考（接近 80% 建议 /compact 压缩）"
      : "按模型经验窗口估算，百分比仅作参考";
    const instCompactCount = Number(inst.compact_count || 0);
    const instCompactHtml = instCompactCount > 0
      ? `<span class="tk-anom-pill" title="该实例已执行全量上下文压缩 ${instCompactCount} 次（统计 /compact 等 CHECKPOINT 事件，不含客户端后台局部裁剪）">已压缩 ${instCompactCount} 次</span>`
      : "";
    const instCtxHtml = iCtxLimit > 0
      ? `
        <div class="inst-ctx" title="${esc(iCtxTip)}" style="cursor:help;">
          ${renderCtxBarHtml("inst-ctx-bar", "inst-ctx-fill", iCtxPct, iRunning)}
          <span class="inst-ctx-txt">${iCtxPct}% · ${fmtTok(iCtxTok)}/${fmtTok(iCtxLimit)}</span>
        </div>
      `
      : "";

    const instLedHtml = `<span class="status-led ${iLedCls}" title="${esc(inst.action_label || (inst.is_active ? "活跃中" : "已静默"))}"></span>`;
    const instAgentType = String(inst.agent_type || "").trim();
    const instTagText = instIsWb
      ? "模型拆解"
      : (isSub ? (instAgentType ? `子代理 · ${instAgentType}` : "子代理") : "主对话");
    const instCostVal = Number(inst.equiv_usd || 0);
    const isInstGem = instPool === "gem" || inst.source === "gem";
    const instRightVal = instIsWb && Number(inst.credits || 0) > 0
      ? `${fmtWbCredits(inst.credits)} 积分`
      : ((!isInstGem && instCostVal > 0)
          ? `${fmtTok(inst.total_tokens)} · ${formatMoney(instCostVal, { pool: instPool || sel.pool })}`
          : fmtTok(inst.total_tokens));
    const instRightTip = (!instIsWb && !isInstGem && instCostVal > 0)
      ? ` title="按官方 API 单价折算的等效价值（未命中 / 缓存命中 / 输出分别计价）"`
      : "";

    return `
      <div class="inst-card ${isInstSel ? "selected" : ""} ${isInstDim ? "dimmed" : ""}" data-inst-id="${esc(inst.session_id)}" data-pool="${esc(instPool)}" data-active="${iRunning ? "1" : "0"}" data-work-state="${esc(iState)}" title="${esc(cardTip)}">
        <div class="inst-head">
          <div class="inst-title-wrap">
            ${instLedHtml}
            <span class="inst-lbl" title="${esc(instLabel)}">${esc(instLabel)}</span>
            <span class="inst-sid">${esc(inst.short_id)}</span>
          </div>
          <span style="display:inline-flex;align-items:center;gap:5px;flex-shrink:0;">${instCompactHtml}<span class="dc-tag ${isSub ? "sub" : ""}">${instTagText}</span></span>
        </div>
        ${instLiveHtml}
        <div class="inst-sum">
          <span>${inst.turns} ${instPool === "codex" ? "次调用" : "轮"} · 命中 ${instAvgHit.toFixed(2)}%${lastHitHtml}</span>
          <span${instRightTip}>${instRightVal}</span>
        </div>
        ${instCtxHtml}
        <div class="inst-models">${mRows}</div>
      </div>
    `;
  }).join("");

  const selWs = normalizeProjectFolder(sel.workspace_name);
  const wsBadge = selWs ? ` · 📁 ${esc(selWs)}` : "";
  const selMeta = selIsWb
    ? `${esc(sel.short_id)}${wsBadge} · ${sel.turns} 轮 · ${fmtWbCredits(sel.credits)} 积分 · 命中 ${Number(sel.cache_hit_pct || 0).toFixed(2)}%`
    : `${esc(sel.short_id)}${wsBadge} · 总 ${fmtTok(sel.total_tokens)} · 命中 ${Number(sel.cache_hit_pct || 0).toFixed(2)}%`;

  document.getElementById("bottomBody").innerHTML = `
    <div class="flow-stage" id="flowStage">
      <svg class="flow-wires" id="flowWires"></svg>
      <div class="flow-col pool-scroll scroll-y">
        <div class="flow-col-hdr">工作池</div>
        ${poolHtml}
        ${gemDesktopCardHtml}
      </div>
      <div class="flow-col">
        <div class="flow-col-hdr">主任务会话 (${sessions.length})</div>
        <div class="task-scroll scroll-y" id="taskScroll">${taskHtml}</div>
      </div>
      <div class="flow-col">
        <div class="flow-col-hdr">主任务实例与模型拆解</div>
        <div class="detail-card" id="flowDetailCard">
          <div class="dc-head">
            <div class="dc-title">${sourceBadge(sel)}${esc(selTitle)}</div>
            <div class="dc-meta">${selMeta}</div>
          </div>
          <div class="dc-nodes scroll-y" id="dcNodes">${nodesHtml}</div>
        </div>
      </div>
    </div>
  `;

  const taskScrollEl = document.getElementById("taskScroll");
  const dcNodesEl = document.getElementById("dcNodes");
  restoreTabScroll("flow");

  document.querySelectorAll("[data-group-key]").forEach((el) => {
    el.addEventListener("click", (e) => {
      e.stopPropagation();
      const key = el.dataset.groupKey;
      if (collapsedGroups.has(key)) collapsedGroups.delete(key);
      else collapsedGroups.add(key);
      renderFlowTab(d);
    });
  });

  document.querySelectorAll("[data-pool-card]").forEach((el) => {
    el.addEventListener("click", (e) => {
      e.stopPropagation();
      if (activePool !== "all") return;
      const pid = el.dataset.poolCard;
      focusedSessionId = "";
      selectedInstanceId = "";
      flowPoolHighlight = (flowPoolHighlight === pid) ? "all" : pid;
      renderFlowTab(d);
    });
  });

  document.querySelectorAll("[data-sess-id]").forEach((el) => {
    el.addEventListener("click", (e) => {
      e.stopPropagation();
      const sid = el.dataset.sessId;
      if (focusedSessionId === sid) {
        focusedSessionId = "";
        selectedInstanceId = "";
      } else {
        focusedSessionId = sid;
        selectedSessionId = sid;
        selectedInstanceId = "";
      }
      renderFlowTab(d);
    });
  });

  document.querySelectorAll("[data-inst-id]").forEach((el) => {
    el.addEventListener("click", (e) => {
      e.stopPropagation();
      const iid = el.dataset.instId;
      if (selectedInstanceId === iid) {
        selectedInstanceId = "";
      } else {
        selectedInstanceId = iid;
        focusedSessionId = sel.session_id;
        selectedSessionId = sel.session_id;
      }
      renderFlowTab(d);
    });
  });

  document.getElementById("flowStage")?.addEventListener("click", (e) => {
    if (e.target.closest(".pool-card, .task-card, .inst-card, .task-group-hdr")) return;
    if (focusedSessionId || selectedInstanceId) {
      focusedSessionId = "";
      selectedInstanceId = "";
      renderFlowTab(d);
    }
  });

  document.querySelector(".pool-scroll")?.addEventListener("scroll", () => requestAnimationFrame(drawFlowWires));
  taskScrollEl?.addEventListener("scroll", () => {
    requestAnimationFrame(drawFlowWires);
  });
  dcNodesEl?.addEventListener("scroll", () => {
    requestAnimationFrame(drawFlowWires);
  });

  requestAnimationFrame(drawFlowWires);
}

function wireModeForState(wState, fallbackActive) {
  const s = wState || (fallbackActive ? "running" : "idle");
  if (s === "running") return "run";
  if (s === "waiting_approval" || s === "waiting_input") return "wait";
  if (s === "possibly_stalled" || s === "net_retry" || s === "error_retrying") return "creep";
  if (s === "stalled" || s === "rate_limited") return "stall";
  return "none";
}

function wireColorForPool(pid) {
  if (pid === "ag_cg") return "var(--c-cg)";
  if (pid === "codex") return "var(--c-codex)";
  if (pid === "wb") return "var(--c-wb)";
  return "var(--c-gem)";
}

function drawFlowWires() {
  stopFlowFiberAnim();
  const stage = document.getElementById("flowStage");
  const svg = document.getElementById("flowWires");
  const taskScroll = document.getElementById("taskScroll");
  const dcNodesEl = document.getElementById("dcNodes");
  if (!stage || !svg) return;

  const sRect = stage.getBoundingClientRect();
  if (sRect.width <= 0 || sRect.height <= 0) return;
  svg.setAttribute("viewBox", `0 0 ${sRect.width.toFixed(1)} ${sRect.height.toFixed(1)}`);

  const isLight = document.body.classList.contains("native-light") || document.body.classList.contains("lg-light");
  const runHex = isLight ? "#16A34A" : "#34D399";
  const amberHex = isLight ? "#D97706" : "#FBBF24";
  const coralHex = isLight ? "#E11D48" : "#FF6B7A";
  const activeFilter = activePool !== "all" ? activePool : flowPoolHighlight;
  const scrollRect = taskScroll?.getBoundingClientRect() || sRect;
  const taskEls = Array.from(stage.querySelectorAll("[data-sess-id]"));
  const detailEl = document.getElementById("flowDetailCard");

  const sessions = Array.isArray(latestUnified?.sessions)
    ? latestUnified.sessions
    : (Array.isArray(latestInsights?.sessions) ? latestInsights.sessions : []);
  const sessionsById = new Map(sessions.map((s) => [s.session_id, s]));
  const focusedTask = focusedSessionId ? sessionsById.get(focusedSessionId) : null;
  let spotlightPools = null;
  if (focusedTask) {
    if (selectedInstanceId && Array.isArray(focusedTask.instances)) {
      const hitInst = focusedTask.instances.find((i) => i.session_id === selectedInstanceId);
      spotlightPools = hitInst?.pool ? [hitInst.pool] : getTaskPools(focusedTask);
    } else {
      spotlightPools = getTaskPools(focusedTask);
    }
  }

  let leftMinX = sRect.width, leftMaxX = 0;
  let rightMinX = sRect.width, rightMaxX = 0;
  let hasActiveLeft = false;
  let hasActiveRight = false;
  let basePaths = "";
  let fiberPaths = "";
  let stateAnimPaths = "";

  const pushTieredWireAnim = (side, dStr, x1, y1, x2, y2, mode, isPrimary) => {
    if (mode === "run") {
      if (side === "L") {
        hasActiveLeft = true;
        leftMinX = Math.min(leftMinX, x1);
        leftMaxX = Math.max(leftMaxX, x2);
      } else {
        hasActiveRight = true;
        rightMinX = Math.min(rightMinX, x1);
        rightMaxX = Math.max(rightMaxX, x2);
      }
      fiberPaths += `<path class="flow-fiber-glow" d="${dStr}" fill="none" stroke="url(#flowGlow${side}_run)" stroke-width="${isPrimary ? "4.4" : "3.4"}" stroke-linecap="round" filter="url(#flowFiberBlur)"/>`;
      fiberPaths += `<path class="flow-fiber-core" d="${dStr}" fill="none" stroke="url(#flowCore${side}_run)" stroke-width="${isPrimary ? "1.35" : "1.1"}" stroke-linecap="round"/>`;
    } else if (mode === "wait") {
      const mx = ((x1 + x2) * 0.5).toFixed(1);
      const my = ((y1 + y2) * 0.5).toFixed(1);
      stateAnimPaths += `<circle class="flow-wait-glow" cx="${mx}" cy="${my}" r="4.0" fill="${amberHex}" opacity="0.72" filter="url(#flowFiberBlur)"/>`;
      stateAnimPaths += `<circle class="flow-wait-core" cx="${mx}" cy="${my}" r="2.2" fill="#FEF3C7" stroke="${amberHex}" stroke-width="1.15" opacity="0.95"/>`;
    } else if (mode === "creep") {
      stateAnimPaths += `<path class="flow-creep-wire" d="${dStr}" fill="none" stroke="${amberHex}" stroke-width="${isPrimary ? "1.8" : "1.4"}" stroke-dasharray="6 9" stroke-linecap="round" opacity="0.74"/>`;
    } else if (mode === "stall") {
      stateAnimPaths += `<path class="flow-stalled-wire" d="${dStr}" fill="none" stroke="${coralHex}" stroke-width="${isPrimary ? "1.75" : "1.35"}" stroke-linecap="round" opacity="0.45"/>`;
    }
  };

  // 左 <- 中（支持 AG + WB 统一池到会话多连线）
  taskEls.forEach((tEl) => {
    const tr = tEl.getBoundingClientRect();
    const cy = tr.top + tr.height / 2;
    if (cy < scrollRect.top - 4 || cy > scrollRect.bottom + 4) return;

    const sid = tEl.dataset.sessId;
    const taskObj = sessionsById.get(sid);
    const primaryPid = tEl.dataset.pool;
    const pools = taskObj ? getTaskPools(taskObj) : (primaryPid ? [primaryPid] : []);
    const isTaskFocused = Boolean(focusedSessionId && sid === focusedSessionId);
    const isRun = tEl.dataset.active === "1";
    const tMode = wireModeForState(tEl.dataset.workState, isRun);

    pools.forEach((pid, pIdx) => {
      const pEl = document.getElementById(`poolCard_${pid}`);
      if (!pEl) return;

      const pr = pEl.getBoundingClientRect();
      if (pr.bottom <= sRect.top || pr.top >= sRect.bottom) return;
      const x1 = pr.right - sRect.left;
      const y1 = pr.top + pr.height / 2 - sRect.top;
      const x2 = tr.left - sRect.left;
      const y2 = cy - sRect.top;
      const dx = (x2 - x1) * 0.52;

      const isPrimary = pIdx === 0 || pid === primaryPid;
      const isMatch = activeFilter === "all" || activeFilter === pid;
      const isPoolSpot = !spotlightPools || spotlightPools.includes(pid);
      const col = wireColorForPool(pid);

      let op;
      let sw;
      if (focusedSessionId) {
        if (isTaskFocused && isPoolSpot) {
          op = isPrimary ? 0.94 : 0.86;
          sw = isPrimary ? 2.2 : 1.65;
        } else {
          op = 0.10;
          sw = 1.1;
        }
      } else {
        const liveMatch = tMode !== "none" && isMatch;
        op = liveMatch ? (isPrimary ? 0.72 : 0.50) : isMatch ? (isPrimary ? 0.24 : 0.16) : 0.10;
        sw = liveMatch ? (isPrimary ? 1.8 : 1.4) : 1.15;
      }

      const dashAttr = isPrimary ? "" : ' stroke-dasharray="4 3"';
      const dStr = `M ${x1.toFixed(1)} ${y1.toFixed(1)} C ${(x1 + dx).toFixed(1)} ${y1.toFixed(1)}, ${(x2 - dx).toFixed(1)} ${y2.toFixed(1)}, ${x2.toFixed(1)} ${y2.toFixed(1)}`;
      basePaths += `<path d="${dStr}" fill="none" stroke="${col}" stroke-width="${sw}" stroke-opacity="${op}" stroke-linecap="round"${dashAttr}/>`;

      const showAnim = tMode !== "none" && (focusedSessionId
        ? (isTaskFocused && isPoolSpot)
        : isMatch);
      if (showAnim) {
        pushTieredWireAnim("L", dStr, x1, y1, x2, y2, tMode, isPrimary);
      }
    });
  });

  // 中 -> 右（连接右侧可见实例/模型卡片）
  const detailSid = focusedSessionId || selectedSessionId;
  const selEl = detailSid ? taskEls.find((el) => el.dataset.sessId === detailSid) : null;
  if (selEl && detailEl) {
    const tr = selEl.getBoundingClientRect();
    const cy = tr.top + tr.height / 2;
    if (cy >= scrollRect.top - 4 && cy <= scrollRect.bottom + 4) {
      const dcRect = (dcNodesEl || detailEl).getBoundingClientRect();
      const instEls = Array.from(stage.querySelectorAll("[data-inst-id]"));
      const x1 = tr.right - sRect.left;
      const y1 = cy - sRect.top;

      instEls.forEach((instEl) => {
        const ir = instEl.getBoundingClientRect();
        const iy = ir.top + ir.height / 2;
        if (iy < dcRect.top - 4 || iy > dcRect.bottom + 4) return;

        const iid = instEl.dataset.instId;
        const ipool = instEl.dataset.pool || selEl.dataset.pool;
        const iActive = instEl.dataset.active === "1";
        const iMode = wireModeForState(instEl.dataset.workState, iActive);
        const x2 = ir.left - sRect.left;
        const y2 = iy - sRect.top;
        const dx = (x2 - x1) * 0.52;
        const col = wireColorForPool(ipool);

        let op;
        let sw;
        let showAnim;
        if (selectedInstanceId) {
          const isHit = iid === selectedInstanceId;
          op = isHit ? 0.96 : 0.14;
          sw = isHit ? 2.3 : 1.1;
          showAnim = isHit && iMode !== "none";
        } else {
          const iLive = iMode !== "none";
          op = focusedSessionId ? (iLive ? 0.92 : 0.68) : (iLive ? 0.82 : 0.44);
          sw = iLive ? 2.0 : 1.4;
          showAnim = iLive;
        }

        const dStr = `M ${x1.toFixed(1)} ${y1.toFixed(1)} C ${(x1 + dx).toFixed(1)} ${y1.toFixed(1)}, ${(x2 - dx).toFixed(1)} ${y2.toFixed(1)}, ${x2.toFixed(1)} ${y2.toFixed(1)}`;
        basePaths += `<path d="${dStr}" fill="none" stroke="${col}" stroke-width="${sw}" stroke-opacity="${op}" stroke-linecap="round"/>`;
        if (showAnim) {
          pushTieredWireAnim("R", dStr, x1, y1, x2, y2, iMode, true);
        }
      });
    }
  }

  const makeGradDefs = (suffix, hex) => `
    <linearGradient id="flowGlow${suffix}" gradientUnits="userSpaceOnUse" x1="-60" y1="0" x2="0" y2="0">
      <stop offset="0%" stop-color="${hex}" stop-opacity="0"/>
      <stop offset="52%" stop-color="${hex}" stop-opacity="0.72"/>
      <stop offset="84%" stop-color="#ffffff" stop-opacity="0.58"/>
      <stop offset="100%" stop-color="#ffffff" stop-opacity="0"/>
    </linearGradient>
    <linearGradient id="flowCore${suffix}" gradientUnits="userSpaceOnUse" x1="-60" y1="0" x2="0" y2="0">
      <stop offset="0%" stop-color="${hex}" stop-opacity="0"/>
      <stop offset="48%" stop-color="${hex}" stop-opacity="0.88"/>
      <stop offset="86%" stop-color="#ffffff" stop-opacity="0.96"/>
      <stop offset="100%" stop-color="#ffffff" stop-opacity="0"/>
    </linearGradient>
  `;

  svg.innerHTML = `
    <defs>
      <filter id="flowFiberBlur" x="-30%" y="-30%" width="160%" height="160%">
        <feGaussianBlur stdDeviation="2.1"/>
      </filter>
      ${makeGradDefs("L_run", runHex)}
      ${makeGradDefs("R_run", runHex)}
    </defs>
    ${basePaths}
    ${stateAnimPaths}
    ${fiberPaths}
  `;

  const waitGlowEls = Array.from(svg.querySelectorAll(".flow-wait-glow"));
  const waitCoreEls = Array.from(svg.querySelectorAll(".flow-wait-core"));
  const creepEls = Array.from(svg.querySelectorAll(".flow-creep-wire"));
  const stallEls = Array.from(svg.querySelectorAll(".flow-stalled-wire"));
  const hasAnim = hasActiveLeft || hasActiveRight || waitGlowEls.length > 0 || creepEls.length > 0 || stallEls.length > 0;

  if (hasAnim) {
    const winW = 54;
    const dur = 1350;
    const startTs = performance.now();
    const gLs = [
      svg.getElementById("flowGlowL_run"),
      svg.getElementById("flowCoreL_run"),
    ].filter(Boolean);
    const gRs = [
      svg.getElementById("flowGlowR_run"),
      svg.getElementById("flowCoreR_run"),
    ].filter(Boolean);
    const glowEls = Array.from(svg.querySelectorAll(".flow-fiber-glow"));
    const coreEls = Array.from(svg.querySelectorAll(".flow-fiber-core"));

    const step = (now) => {
      if (activeTab !== "flow" || !document.body.contains(svg)) {
        flowFiberRaf = 0;
        return;
      }
      if (document.body.classList.contains("lg-dragging")) {
        flowFiberRaf = requestAnimationFrame(step);
        return;
      }
      const elapsed = now - startTs;
      if (hasActiveLeft || hasActiveRight) {
        const p = (elapsed % dur) / dur;
        const ease = 1 - Math.pow(1 - p, 1.85);
        const fade = p < 0.14 ? (p / 0.14) : (p > 0.80 ? (1 - p) / 0.20 : 1);
        if (hasActiveLeft) {
          const spanL = Math.max(20, leftMaxX - leftMinX);
          const x2 = leftMinX + (spanL + winW) * ease;
          const x1 = x2 - winW;
          gLs.forEach((g) => {
            g.setAttribute("x1", x1.toFixed(1));
            g.setAttribute("x2", x2.toFixed(1));
          });
        }
        if (hasActiveRight) {
          const spanR = Math.max(20, rightMaxX - rightMinX);
          const x2 = rightMinX + (spanR + winW) * ease;
          const x1 = x2 - winW;
          gRs.forEach((g) => {
            g.setAttribute("x1", x1.toFixed(1));
            g.setAttribute("x2", x2.toFixed(1));
          });
        }
        glowEls.forEach((el) => el.setAttribute("opacity", (fade * (isLight ? 0.65 : 0.90)).toFixed(2)));
        coreEls.forEach((el) => el.setAttribute("opacity", (fade * 0.96).toFixed(2)));
      }
      if (waitGlowEls.length > 0) {
        const breath = 0.5 - 0.5 * Math.cos((elapsed % 2400) / 2400 * Math.PI * 2);
        const gR = (2.6 + breath * 2.3).toFixed(2);
        const cR = (1.6 + breath * 0.9).toFixed(2);
        const gOp = (0.34 + breath * 0.54).toFixed(2);
        const cOp = (0.58 + breath * 0.40).toFixed(2);
        waitGlowEls.forEach((el) => {
          el.setAttribute("r", gR);
          el.setAttribute("opacity", gOp);
        });
        waitCoreEls.forEach((el) => {
          el.setAttribute("r", cR);
          el.setAttribute("opacity", cOp);
        });
      }
      if (creepEls.length > 0) {
        const dashOff = (-((elapsed * 0.014) % 15)).toFixed(2);
        creepEls.forEach((el) => el.setAttribute("stroke-dashoffset", dashOff));
      }
      if (stallEls.length > 0) {
        const sp = (elapsed % 2800) / 2800;
        const flicker = sp < 0.22
          ? 0.22 + 0.40 * Math.sin((sp / 0.22) * Math.PI)
          : (sp > 0.30 && sp < 0.46 ? 0.22 + 0.26 * Math.sin(((sp - 0.30) / 0.16) * Math.PI) : 0.22);
        stallEls.forEach((el) => el.setAttribute("opacity", flicker.toFixed(2)));
      }
      flowFiberRaf = requestAnimationFrame(step);
    };
    flowFiberRaf = requestAnimationFrame(step);
  }
}
