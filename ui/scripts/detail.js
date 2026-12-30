const {
  invoke,
  getWin,
  listen,
  listenWin,
  bindScreenshotHotkey,
  bindThemeSync,
  providerLabel,
  providerColorVar,
} = window.LQCommon;

const LOCK_SVG = `<svg width="11" height="11" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" style="flex-shrink:0;"><rect x="3.5" y="7" width="9" height="6.5" rx="1.5"/><path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2"/></svg>`;

const SOURCE_LABELS = Object.freeze({
  gem: "Gemini",
  ag_gem: "Antigravity · Gemini",
  ag_cg: "Antigravity · Claude",
  studio: "AI Studio",
  codex: "Codex",
  wb: "WorkBuddy",
});

const SOURCE_COLOR_VARS = Object.freeze({
  gem: "var(--c-gem, #5B9BFF)",
  ag_gem: "var(--c-aggem, #9D7BFF)",
  ag_cg: "var(--c-agcg, #F06A9E)",
  studio: "var(--c-studio, #34C78A)",
  codex: "var(--c-codex, #788493)",
  wb: "var(--c-wb, #2ED1B2)",
});

const getSourceLabel = (id) => providerLabel?.(id, SOURCE_LABELS[id] || id) || SOURCE_LABELS[id] || id;
const getSourceColorVar = (id, fallback = "var(--c-blue, #5B9BFF)") =>
  providerColorVar?.(id, SOURCE_COLOR_VARS[id] || fallback) || SOURCE_COLOR_VARS[id] || fallback;

const MAX_DETAIL_HEIGHT = 500;

const shellEl = document.getElementById("shell");
const appBodyEl = document.getElementById("appBody");
const detailScrollEl = document.getElementById("detailScroll");
const scrollDividerEl = document.getElementById("scrollDivider");
const switcherEl = document.getElementById("sourceSwitcher");
const insightsBtnEl = document.getElementById("btnInsights");
const codexMonitorEl = document.getElementById("codexMonitor");
const codexSparkSvgEl = document.getElementById("codexSparkSvg");
const codexSparkSummaryEl = document.getElementById("codexSparkSummary");

const glass = window.LiquidGlass.create({
  canvas: document.getElementById("bgCanvas"),
  dragTarget: shellEl,
  enableSpringEar: false,
  autoStart: false,
  staticBackdrop: false,
  getModeInt: () => 0,
  shouldStartDrag: (e) => !e.target.closest("button, a, .detail-scroll, .codex-sparkline-card, svg"),
});

const isPrewarmBoot = new URLSearchParams(location.search).has("prewarm")
  || new URLSearchParams(location.search).get("hidden") === "1";
let isWindowHidden = isPrewarmBoot;
let revealed = false;
let reopenSeq = 0;
let screenshotHotkey = "Ctrl+Shift+S";
let currentMaterial = "liquid_glass";
let currentDetailSourceId = "";
let latestWorkSummary = null;
let lastDetailRenderSig = "";
let lastSwitcherSig = "";
let codexMonitorRev = 0;

function syncScrollAreaVisibility() {
  const gemEl = document.getElementById("gemDesktopStatus");
  const usageSec = document.getElementById("usageSection");
  const groupsSec = document.getElementById("groupsSection");
  const hasAny = (gemEl && gemEl.style.display !== "none")
    || (usageSec && usageSec.style.display !== "none")
    || (groupsSec && groupsSec.style.display !== "none");
  if (detailScrollEl) detailScrollEl.style.display = hasAny ? "flex" : "none";
  if (scrollDividerEl) scrollDividerEl.style.display = hasAny ? "block" : "none";
}

function renderGemDesktopStatus() {
  const el = document.getElementById("gemDesktopStatus");
  if (!el) return;
  const gemLive = currentDetailSourceId === "gem" ? latestWorkSummary?.by_source?.gem : null;
  if (!gemLive) {
    el.style.display = "none";
    el.className = "gem-desktop-status";
    el.innerHTML = "";
    syncScrollAreaVisibility();
    return;
  }
  const isRun = gemLive.top_state === "running";
  const label = isRun ? "Gemini 桌面端：活跃" : "Gemini 桌面端：在线";
  el.className = isRun ? "gem-desktop-status is-running" : "gem-desktop-status";
  el.innerHTML = `<span class="gem-desktop-dot"></span><span>${label}</span>`;
  el.style.display = "flex";
  syncScrollAreaVisibility();
}

function renderSourceSwitcher(enabledSources) {
  if (!switcherEl) return;
  const list = Array.isArray(enabledSources)
    ? enabledSources.map((s) => String(s || "").trim()).filter(Boolean)
    : [];
  if (list.length < 2) {
    switcherEl.hidden = true;
    switcherEl.replaceChildren();
    lastSwitcherSig = "";
    return;
  }
  const sig = `${list.join(",")}|${currentDetailSourceId}`;
  if (sig === lastSwitcherSig && !switcherEl.hidden) return;
  lastSwitcherSig = sig;

  switcherEl.replaceChildren();
  for (const id of list) {
    const btn = document.createElement("button");
    btn.type = "button";
    const isActive = id === currentDetailSourceId;
    btn.className = isActive ? "switch-btn is-active" : "switch-btn";
    btn.dataset.sourceId = id;
    btn.title = getSourceLabel(id);
    btn.setAttribute("aria-label", `切换到 ${getSourceLabel(id)}`);
    btn.setAttribute("aria-pressed", isActive ? "true" : "false");
    btn.style.setProperty("--src-accent", getSourceColorVar(id));

    const icon = document.createElement("span");
    icon.className = "source-logo";
    icon.setAttribute("aria-hidden", "true");
    window.LQCommon.setLogo(icon, id);
    btn.appendChild(icon);

    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      if (id === currentDetailSourceId) return;
      invoke("switch_source_detail", { sourceId: id }).catch(() => {});
    });
    switcherEl.appendChild(btn);
  }
  switcherEl.hidden = false;
}

function resolveDetailColor(hex) {
  const c = (hex || "").toUpperCase();
  if (c === "#FFFFFF" || !c) return "var(--text-1)";
  if (c === "#FDA4AF") return "var(--c-exh-txt)";
  if (c === "#FF6B7A") return "var(--c-crit-txt)";
  if (c === "#FBBF24") return "var(--c-warn-txt)";
  if (c === "#34C78A") return "var(--c-ok-green)";
  if (c === "#9CA3AF") return "var(--text-muted)";
  return hex;
}

function drawCodexSparklineGrid() {
  return [0, 50, 100]
    .map((v) => {
      const y = (6 + (100 - v) * 0.34).toFixed(1);
      return `<path d="M0 ${y}H320" stroke="currentColor" opacity="0.12" stroke-width="1"/>`;
    })
    .join("");
}

function resetCodexSparklinePlaceholder() {
  if (codexSparkSummaryEl) codexSparkSummaryEl.textContent = "读取趋势…";
  if (codexSparkSvgEl) codexSparkSvgEl.innerHTML = drawCodexSparklineGrid();
}

async function loadCodexMonitor() {
  if (!codexMonitorEl) return;
  const rev = ++codexMonitorRev;
  if (currentDetailSourceId !== "codex") {
    codexMonitorEl.hidden = true;
    return;
  }
  // Synchronously reserve fixed height for Codex so async load never jumps the window.
  codexMonitorEl.hidden = false;
  if (!codexSparkSvgEl?.innerHTML) {
    resetCodexSparklinePlaceholder();
  }
  const res = await invoke("get_codex_history").catch(() => null);
  if (rev !== codexMonitorRev || isWindowHidden || currentDetailSourceId !== "codex") return;

  const labels = Array.isArray(res?.labels) ? res.labels : [];
  const tracks = Array.isArray(res?.tracks) ? res.tracks : [];
  const end = Date.now() / 1000;
  const start = end - 24 * 3600;
  const mapX = (t) => ((t - start) / (end - start)) * 316 + 2;
  const mapY = (v) => 6 + (100 - Math.max(0, Math.min(100, v))) * 0.34;
  const shortLabel = (i) => (labels[i] === "Weekly" ? "7d" : (labels[i] || (i === 0 ? "5h" : "7d")));

  const points = labels.map((label, i) => {
    if (!label || !Array.isArray(tracks[i])) return [];
    return tracks[i].filter(([ts, v]) => ts >= start && ts <= end && Number.isFinite(v));
  });

  let chart = drawCodexSparklineGrid();
  const summaryParts = [];
  for (const [i, data] of points.entries()) {
    if (!data.length) continue;
    const isSecondary = i > 0 && Boolean(labels[0]);
    const color = isSecondary ? "var(--c-blue, #5B9BFF)" : "var(--c-codex, #8897aa)";
    const path = data
      .map(([ts, v], j) => (j ? `H${mapX(ts).toFixed(1)}V${mapY(v).toFixed(1)}` : `M${mapX(ts).toFixed(1)} ${mapY(v).toFixed(1)}`))
      .join("");
    const [lastTs, lastVal] = data[data.length - 1];
    const endX = mapX(lastTs).toFixed(1);
    const endY = mapY(lastVal).toFixed(1);
    if (!isSecondary) {
      const firstX = mapX(data[0][0]).toFixed(1);
      chart += `<path d="${path}V40H${firstX}Z" fill="${color}" opacity="0.11"/>`;
    }
    chart += `<path d="${path}" stroke="${color}" fill="none" stroke-width="${isSecondary ? "1.45" : "1.8"}"${isSecondary ? ' stroke-dasharray="4 3"' : ""}/>`;
    chart += `<circle cx="${endX}" cy="${endY}" r="${isSecondary ? "2.1" : "2.5"}" fill="${color}"/>`;
    summaryParts.push(`${shortLabel(i)} ${Number(lastVal).toFixed(1)}%`);
  }

  if (codexSparkSvgEl) codexSparkSvgEl.innerHTML = chart;
  if (codexSparkSummaryEl) {
    codexSparkSummaryEl.textContent = summaryParts.length > 0
      ? summaryParts.join(" · ")
      : "近 24h 暂无采样";
  }
}

function openInsightsForPool(pool) {
  if (!pool || pool === "studio") return;
  invoke("open_insights_window", { pool }).catch(() => {});
}

function renderDetail(d) {
  if (!d) return;
  const nextId = String(d.source_id || "");
  const sourceChanged = nextId !== currentDetailSourceId;
  currentDetailSourceId = nextId;

  if (sourceChanged) {
    if (detailScrollEl) detailScrollEl.scrollTop = 0;
    if (nextId === "codex") resetCodexSparklinePlaceholder();
  }
  if (insightsBtnEl) {
    insightsBtnEl.hidden = !currentDetailSourceId || currentDetailSourceId === "studio";
  }

  renderSourceSwitcher(d.enabled_sources);
  loadCodexMonitor();
  renderGemDesktopStatus();

  const sig = JSON.stringify(d);
  if (sig === lastDetailRenderSig) return;
  lastDetailRenderSig = sig;

  const dotEl = document.getElementById("srcDot");
  window.LQCommon.setLogo(dotEl, currentDetailSourceId);
  dotEl.style.color = getSourceColorVar(currentDetailSourceId, d.dot_color || "#5B9BFF");
  document.getElementById("headTitle").textContent = d.head || "来源详情";
  const subEl = document.getElementById("subPlan");
  subEl.title = subEl.textContent = d.sub || "";

  const cardsGrid = document.getElementById("cardsGrid");
  cardsGrid.innerHTML = "";
  const cards = Array.isArray(d.cards) ? d.cards : [];
  for (const c of cards) {
    const card = document.createElement("div");
    card.className = "kpi-card";

    const t = document.createElement("div");
    t.className = "kpi-title";
    t.textContent = c.title || "";
    card.appendChild(t);

    const p = document.createElement("div");
    p.className = "kpi-pct";
    p.style.color = resolveDetailColor(c.color);
    p.textContent = c.pct || "—";
    card.appendChild(p);

    if (c.qty && c.qty.trim()) {
      const q = document.createElement("div");
      q.className = "kpi-qty";
      q.textContent = c.qty.trim();
      card.appendChild(q);
    }

    const r = document.createElement("div");
    r.className = "kpi-reset";
    r.textContent = c.reset || "";
    card.appendChild(r);

    cardsGrid.appendChild(card);
  }

  const usageSec = document.getElementById("usageSection");
  const usageList = document.getElementById("usageList");
  const usageRows = Array.isArray(d.usage_details) ? d.usage_details : [];
  usageList.innerHTML = "";
  if (usageRows.length > 0) {
    usageSec.style.display = "flex";
    for (const u of usageRows) {
      const row = document.createElement("div");
      row.className = "usage-row";
      const top = document.createElement("div");
      top.className = "usage-top";

      const nm = document.createElement("span");
      nm.className = "usage-name";
      nm.textContent = u.name || "模型";

      const pc = document.createElement("span");
      pc.className = "usage-pct";
      pc.style.color = resolveDetailColor(u.color || "#34C78A");
      pc.textContent = `${Number(u.pct || 0).toFixed(1)}%`;

      top.appendChild(nm);
      top.appendChild(pc);
      row.appendChild(top);

      const det = document.createElement("div");
      det.className = "usage-detail";
      det.textContent = u.detail || "";
      row.appendChild(det);

      usageList.appendChild(row);
    }
  } else {
    usageSec.style.display = "none";
  }

  const groupsSec = document.getElementById("groupsSection");
  const groupsList = document.getElementById("groupsList");
  const groups = Array.isArray(d.model_groups) ? d.model_groups : [];
  groupsList.innerHTML = "";
  if (groups.length > 0) {
    groupsSec.style.display = "flex";
    for (const g of groups) {
      const blk = document.createElement("div");
      blk.className = "group-block";

      const gt = document.createElement("div");
      gt.className = g.locked ? "group-title locked" : "group-title";
      if (g.locked) gt.innerHTML = LOCK_SVG;
      const gTxt = document.createElement("span");
      gTxt.textContent = g.group || "";
      gt.appendChild(gTxt);
      blk.appendChild(gt);

      const plist = document.createElement("div");
      plist.className = "pill-list";
      const items = Array.isArray(g.items) ? g.items : [];
      for (const it of items) {
        const pill = document.createElement("span");
        pill.className = g.locked ? "model-pill locked" : "model-pill";

        const pn = document.createElement("span");
        pn.className = "pill-name";
        pn.textContent = it.name || "";
        pill.appendChild(pn);

        if (it.depth && it.depth.trim()) {
          const pd = document.createElement("span");
          pd.className = "pill-depth";
          pd.textContent = it.depth.trim();
          pill.appendChild(pd);
        }
        plist.appendChild(pill);
      }
      blk.appendChild(plist);
      groupsList.appendChild(blk);
    }
  } else {
    groupsSec.style.display = "none";
  }

  syncScrollAreaVisibility();
}

function computeDesiredDetailHeight() {
  const cs = getComputedStyle(appBodyEl);
  const padTop = parseFloat(cs.paddingTop) || 0;
  const padBottom = parseFloat(cs.paddingBottom) || 0;
  const rowGap = parseFloat(cs.rowGap || cs.gap) || 0;
  let total = padTop + padBottom;
  let visibleCount = 0;
  for (const child of appBodyEl.children) {
    if (child.hidden) continue;
    const childStyle = getComputedStyle(child);
    if (childStyle.display === "none") continue;
    total += child === detailScrollEl ? child.scrollHeight : child.offsetHeight;
    visibleCount++;
  }
  if (visibleCount > 1) {
    total += rowGap * (visibleCount - 1);
  }
  return Math.min(MAX_DETAIL_HEIGHT, Math.max(180, Math.ceil(total + 13)));
}

async function measureAndReveal() {
  const seq = reopenSeq;
  const sourceId = currentDetailSourceId;
  await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  if (seq !== reopenSeq || isWindowHidden) return;
  const h = computeDesiredDetailHeight();
  if (!revealed) {
    revealed = true;
    try {
      await glass?.resume();
    } catch (_) {}
  }
  if (seq !== reopenSeq || isWindowHidden || sourceId !== currentDetailSourceId) return;
  invoke("reveal_detail_window", { height: h, focus: false, sourceId }).catch(() => {});
}

function markDetailHidden() {
  if (isWindowHidden) return;
  isWindowHidden = true;
  revealed = false;
  reopenSeq++;
  codexMonitorRev++;
  glass?.pause();
}

function closeDetailWindow() {
  markDetailHidden();
  const seq = reopenSeq;
  invoke("close_detail_window").catch(() => {
    if (seq !== reopenSeq) return;
    getWin()?.hide().catch(() => {
      getWin()?.close().catch(() => {});
    });
  });
}

document.getElementById("btnClose").addEventListener("click", (e) => {
  e.stopPropagation();
  closeDetailWindow();
});

insightsBtnEl?.addEventListener("click", (e) => {
  e.stopPropagation();
  openInsightsForPool(currentDetailSourceId);
});

codexMonitorEl?.addEventListener("click", (e) => {
  e.stopPropagation();
  openInsightsForPool("codex");
});

codexMonitorEl?.addEventListener("keydown", (e) => {
  if (e.key === "Enter" || e.key === " ") {
    e.preventDefault();
    e.stopPropagation();
    openInsightsForPool("codex");
  }
});

window.addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    closeDetailWindow();
  }
});

bindScreenshotHotkey({
  getHotkey: () => screenshotHotkey || "Ctrl+Shift+S",
  glass,
});

bindThemeSync({
  onConfig: (cfg) => {
    if (cfg?.screenshot_hotkey?.trim()) {
      screenshotHotkey = cfg.screenshot_hotkey.trim();
    }
    if (cfg?.window_material) {
      currentMaterial = window.applyWindowMaterial(cfg.window_material, glass);
    }
    if (cfg) {
      glass?.setColorScheme(cfg.color_scheme || "system");
    }
  },
  onMaterial: (mat) => {
    currentMaterial = window.applyWindowMaterial(mat, glass);
  },
});

if (window.__TAURI__) {
  listenWin("window-hidden", markDetailHidden);
  listenWin("detail-switch", async (e) => {
    const seq = ++reopenSeq;
    isWindowHidden = false;
    if (e.payload) {
      renderDetail(e.payload);
    } else {
      try {
        const det = await invoke("get_source_detail");
        if (isWindowHidden || seq !== reopenSeq) return;
        if (det) renderDetail(det);
      } catch (_) {}
    }
    if (!isWindowHidden && seq === reopenSeq) {
      await measureAndReveal();
    }
  });
  listenWin("detail-update", (e) => {
    if (!isWindowHidden && e.payload?.source_id === currentDetailSourceId) {
      renderDetail(e.payload);
      if (!isWindowHidden) {
        measureAndReveal();
      }
    }
  });

  listen("wb-billing-updated", async () => {
    if (isWindowHidden || currentDetailSourceId !== "wb") return;
    const seq = reopenSeq;
    const detail = await invoke("get_source_detail", { sourceId: "wb" }).catch(() => null);
    if (detail && !isWindowHidden && seq === reopenSeq && currentDetailSourceId === "wb") {
      renderDetail(detail);
      measureAndReveal();
    }
  });
  listen("work-status-updated", (e) => {
    latestWorkSummary = e.payload || null;
    const prevDisplay = document.getElementById("gemDesktopStatus")?.style.display;
    renderGemDesktopStatus();
    const nextDisplay = document.getElementById("gemDesktopStatus")?.style.display;
    if (!isWindowHidden && currentDetailSourceId === "gem" && prevDisplay !== nextDisplay) {
      measureAndReveal();
    }
  });

  (async () => {
    const initialSeq = reopenSeq;
    const [cfgRes, detRes, workRes] = await Promise.allSettled([
      invoke("get_config"),
      invoke("get_source_detail"),
      invoke("get_live_work_summary"),
    ]);
    if (workRes.status === "fulfilled" && workRes.value) {
      latestWorkSummary = workRes.value;
    }
    if (cfgRes.status === "fulfilled" && cfgRes.value) {
      if (cfgRes.value.screenshot_hotkey?.trim()) {
        screenshotHotkey = cfgRes.value.screenshot_hotkey.trim();
      }
      if (cfgRes.value.window_material) {
        currentMaterial = window.applyWindowMaterial(cfgRes.value.window_material, glass);
      }
      glass?.setColorScheme(cfgRes.value.color_scheme || "system");
    }
    if (initialSeq !== reopenSeq || isWindowHidden) return;
    if (detRes.status === "fulfilled" && detRes.value) {
      renderDetail(detRes.value);
    }
    if (!isWindowHidden && detRes.status === "fulfilled" && detRes.value) {
      await measureAndReveal();
    } else {
      glass?.pause();
    }
  })();
}
