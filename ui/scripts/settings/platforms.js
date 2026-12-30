// 平台入口只负责导航和展示，额度、登录与明细沿用现有命令。
const providerMeta = id => window.LQCommon?.getProvider?.(id) || null;
const PLATFORMS = {
  gem: { name: providerMeta("gem")?.display_name || "Gemini Web", toggle: "swGem", config: "show_gemini", channel: "gemini" },
  agy: { name: "Antigravity", toggle: "swAgy", channel: "agy", color: "aggem" },
  studio: { name: providerMeta("studio")?.display_name || "AI Studio", toggle: "swStudio", config: "show_studio", channel: "studio" },
  codex: { name: providerMeta("codex")?.display_name || "Codex", toggle: "swCodex", config: "show_codex", channel: "codex" },
  wb: { name: providerMeta("wb")?.display_name || "WorkBuddy", toggle: "swWorkbuddy", config: "show_workbuddy" },
};
const sourceEl = id => document.getElementById(id);
let sourcePage = "";
let syncProgress = { revision: 0, active: {}, events: [] };
let pendingQuota = false;
let pendingBilling = false;

function platformEnabled(id) {
  return id === "agy" ? currentConfig.show_ag_gemini || currentConfig.show_ag_cg
    : Boolean(currentConfig[PLATFORMS[id].config]);
}

function initPlatforms() {
  let savedPools = { show_ag_gemini: true, show_ag_cg: true };
  for (const [id, meta] of Object.entries(PLATFORMS)) {
    const row = document.createElement("div");
    row.className = "platform-row";
    row.style.setProperty("--platform-color", `var(--c-${meta.color || id})`);
    row.innerHTML = `
      <button class="platform-open" id="open-${id}">
        <span class="source-logo" aria-hidden="true" style="color:var(--platform-color)">${window.LQCommon.logoSvg(id)}</span>
        <span class="src-name">${meta.name}</span>
        <span class="platform-plan" id="plan-${id}"></span>
        <span class="platform-state" id="state-${id}"></span>
        <span class="platform-arrow" aria-hidden="true"></span>
      </button>
      <label class="switch"><input type="checkbox" id="${meta.toggle}" aria-label="启用 ${meta.name}"><span class="slider"></span></label>`;
    sourceEl("platformList").appendChild(row);
    sourceEl("open-" + id).addEventListener("click", () => showSourcePage(id));
    sourceEl(meta.toggle).addEventListener("change", e => {
      const checked = e.target.checked;
      if (id !== "agy") return persistConfigPatch({ [meta.config]: checked });
      if (!checked) {
        const { show_ag_gemini, show_ag_cg } = currentConfig;
        savedPools = { show_ag_gemini, show_ag_cg };
      }
      persistConfigPatch(checked ? savedPools : { show_ag_gemini: false, show_ag_cg: false });
    });
  }
  sourceEl("btnSourceBack").addEventListener("click", () => showSourcePage(""));
  sourceEl("btnSourceLog").addEventListener("click", () => showSourcePage("log"));
  sourceEl("btnRefreshSource").addEventListener("click", () => requestQuota(sourcePage));
  sourceEl("btnCodexRefresh").addEventListener("click", () => requestQuota("codex"));
  sourceEl("btnRefreshAll").addEventListener("click", () => {
    if (Object.keys(SCHED_POOL_META).some(platformEnabled)) requestQuota();
    if (platformEnabled("wb") && wbBillingCache?.logged_in) requestWbRefresh();
  });
  sourceEl("btnWbRefresh").addEventListener("click", requestWbRefresh);
  renderPlatforms();
}

function showSourcePage(id) {
  const previous = sourcePage;
  sourcePage = id;
  sourceEl("sourceHome").hidden = !!id;
  sourceEl("sourceHeading").hidden = sourceEl("sourceContent").hidden = !id;
  sourceEl("sourceHistory").hidden = !id;
  sourceEl("sourceContent").scrollTop = 0;
  const meta = PLATFORMS[id];
  const mark = sourceEl("sourceMark");
  mark.hidden = !meta;
  window.LQCommon.setLogo(mark, meta ? id : "");
  if (meta) mark.style.color = `var(--c-${meta.color || id})`;
  if (!loginState) setStatusMsg("");
  sourceEl("sourceSchedule").hidden = id !== "log";
  sourceEl("sourceDetail").hidden = !PLATFORMS[id];
  sourceEl("sourceTitle").textContent = PLATFORMS[id]?.name || "刷新记录";
  sourceEl("historyTitle").textContent = id === "log" ? "本次运行 · 最近 48 条" : "最近刷新";
  document.querySelectorAll("#sourceDetail [data-for]").forEach(el => {
    el.hidden = !el.dataset.for.split(" ").includes(id);
  });
  sourceEl("sourceNotice").textContent = "";
  renderPlatforms();
  document.querySelector(".tab-body").scrollTop = 0;
  const backTarget = previous === "log" ? "btnSourceLog" : "open-" + previous;
  sourceEl(id ? "btnSourceBack" : backTarget)?.focus({ preventScroll: true });
}

function acceptProgress(progress) {
  // 启动或重开窗口时的轮询响应可能晚于实时事件。
  if (progress && progress.revision > syncProgress.revision) {
    syncProgress = progress;
    updateGeminiSyncUI(lastGemSyncInfo);
  }
  renderPlatforms();
}

function renderStageLog() {
  const log = sourceEl("stageLog");
  const events = sourcePage === "log" ? syncProgress.events
    : syncProgress.events.filter(e => e.source === sourcePage ||
        (sourcePage === "gem" && e.source === "gem_sync")).slice(0, 6);
  log.replaceChildren();
  if (!events.length) log.textContent = "本次运行暂无刷新记录";
  for (const event of events) {
    const row = document.createElement("div");
    const time = document.createElement("time");
    const name = document.createElement("span");
    const label = document.createElement("span");
    time.textContent = fmtSchedClock(event.ts);
    name.textContent = event.source === "gem_sync" ? "Gemini 明细" : PLATFORMS[event.source]?.name;
    label.textContent = event.stage;
    row.append(time, name, label);
    log.appendChild(row);
  }
}

function platformStatus(id, meta) {
  const enabled = platformEnabled(id);
  const { active } = syncProgress;
  const src = lastSnap?.sources?.find(s => id === "agy" ? ["ag_gem", "ag_cg"].includes(s.id) : s.id === id);
  let stage = active[id];
  let label = lastChannels[meta.channel] || "待检测";
  let error = lastChannels[meta.channel + "_err"] || "";
  let plan = src?.has_data ? src.status_hint : "";
  let updated = src?.updated_at;
  let login = "Google 网页登录";
  if (id === "wb") {
    const b = wbBillingCache;
    label = b?.logged_in ? (b.error ? "缓存" : "已直连") : (b?.error ? "已失效" : "未登录");
    error = b?.error || "";
    login = "WorkBuddy 网页登录";
    plan = b?.plan_name;
    updated = b?.updated_at;
    if (wbLoginBusy || lastSchedStatus?.wb_login) {
      stage = ({ opening: "启动登录窗口", waiting: "等待登录", navigating: "打开账单页",
        capturing: "读取账单", calibrating: "读取账单", verifying: "验证登录" })[wbLoginState] || "登录中";
    }
  } else if (id === "codex") {
    const account = label === "已直连" && !error && lastSchedStatus?.codex_account;
    login = account ? "本机 Codex · " + account : "本机 Codex · ChatGPT";
  } else {
    if (id === "agy") {
      plan = lastSnap?.plan_badge;
      if (src?.mode === "cli") login = "官方 agy CLI";
      else if (!src?.mode && currentConfig.prefer_agy_cli) login = "优先检测官方 agy CLI";
    }
    if (!stage && (loginState === "waiting" || (!loginState && lastSchedStatus?.google_login))) stage = "等待 Google 登录";
    if (!stage && id === "gem" && active.gem_sync) stage = "明细 · " + active.gem_sync;
  }
  if (label === "缓存" && isAuthFailureText(error)) label = "需重登";
  if (/登录|重登|失效/.test(label)) plan = "";
  if (!enabled) {
    plan = "";
    label = "未启用";
    if (id !== "gem" || !active.gem_sync) stage = "";
  }
  return { enabled, plan: plan || "", label, stage, updated, login, error };
}

function renderPlatforms() {
  const { active } = syncProgress;
  const quotaBusy = pendingQuota || isSyncing || !!loginState || lastSchedStatus?.google_login ||
    Object.keys(SCHED_POOL_META).some(id => active[id]);
  const wbBusy = pendingBilling || wbLoginBusy || lastSchedStatus?.wb_login || !!active.wb;
  const hasQuota = Object.keys(SCHED_POOL_META).some(platformEnabled);
  const canBill = platformEnabled("wb") && wbBillingCache?.logged_in;
  sourceEl("btnRefreshAll").disabled = (!hasQuota && !canBill) || (hasQuota && quotaBusy) || (canBill && wbBusy);
  sourceEl("btnRefreshSource").disabled = quotaBusy || !PLATFORMS[sourcePage] || !platformEnabled(sourcePage);
  sourceEl("btnCodexRefresh").disabled = quotaBusy || !platformEnabled("codex");
  const busy = sourceEl("codexBusy");
  busy.hidden = !(quotaBusy && platformEnabled("codex"));
  busy.textContent = busy.hidden ? "" : loginState || lastSchedStatus?.google_login ? "登录进行中，结束后可刷新" : "额度同步中，完成后可再次刷新";
  sourceEl("btnWbRefresh").disabled = wbBusy || !canBill;
  sourceEl("btnWbLogin").disabled = wbBusy;
  btnLoginEl.disabled = quotaBusy;
  btnCalEl.disabled = quotaBusy || !["gem", "agy", "studio"].some(platformEnabled);
  const until = lastSchedStatus?.backoff_until_ts || 0;
  const notice = sourceEl("sourceBackoff");
  notice.hidden = !hasQuota || until <= Date.now() / 1000;
  if (!notice.hidden) notice.textContent = "请求受限，额度自动刷新暂停至 " + fmtSchedClock(until);
  for (const [id, meta] of Object.entries(PLATFORMS)) {
    const { enabled, plan, label, stage, updated, login, error } = platformStatus(id, meta);
    sourceEl(meta.toggle).checked = enabled;
    const planEl = sourceEl("plan-" + id);
    planEl.textContent = plan;
    planEl.title = plan;
    const state = sourceEl("state-" + id);
    state.textContent = stage || label;
    state.dataset.kind = stage ? "busy" : !enabled ? "off" : label === "已直连" ? "live"
      : error || /登录|重登|失效|未安装/.test(label) ? "warn" : "";
    if (sourcePage !== id) continue;
    sourceEl("sourceStage").textContent = stage || "";
    sourceEl("sourceLogin").textContent = login;
    sourceEl("sourcePlan").textContent = plan
      ? (label === "已直连" ? "套餐 · " : "上次套餐 · ") + plan : "";
    sourceEl("sourceUpdated").textContent = updated ? "上次成功 " + fmtWbDate(updated) : "暂无成功记录";
    if (["gem", "agy", "studio"].includes(id)) {
      renderGoogleStatus(enabled && !stage ? error : "");
    }
  }
  if (sourcePage === "log") sourceEl("sourceStage").textContent = "";
  if (sourcePage) renderStageLog();
}

async function requestQuota(id) {
  pendingQuota = true;
  sourceEl("sourceNotice").textContent = "";
  renderPlatforms();
  try {
    const snap = await invoke("refresh_quota", id ? { source: id } : {});
    lastSnap = snap || lastSnap;
    if (snap?.channels) lastChannels = snap.channels;
    renderChannels();
    await pollRefreshSchedStatus();
  } catch (err) {
    sourceEl("sourceNotice").textContent = String(err || "额度刷新失败");
  } finally {
    pendingQuota = false;
    renderPlatforms();
  }
}

async function requestWbRefresh() {
  pendingBilling = true;
  wbLoginState = "refreshing";
  applyWbBadge("同步中", "active");
  setWbHint("正在刷新 WorkBuddy 余额…", "info");
  renderPlatforms();
  try {
    wbBillingCache = await invoke("refresh_wb_billing");
    wbLoginState = "";
    renderWbBilling();
  } catch (err) {
    wbLoginState = "error";
    renderWbBilling();
    setWbHint(String(err || "刷新失败"), "err");
    if (!sourcePage) sourceEl("sourceNotice").textContent = "WorkBuddy 刷新失败，请查看平台详情";
  } finally {
    pendingBilling = false;
    renderPlatforms();
  }
}
