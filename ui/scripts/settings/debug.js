// ================= 隐藏调试面板逻辑 =================
let dbgMockActive = false;
let dbgSpanSecs = 7200;
let dbgPointCount = 14;

function updateDbgBanner(active, label = "") {
  dbgMockActive = active;
  const banner = document.getElementById("dbgBanner");
  const txt = document.getElementById("dbgBannerTxt");
  if (!banner || !txt) return;
  banner.classList.toggle("active", active);
  txt.textContent = active
    ? `模拟状态：已激活${label ? `（${label}）` : ""}`
    : "模拟状态：未启用（当前展示真实数据）";
}

function fmtDbgCountdown(mins) {
  const m = Math.max(0, Math.round(mins));
  if (m < 1) return "<1m";
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  const rm = m % 60;
  return `${h}h ${String(rm).padStart(2, "0")}m`;
}

function buildDbgHistory(now, endVal, spanSecs, count, steep = false) {
  if (count <= 0) return [];
  if (count === 1) return [[now, Number(endVal.toFixed(1))]];
  const pts = [];
  const startVal = steep ? Math.max(0, endVal - 32) : Math.max(0, endVal * 0.45);
  for (let i = 0; i < count; i++) {
    const t = i / (count - 1);
    const ts = now - spanSecs * (1 - t);
    const curve = steep ? Math.pow(t, 1.35) : (t + 0.05 * Math.sin(t * Math.PI * 2));
    const v = Math.max(0, Math.min(100, startVal + (endVal - startVal) * Math.max(0, Math.min(1, curve))));
    pts.push([ts, Number(v.toFixed(1))]);
  }
  pts[pts.length - 1][1] = Number(endVal.toFixed(1));
  return pts;
}

function readDbgSliders() {
  const getN = (id) => Number(document.getElementById(id)?.value || 0);
  const getS = (id, fb) => document.getElementById(id)?.value || fb;
  return {
    gem_cur: getN("dbg_gem_cur"),
    gem_wk: getN("dbg_gem_wk"),
    gem_rst: getN("dbg_gem_rst"),
    ag_gem_cur: getN("dbg_ag_gem_cur"),
    ag_gem_wk: getN("dbg_ag_gem_wk"),
    ag_gem_rst: getN("dbg_ag_gem_rst"),
    ag_cg_cur: getN("dbg_ag_cg_cur"),
    ag_cg_wk: getN("dbg_ag_cg_wk"),
    ag_cg_rst: getN("dbg_ag_cg_rst"),
    studio_cur: getN("dbg_studio_cur"),
    studio_metric: getS("dbg_studio_metric", "RPD"),
    studio_tier: getS("dbg_studio_tier", "免费层级"),
  };
}

function writeDbgSliders(vals) {
  const setN = (id, v, suffix = "%") => {
    const el = document.getElementById(id);
    const vel = document.getElementById(`${id}_v`);
    if (el && v !== undefined) el.value = String(v);
    if (vel && v !== undefined) {
      vel.textContent = suffix === "m" ? `${Math.round(v)}m` : `${Number(v).toFixed(1)}%`;
    }
  };
  const setS = (id, v) => {
    const el = document.getElementById(id);
    if (el && v !== undefined) el.value = String(v);
  };
  setN("dbg_gem_cur", vals.gem_cur);
  setN("dbg_gem_wk", vals.gem_wk);
  setN("dbg_gem_rst", vals.gem_rst, "m");
  setN("dbg_ag_gem_cur", vals.ag_gem_cur);
  setN("dbg_ag_gem_wk", vals.ag_gem_wk);
  setN("dbg_ag_gem_rst", vals.ag_gem_rst, "m");
  setN("dbg_ag_cg_cur", vals.ag_cg_cur);
  setN("dbg_ag_cg_wk", vals.ag_cg_wk);
  setN("dbg_ag_cg_rst", vals.ag_cg_rst, "m");
  setN("dbg_studio_cur", vals.studio_cur);
  setS("dbg_studio_metric", vals.studio_metric ?? "RPD");
  setS("dbg_studio_tier", vals.studio_tier ?? "免费层级");
}

function buildMockSnapshot(opts = {}) {
  const now = Date.now() / 1000;
  const v = opts.vals || readDbgSliders();
  const status = opts.status || "live";
  const statusLabel = opts.statusLabel || (
    status === "syncing" ? "SYNCING" : (status === "need_login" ? "NEED LOGIN" : "API LIVE")
  );
  const noData = status === "need_login";
  const span = opts.spanSecs ?? dbgSpanSecs;
  const ptsCount = opts.pointCount ?? dbgPointCount;
  const steep = Boolean(opts.steep);
  const sparkWin = (lastSnap?.sparkline_window || currentConfig.sparkline_window) === "weekly" ? "weekly" : "5h";

  const makeSrc = (id, name, short, cssVar, cur, wk, rstMin, hasWeekly, isStudio = false) => {
    const curVal = noData ? null : cur;
    const wkVal = noData ? null : (hasWeekly ? wk : null);
    const curExh = !noData && curVal >= 100;
    const wkExh = !noData && hasWeekly && wkVal >= 100;
    const histVal = sparkWin === "weekly" && hasWeekly ? wk : cur;
    const hist = noData ? [] : buildDbgHistory(now, histVal, span, ptsCount, steep);
    const deltaNum = hist.length >= 2 ? (hist[hist.length - 1][1] - hist[0][1]) : 0;
    const period = sparkWin === "weekly" ? "Weekly" : "5h";
    const lastDelta = noData
      ? `${period} —`
      : `${period} ${deltaNum >= 0 ? "+" : ""}${deltaNum.toFixed(1)}%`;

    return {
      id,
      name,
      short,
      css_var: cssVar,
      cur: curVal,
      cur_exhausted: curExh,
      cur_reset: noData ? "—" : (isStudio ? (v.studio_metric || "RPD") : fmtDbgCountdown(rstMin)),
      cur_reset_ts: noData || isStudio ? null : (now + rstMin * 60),
      wk: wkVal,
      wk_exhausted: wkExh,
      wk_reset: noData || !hasWeekly ? "" : "4d 12h",
      wk_reset_ts: noData || !hasWeekly ? null : (now + 4.5 * 86400),
      exhausted: curExh || wkExh,
      has_weekly: hasWeekly,
      has_data: !noData,
      has_session: !noData,
      status_hint: noData ? "未配置会话" : (isStudio ? (v.studio_tier || "免费层级") : ""),
      history: hist,
      last_delta: lastDelta,
    };
  };

  const sources = [
    makeSrc("gem", "Gemini", "Gem", "--c-gem", v.gem_cur, v.gem_wk, v.gem_rst, true),
    makeSrc("ag_gem", "Antigravity · Gemini", "AGY·Gem", "--c-aggem", v.ag_gem_cur, v.ag_gem_wk, v.ag_gem_rst, true),
    makeSrc("ag_cg", "Antigravity · Claude", "AGY·Claude", "--c-agcg", v.ag_cg_cur, v.ag_cg_wk, v.ag_cg_rst, true),
    makeSrc("studio", "AI Studio", "API", "--c-studio", v.studio_cur, null, 0, false, true),
  ];

  let best = null;
  let bestVal = -1;
  for (const s of sources) {
    if (s.id === "studio" || !s.has_data) continue;
    const mv = sparkWin === "weekly" && s.has_weekly ? s.wk : s.cur;
    if (mv !== null && mv > bestVal) {
      bestVal = mv;
      best = s;
    }
  }

  return {
    status,
    status_label: statusLabel,
    data_dir: lastSnap?.data_dir || "",
    updated_at: now,
    peak: best ? (sparkWin === "weekly" ? best.wk : best.cur) : null,
    peak_exhausted: best ? best.exhausted : false,
    peak_source_id: best ? best.id : "",
    peak_source_short: best ? best.short : "",
    peak_history: best ? best.history : [],
    peak_last_delta: best ? best.last_delta : "5h —",
    sparkline_window: sparkWin,
    server_now: now,
    plan_badge: noData ? "" : "PRO",
    sources,
    flash_ids: opts.flashIds || [],
    message: noData ? "模拟需登录状态" : "",
    channels: noData
      ? { gemini: "需登录", agy: "需登录", studio: "需登录" }
      : { gemini: "已直连", agy: "已直连", studio: "已直连" },
  };
}

async function emitDbgMock(snapshot, label = "自定义微调") {
  if (!window.__TAURI__) return;
  try {
    await invoke("apply_debug_mock_snapshot", { snapshot });
    updateDbgBanner(true, label);
  } catch (err) {
    setStatusMsg(typeof err === "string" ? err : "应用模拟数据失败", "err");
  }
}

let dbgPreviewAllOn = false;
let dbgWorkMode = "clear";

function syncDbgPreviewBtn() {
  const btn = document.getElementById("btnDbgPreviewAll");
  if (!btn) return;
  btn.textContent = dbgPreviewAllOn ? "关闭同屏预览" : "开启三形态同屏预览";
  btn.classList.toggle("dbg-preview-active", dbgPreviewAllOn);
}

function syncDbgWorkBtns() {
  document.querySelectorAll(".dbg-work-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.workMode === dbgWorkMode);
  });
}

document.getElementById("btnDbgPreviewAll")?.addEventListener("click", async () => {
  if (!window.__TAURI__) return;
  try {
    const res = await invoke("toggle_debug_preview_all", { enable: !dbgPreviewAllOn });
    dbgPreviewAllOn = Boolean(res);
    syncDbgPreviewBtn();
  } catch (err) {
    setStatusMsg(typeof err === "string" ? err : "切换三形态同屏预览失败", "err");
  }
});

document.querySelectorAll(".dbg-work-btn").forEach((btn) => {
  btn.addEventListener("click", async () => {
    if (!window.__TAURI__) return;
    const mode = btn.dataset.workMode || "clear";
    try {
      await invoke("apply_debug_work_state", { mode });
      dbgWorkMode = mode;
      syncDbgWorkBtns();
    } catch (err) {
      setStatusMsg(typeof err === "string" ? err : "应用工作态模拟失败", "err");
    }
  });
});

document.getElementById("btnDbgReset")?.addEventListener("click", async () => {
  if (!window.__TAURI__) return;
  try {
    dbgPreviewAllOn = false;
    dbgWorkMode = "clear";
    syncDbgPreviewBtn();
    syncDbgWorkBtns();
    resetAllGlassProfiles(false);
    const realSnap = await invoke("clear_debug_mock");
    updateDbgBanner(false);
    if (realSnap) applySnapshotMessage(realSnap, "已恢复真实数据与工作态");
  } catch (err) {
    setStatusMsg(typeof err === "string" ? err : "重置真实数据失败", "err");
  }
});

// 清除登录与重置模拟分开确认。只有点击“确认清除”才会修改本机网页会话。
{
  const open = document.getElementById("btnDbgForget");
  const panel = document.getElementById("dbgForgetConfirm");
  const cancel = document.getElementById("btnDbgForgetCancel");
  const confirm = document.getElementById("btnDbgForgetConfirm");
  const result = document.getElementById("dbgForgetResult");
  const showConfirm = (visible) => {
    panel.hidden = !visible;
    open.setAttribute("aria-expanded", String(visible));
    (visible ? cancel : open).focus();
  };
  open.addEventListener("click", () => {
    result.textContent = "";
    showConfirm(panel.hidden);
  });
  cancel.addEventListener("click", () => showConfirm(false));
  confirm.addEventListener("click", async () => {
    if (panel.hidden || confirm.disabled || !window.__TAURI__) return;
    showConfirm(false);
    open.disabled = confirm.disabled = true;
    result.textContent = "正在清除网页登录记忆…";
    try {
      await invoke("forget_web_logins");
      result.textContent = "网页登录记忆已清除，历史数据和设置已保留。";
    } catch (err) {
      result.textContent = typeof err === "string" ? err : "清除未完成，请关闭登录窗口后重试。";
    } finally {
      open.disabled = confirm.disabled = false;
    }
  });
}

const GLASS_BASE_DEFAULTS = {
  refractPx: 15,
  thickness: 6,
  blurScale: 1.45,
  saturation: 1.14,
  dispPx: 1.2,
  tintMax: 0.08,
  elasticity: 0,
  cardTint: -0.22,
  cardSpec: 0.34,
  lightFrost: 0.5,
  edgeSpec: 1,
  cardBlur: 8,
  autoAdaptFg: "auto",
  lumaThreshold: 0.55,
};
const GLASS_DEFAULTS = {
  dark: { ...GLASS_BASE_DEFAULTS },
  light: {
    ...GLASS_BASE_DEFAULTS,
    blurScale: 1.6,
  },
};
const GLASS_SLOTS_KEY = "gq_glass_lab_slots_v1";
let dbgGlassFgMode = "auto";
let dbgGlassEditMode = document.body?.classList?.contains("lg-light") ? "light" : "dark";
let dbgGlassProfileManual = false;
let dbgGlassState = {
  dark: { ...GLASS_DEFAULTS.dark },
  light: { ...GLASS_DEFAULTS.light },
};

function normalizeGlassProfile(src, base = GLASS_BASE_DEFAULTS) {
  const valAny = (k, def) => (Number.isFinite(Number(src?.[k])) ? Number(src[k]) : def);
  const valNonNeg = (k, def) => (Number.isFinite(Number(src?.[k])) && Number(src[k]) >= 0 ? Number(src[k]) : def);
  const rawFg = String(src?.autoAdaptFg || base.autoAdaptFg);
  return {
    refractPx: valNonNeg("refractPx", base.refractPx),
    thickness: valNonNeg("thickness", base.thickness),
    blurScale: valNonNeg("blurScale", base.blurScale),
    saturation: valNonNeg("saturation", base.saturation),
    dispPx: valNonNeg("dispPx", base.dispPx),
    tintMax: valNonNeg("tintMax", base.tintMax),
    elasticity: valNonNeg("elasticity", base.elasticity),
    cardTint: valAny("cardTint", base.cardTint),
    cardSpec: valNonNeg("cardSpec", base.cardSpec),
    lightFrost: valNonNeg("lightFrost", base.lightFrost),
    edgeSpec: valNonNeg("edgeSpec", base.edgeSpec),
    cardBlur: valNonNeg("cardBlur", base.cardBlur),
    autoAdaptFg: (rawFg === "dark" || rawFg === "light") ? rawFg : "auto",
    lumaThreshold: valNonNeg("lumaThreshold", base.lumaThreshold),
  };
}

function loadGlassSlots() {
  try {
    const raw = localStorage.getItem(GLASS_SLOTS_KEY);
    const parsed = raw ? JSON.parse(raw) : {};
    return (parsed && typeof parsed === "object") ? parsed : {};
  } catch (_) {
    return {};
  }
}

function saveGlassSlots(slots) {
  try {
    localStorage.setItem(GLASS_SLOTS_KEY, JSON.stringify(slots));
  } catch (_) {}
}

function syncGlassSlotButtons() {
  const slots = loadGlassSlots();
  document.querySelectorAll(".dbg-slot-load[data-glass-slot]").forEach((btn) => {
    const id = btn.dataset.glassSlot;
    btn.classList.toggle("saved", Boolean(slots[id]));
  });
}

function syncGlassProfileButtons() {
  document.querySelectorAll("#dbgGlassProfileSeg [data-glass-profile]").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.glassProfile === dbgGlassEditMode);
  });
}

function syncGlassFgButtons() {
  document.querySelectorAll("#dbgGlassFgSeg [data-glass-fg]").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.glassFg === dbgGlassFgMode);
  });
}

function formatCardTintLabel(ct) {
  if (Math.abs(ct) < 0.01) return "全透 0%";
  if (ct < 0) return `暗托 ${Math.round(-ct * 100)}%`;
  return `白光 +${Math.round(ct * 100)}%`;
}

function readGlassSliders() {
  const num = (id, def) => {
    const v = Number(document.getElementById(id)?.value);
    return Number.isFinite(v) ? v : def;
  };
  const base = GLASS_DEFAULTS[dbgGlassEditMode] || GLASS_BASE_DEFAULTS;
  return {
    refractPx: num("dbg_glass_refract", base.refractPx),
    thickness: num("dbg_glass_thick", base.thickness),
    blurScale: num("dbg_glass_blur", base.blurScale),
    saturation: num("dbg_glass_sat", base.saturation),
    dispPx: num("dbg_glass_disp", base.dispPx),
    tintMax: num("dbg_glass_tintmax", base.tintMax),
    elasticity: num("dbg_glass_elastic", base.elasticity),
    cardTint: num("dbg_glass_cardtint", base.cardTint),
    cardSpec: num("dbg_glass_cardspec", base.cardSpec),
    lightFrost: num("dbg_glass_lightfrost", base.lightFrost),
    edgeSpec: num("dbg_glass_edgespec", base.edgeSpec),
    cardBlur: num("dbg_glass_cardblur", base.cardBlur),
    autoAdaptFg: dbgGlassFgMode,
    lumaThreshold: num("dbg_glass_lumathr", base.lumaThreshold),
  };
}

function writeGlassSliders(v = GLASS_DEFAULTS[dbgGlassEditMode]) {
  const norm = normalizeGlassProfile(v, GLASS_DEFAULTS[dbgGlassEditMode] || GLASS_BASE_DEFAULTS);
  dbgGlassFgMode = norm.autoAdaptFg;
  syncGlassFgButtons();
  syncGlassProfileButtons();

  const set = (id, vId, rawVal, txt) => {
    const el = document.getElementById(id);
    const vEl = document.getElementById(vId);
    if (el) el.value = String(rawVal);
    if (vEl) vEl.textContent = txt;
  };
  set("dbg_glass_refract", "dbg_glass_refract_v", norm.refractPx, norm.refractPx.toFixed(1));
  set("dbg_glass_thick", "dbg_glass_thick_v", norm.thickness, norm.thickness.toFixed(2));
  set("dbg_glass_blur", "dbg_glass_blur_v", norm.blurScale, norm.blurScale.toFixed(2));
  set("dbg_glass_sat", "dbg_glass_sat_v", norm.saturation, `${Math.round(norm.saturation * 100)}%`);
  set("dbg_glass_disp", "dbg_glass_disp_v", norm.dispPx, norm.dispPx.toFixed(2));
  set("dbg_glass_tintmax", "dbg_glass_tintmax_v", norm.tintMax, norm.tintMax.toFixed(2));
  set("dbg_glass_elastic", "dbg_glass_elastic_v", norm.elasticity, norm.elasticity.toFixed(2));
  set("dbg_glass_cardtint", "dbg_glass_cardtint_v", norm.cardTint, formatCardTintLabel(norm.cardTint));
  set("dbg_glass_cardspec", "dbg_glass_cardspec_v", norm.cardSpec, norm.cardSpec.toFixed(2));
  set("dbg_glass_lightfrost", "dbg_glass_lightfrost_v", norm.lightFrost, norm.lightFrost.toFixed(2));
  set("dbg_glass_edgespec", "dbg_glass_edgespec_v", norm.edgeSpec, norm.edgeSpec.toFixed(2));
  set("dbg_glass_cardblur", "dbg_glass_cardblur_v", norm.cardBlur, `${norm.cardBlur.toFixed(1).replace(/\.0$/, "")}px`);
  set("dbg_glass_lumathr", "dbg_glass_lumathr_v", norm.lumaThreshold, norm.lumaThreshold.toFixed(2));
}

function buildDualGlassPayload() {
  return {
    dark: { ...dbgGlassState.dark },
    light: { ...dbgGlassState.light },
    activeEditMode: dbgGlassEditMode,
  };
}

function applyDualGlassState(raw, fallbackMode = dbgGlassEditMode) {
  if (!raw || typeof raw !== "object") {
    dbgGlassState = {
      dark: { ...GLASS_DEFAULTS.dark },
      light: { ...GLASS_DEFAULTS.light },
    };
  } else if ("dark" in raw || "light" in raw) {
    dbgGlassState = {
      dark: normalizeGlassProfile(raw.dark || GLASS_DEFAULTS.dark, GLASS_DEFAULTS.dark),
      light: normalizeGlassProfile(raw.light || GLASS_DEFAULTS.light, GLASS_DEFAULTS.light),
    };
  } else {
    const migrated = normalizeGlassProfile(raw, GLASS_DEFAULTS[fallbackMode] || GLASS_BASE_DEFAULTS);
    dbgGlassState = {
      dark: { ...migrated },
      light: { ...migrated },
    };
  }
  writeGlassSliders(dbgGlassState[dbgGlassEditMode]);
}

function resetAllGlassProfiles(broadcast = true) {
  if (glassTuningTimer) {
    clearTimeout(glassTuningTimer);
    glassTuningTimer = 0;
  }
  dbgGlassProfileManual = false;
  dbgGlassEditMode = document.body?.classList?.contains("lg-light") ? "light" : "dark";
  dbgGlassState = {
    dark: { ...GLASS_DEFAULTS.dark },
    light: { ...GLASS_DEFAULTS.light },
  };
  writeGlassSliders(dbgGlassState[dbgGlassEditMode]);
  if (broadcast && window.__TAURI__) {
    invoke("apply_debug_glass_tuning", { tuning: null })?.catch(() => {});
  }
}

let glassTuningTimer = 0;
let glassLastSentTs = 0;
function emitGlassTuningThrottled(tuning) {
  if (!window.__TAURI__) return;
  const send = () => {
    glassLastSentTs = Date.now();
    invoke("apply_debug_glass_tuning", { tuning })?.catch(() => {});
  };
  const elapsed = Date.now() - glassLastSentTs;
  if (glassTuningTimer) {
    clearTimeout(glassTuningTimer);
    glassTuningTimer = 0;
  }
  if (elapsed >= 30) {
    send();
  } else {
    glassTuningTimer = setTimeout(() => {
      glassTuningTimer = 0;
      send();
    }, 30 - elapsed);
  }
}

for (const gid of [
  "dbg_glass_refract",
  "dbg_glass_thick",
  "dbg_glass_blur",
  "dbg_glass_sat",
  "dbg_glass_disp",
  "dbg_glass_tintmax",
  "dbg_glass_elastic",
  "dbg_glass_cardtint",
  "dbg_glass_cardspec",
  "dbg_glass_lightfrost",
  "dbg_glass_edgespec",
  "dbg_glass_cardblur",
  "dbg_glass_lumathr",
]) {
  document.getElementById(gid)?.addEventListener("input", () => {
    const vals = readGlassSliders();
    dbgGlassState[dbgGlassEditMode] = vals;
    if (gid === "dbg_glass_lumathr") {
      dbgGlassState.dark.lumaThreshold = vals.lumaThreshold;
      dbgGlassState.light.lumaThreshold = vals.lumaThreshold;
    }
    writeGlassSliders(vals);
    emitGlassTuningThrottled(buildDualGlassPayload());
  });
}

document.querySelectorAll("#dbgGlassProfileSeg [data-glass-profile]").forEach((btn) => {
  btn.addEventListener("click", () => {
    const nextMode = btn.dataset.glassProfile === "light" ? "light" : "dark";
    dbgGlassProfileManual = true;
    dbgGlassEditMode = nextMode;
    writeGlassSliders(dbgGlassState[dbgGlassEditMode]);
  });
});

document.querySelectorAll("#dbgGlassFgSeg [data-glass-fg]").forEach((btn) => {
  btn.addEventListener("click", () => {
    const m = btn.dataset.glassFg;
    dbgGlassFgMode = (m === "dark" || m === "light") ? m : "auto";
    dbgGlassState.dark.autoAdaptFg = dbgGlassFgMode;
    dbgGlassState.light.autoAdaptFg = dbgGlassFgMode;
    syncGlassFgButtons();
    emitGlassTuningThrottled(buildDualGlassPayload());
  });
});

document.querySelectorAll("[data-glass-slot][data-act]").forEach((btn) => {
  btn.addEventListener("click", () => {
    const slotId = btn.dataset.glassSlot;
    const act = btn.dataset.act;
    if (!slotId) return;
    if (act === "save") {
      dbgGlassState[dbgGlassEditMode] = readGlassSliders();
      const slots = loadGlassSlots();
      slots[slotId] = {
        dark: { ...dbgGlassState.dark },
        light: { ...dbgGlassState.light },
      };
      saveGlassSlots(slots);
      syncGlassSlotButtons();
      setStatusMsg(`已将深/浅双套光学参数存入档位 ${slotId}`);
    } else if (act === "load") {
      const slots = loadGlassSlots();
      const saved = slots[slotId];
      if (!saved) {
        setStatusMsg(`档位 ${slotId} 尚无存档`, "err");
        return;
      }
      applyDualGlassState(saved);
      if (window.__TAURI__) {
        invoke("apply_debug_glass_tuning", { tuning: buildDualGlassPayload() })?.catch(() => {});
      }
      setStatusMsg(`已加载档位 ${slotId}（兼容深/浅双套）`);
    }
  });
});

document.getElementById("btnDbgGlassResetMode")?.addEventListener("click", () => {
  if (glassTuningTimer) {
    clearTimeout(glassTuningTimer);
    glassTuningTimer = 0;
  }
  dbgGlassState[dbgGlassEditMode] = { ...GLASS_DEFAULTS[dbgGlassEditMode] };
  writeGlassSliders(dbgGlassState[dbgGlassEditMode]);
  if (window.__TAURI__) {
    invoke("apply_debug_glass_tuning", { tuning: buildDualGlassPayload() })?.catch(() => {});
  }
  setStatusMsg(`已重置${dbgGlassEditMode === "light" ? "浅色" : "深色"}参数为默认`);
});

document.getElementById("btnDbgGlassReset")?.addEventListener("click", () => {
  resetAllGlassProfiles(true);
  setStatusMsg("已恢复深/浅双套默认光学参数");
});

document.getElementById("btnDbgGlassCopy")?.addEventListener("click", async () => {
  dbgGlassState[dbgGlassEditMode] = readGlassSliders();
  const txt = JSON.stringify({ dark: dbgGlassState.dark, light: dbgGlassState.light }, null, 2);
  try {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      await navigator.clipboard.writeText(txt);
    } else {
      const ta = document.createElement("textarea");
      ta.value = txt;
      document.body.appendChild(ta);
      ta.select();
      document.execCommand("copy");
      ta.remove();
    }
    const btn = document.getElementById("btnDbgGlassCopy");
    if (btn) {
      btn.textContent = "已复制";
      setTimeout(() => { btn.textContent = "复制 JSON"; }, 1400);
    }
    setStatusMsg("已复制深/浅双套光学参数 JSON");
  } catch (_) {
    setStatusMsg("复制光学参数失败", "err");
  }
});

syncGlassProfileButtons();
syncGlassSlotButtons();
if (window.__TAURI__) {
  invoke("get_debug_glass_tuning")?.then((t) => {
    if (t) applyDualGlassState(t);
  }).catch(() => {});
}

const DBG_SLIDER_IDS = [
  "dbg_gem_cur", "dbg_gem_wk", "dbg_gem_rst",
  "dbg_ag_gem_cur", "dbg_ag_gem_wk", "dbg_ag_gem_rst",
  "dbg_ag_cg_cur", "dbg_ag_cg_wk", "dbg_ag_cg_rst",
  "dbg_studio_cur",
];

for (const sid of DBG_SLIDER_IDS) {
  document.getElementById(sid)?.addEventListener("input", () => {
    const vals = readDbgSliders();
    writeDbgSliders(vals);
    const snap = buildMockSnapshot({ vals });
    emitDbgMock(snap, "滑块微调");
  });
}

for (const selId of ["dbg_studio_metric", "dbg_studio_tier"]) {
  document.getElementById(selId)?.addEventListener("change", () => {
    const vals = readDbgSliders();
    const snap = buildMockSnapshot({ vals });
    emitDbgMock(snap, "滑块微调");
  });
}

document.querySelectorAll(".dbg-preset-btn").forEach((btn) => {
  btn.addEventListener("click", async () => {
    const preset = btn.dataset.preset;
    const base = {
      gem_cur: 22, gem_wk: 16, gem_rst: 150,
      ag_gem_cur: 28, ag_gem_wk: 19, ag_gem_rst: 180,
      ag_cg_cur: 14, ag_cg_wk: 10, ag_cg_rst: 210,
      studio_cur: 8, studio_metric: "RPD", studio_tier: "免费层级",
    };

    if (preset === "surge_eta") {
      dbgSpanSecs = 3600;
      dbgPointCount = 12;
      const preVals = { ...base, ag_gem_cur: 55.0, ag_gem_rst: 240 };
      writeDbgSliders(preVals);
      await emitDbgMock(buildMockSnapshot({ vals: preVals, spanSecs: 3600, pointCount: 12, steep: true }), "突增准备");
      setTimeout(async () => {
        const postVals = { ...base, ag_gem_cur: 63.5, ag_gem_rst: 240 };
        writeDbgSliders(postVals);
        await emitDbgMock(
          buildMockSnapshot({ vals: postVals, spanSecs: 3600, pointCount: 13, steep: true, flashIds: ["ag_gem"] }),
          "突增 +8.5% & ETA 见底"
        );
      }, 90);
      return;
    }

    let opts = { vals: base, spanSecs: 7200, pointCount: 14 };
    let label = btn.textContent.trim();

    if (preset === "normal") {
      opts.vals = { ...base, gem_cur: 18, ag_gem_cur: 24, ag_cg_cur: 11 };
    } else if (preset === "warn72") {
      opts.vals = { ...base, ag_gem_cur: 84, ag_gem_wk: 56, gem_cur: 44 };
    } else if (preset === "crit91") {
      opts.vals = { ...base, ag_gem_cur: 91, ag_gem_wk: 64, gem_cur: 52 };
    } else if (preset === "exhausted") {
      opts.vals = { ...base, ag_gem_cur: 100, ag_gem_wk: 75, gem_cur: 64 };
    } else if (preset === "cold") {
      dbgSpanSecs = 300;
      dbgPointCount = 1;
      opts.vals = { ...base, ag_gem_cur: 12 };
      opts.spanSecs = 300;
      opts.pointCount = 1;
    } else if (preset === "ramp18m") {
      dbgSpanSecs = 1080;
      dbgPointCount = 6;
      opts.vals = { ...base, ag_gem_cur: 36 };
      opts.spanSecs = 1080;
      opts.pointCount = 6;
    } else if (preset === "half2h") {
      dbgSpanSecs = 7200;
      dbgPointCount = 14;
      opts.vals = { ...base, ag_gem_cur: 48 };
      opts.spanSecs = 7200;
      opts.pointCount = 14;
    } else if (preset === "full5h") {
      dbgSpanSecs = 18000;
      dbgPointCount = 24;
      opts.vals = { ...base, ag_gem_cur: 62 };
      opts.spanSecs = 18000;
      opts.pointCount = 24;
    } else if (preset === "syncing") {
      opts.status = "syncing";
      opts.statusLabel = "SYNCING";
    } else if (preset === "need_login") {
      opts.status = "need_login";
      opts.statusLabel = "NEED LOGIN";
    }

    writeDbgSliders(opts.vals);
    await emitDbgMock(buildMockSnapshot(opts), label);
  });
});
