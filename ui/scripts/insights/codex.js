function isCodexReview(id) {
  return /^(?:openai\/)?codex-auto-review(?: · |$)/.test(id || "");
}
// Keep the raw id for reference lookup and history series keys.
function codexLabel(id, peers=[]) {
  if (isCodexReview(id)) return "自动审批";
  const name=String(id).replace(/ · (标准|速度未知|快速|超快)$/,"");
  if (id===name) return name;
  const tier=id.slice(name.length+3);
  const mixed=peers.some(other=>other!==id && other.startsWith(name+" · "));
  if (tier==="快速" || tier==="超快") return name+" · "+(tier==="快速"?"FAST":"ULTRAFAST");
  return mixed ? name+" · "+(tier==="标准"?"标准":"未记录") : name;
}
function codexSource() {
  return latestSnap?.sources?.find((s) => s.id === "codex");
}

// A rolling history filter is always available. Only offer a billing cycle
// if the account actually reports that duration and an unexpired reset.
function codexCycleStart(key, now = Date.now() / 1000) {
  const s = codexSource();
  if (!s || s.stale) return null;
  const weekly = key === "cycle_7d";
  if (!weekly && key !== "cycle_5h") return null;
  const used = weekly ? s.wk : s.cur;
  const label = weekly ? s.wk_label : s.cur_label;
  const end = weekly ? s.wk_reset_ts : s.cur_reset_ts;
  const length = weekly ? 604800 : 18000;
  if (used == null || label !== (weekly ? "Weekly" : "5h") || !Number.isFinite(end)) return null;
  const start=s.cycle_starts?.[weekly?1:0] ?? end-length;
  return end > now && start <= now ? start : null;
}

function syncCodexTab() {
  const s = codexSource();
  const btn = document.getElementById("poolBtnCodex");
  btn.style.display = s ? "" : "none";
  if (!s) {
    latestCodexLocal = null;
    if (activePool === "codex") document.querySelector('#poolTabs [data-pool="all"]').click();
    return;
  }
  btn.title = s.has_data ? "Codex" : (s.error || s.status_hint || "Codex");
}

// Local usage is independent of the account-wide quota returned by app-server.
let latestCodexLocal = null;
let codexRead = null;
let codexReadAt = 0;
let codexWorkRevision = 0;
function codexWorkChanged(before, after) {
  const fields = ["top_state", "running_count", "just_done_count"];
  if (!fields.some(k => before?.[k] !== after?.[k])) return false;
  codexReadAt = 0;
  ++codexWorkRevision;
  return true;
}

function syncCodexView() {
  document.getElementById("appBody").classList.toggle("codex-local", activePool === "codex");
}

async function refreshCodexLocal() {
  if (isWindowHidden || !codexSource() || !["codex", "all"].includes(activePool)) return;
  if (codexRead) {
    await codexRead;
    if (codexReadAt) return;
    if (codexRead) return codexRead;
  }
  if (latestCodexLocal && Date.now() - codexReadAt < 2000) return;
  const revision = codexWorkRevision;
  codexRead = invoke("get_codex_local_summary").then(data => {
    if (revision !== codexWorkRevision) return;
    if (codexSource()) latestCodexLocal = data;
    codexReadAt = Date.now();
  }).catch(() => {
    latestCodexLocal = { error: "本地会话读取失败，请检查 Codex 目录权限" };
  }).finally(() => { codexRead = null; });
  return codexRead;
}

function adaptCodexSlice(winKey, granKey) {
  const summary = latestCodexLocal || {};
  const meta = summary.session_meta_map || {};
  const now = Date.now()/1000;
  const recent = Object.keys(meta).filter(id => !meta[id].review && (meta[id].running || meta[id].done_until > now));
  const active = recent.filter(id => meta[id].running);
  const data = adaptRequestSlice({ ...summary, active_session_ids: active }, winKey, granKey, "codex");
  const calls = data.turn_details;
  const taskCalls=calls.filter(t=>!isCodexReview(t.model_id));
  data.turn_count = taskCalls.every(t => t.turn)
    ? new Set(taskCalls.map(t => t.session_id + ":" + t.turn)).size : null;
  const byId = new Map(data.sessions.map(s => [s.session_id, s]));
  const groups = new Map();
  const short = id => id.slice(-8);
  function rootOf(id) {
    const seen = new Set();
    let root = id;
    while (meta[root]?.parent) {
      if (seen.has(root)) return id;
      seen.add(root);
      root = meta[root].parent;
    }
    return root;
  }
  function instance(id, root) {
    const info = meta[id] || {};
    const s = byId.get("codex:" + id);
    const running = !info.review && Boolean(info.running);
    const done = !info.review && !info.interrupted && info.done_until > now;
    const isRoot = id === root;
    return {
      ...s, pool: "codex", source: "codex", session_id: "codex:" + id, short_id: short(id),
      kind: isRoot ? "main" : "subagent",
      label: isRoot ? "主对话" : info.agent || "子代理",
      last_ts: info.last_ts || s?.last_ts || 0, models: s?.breakdown || [],
      turns: s?.turns || 0, total_tokens: s?.total_tokens || 0,
      work_state: running ? "running" : done ? "just_done" : "idle", is_active: running,
      action_label: running ? "运行中" : done ? "已完成" : "", interrupted: info.interrupted,
    };
  }
  for (const id of new Set([...data.sessions.map(s => s.session_id.slice("codex:".length)), ...recent])) {
    const root = rootOf(id);
    if (!groups.has(root)) groups.set(root, [instance(root, root)]);
    if (id !== root) groups.get(root).push(instance(id, root));
  }
  data.sessions = [...groups].map(([root, instances]) => {
    const main = instances[0];
    const info = meta[root] || {};
    const anyRunning = instances.some(i => i.is_active);
    const done = !main.interrupted && instances.some(i => i.work_state === "just_done");
    const reviewOnly=Boolean(info.review || isCodexReview(info.model));
    const task = {
      ...main, reviewOnly, instances, subagent_count: instances.length - 1, pools_used: ["codex"],
      title: reviewOnly ? "自动审批 · 未关联" : info.title || "Codex · " + short(root), workspace_name: info.workspace_name || "",
      primary_display: reviewOnly ? "系统辅助调用" : info.model || main.primary_display || "Codex",
      is_active: anyRunning, work_state: anyRunning ? "running" : done ? "just_done" : "idle",
      action_label: anyRunning ? "运行中" : done ? "已完成" : "", last_ts: 0,
    };
    for (const key of ["turns", "total_tokens", "input_tokens", "cache_read_tokens", "output_tokens", "equiv_usd", "unpriced"]) {
      task[key] = instances.reduce((sum, i) => sum + (i[key] || 0), 0);
    }
    for (const i of instances) {
      task.last_ts = Math.max(task.last_ts, i.last_ts);
    }
    const prompt = task.input_tokens + task.cache_read_tokens;
    task.cache_hit_pct = prompt ? task.cache_read_tokens / prompt * 100 : 0;
    return task;
  }).sort((a,b) => Number(b.is_active) - Number(a.is_active) || b.last_ts - a.last_ts);
  data.task_count = data.sessions.filter(t=>!t.reviewOnly).length;
  data.has_data ||= data.task_count > 0;
  data.pool_badges = {codex: {total_tokens: data.total_tokens, running_count: active.length, just_done_count: recent.length - active.length}};
  return { ...data, window: winKey, pool: "codex", pool_caps: {}, pool_caps_weekly: {} };
}

const codexEffortNames = {
  none: "关闭", minimal: "最低", low: "低", medium: "中", high: "高", xhigh: "极高", max: "最高",
};
const codexSpeedNames = { standard: "标准", fast: "快速", ultrafast: "超快" };
const codexModeFilter = new Map();

function codexReasoningSummary(model) {
  const count = model.reasoning_count || 0;
  if (!count) return '<span title="本机日志未记录推理 Token">—</span>';
  const partial = count < model.turns;
  const tip = `推理已计入输出。共 ${model.turns} 次调用，${count} 次有记录，合计 ${model.reasoning_tokens.toLocaleString()} Token。`;
  return `<span title="${esc(tip)}">${partial ? "≥" : ""}${fmtTok(model.reasoning_tokens)}</span>`;
}

// 只在已展开、且存在多种配置时显示筛选。筛选只影响明细，保留模型总量。
function codexCallView(calls, key) {
  const mode = t => `${t.effort || "unknown"}/${t.speed || "unknown"}`;
  const groups = new Map();
  for (const call of calls) {
    const id = mode(call);
    if (!groups.has(id)) groups.set(id, []);
    groups.get(id).push(call);
  }
  const hasSpeed = calls.some(t => t.speed==="fast" || t.speed==="ultrafast") || new Set(calls.map(t=>t.speed)).size>1;
  const selected = codexModeFilter.get(key);
  if (!groups.has(selected) || groups.size < 2) codexModeFilter.delete(key);
  const current = codexModeFilter.get(key);
  const turns = groups.get(current) || calls;
  const options = [...groups].map(([id, group]) => {
    const t = group[0];
    const level = codexEffortNames[t.effort] || "强度未知";
    const speed = hasSpeed ? ` · ${codexSpeedNames[t.speed] || "未记录"}` : "";
    return `<option value="${esc(id)}"${current === id ? " selected" : ""}>${esc(level + speed)} (${group.length})</option>`;
  }).join("");
  const filter = groups.size > 1
    ? `<select class="codex-mode" data-codex-mode="${esc(key)}" aria-label="按思考强度和速度筛选本模型的调用">
        <option value="">全部${hasSpeed ? "组合" : "强度"}</option>${options}</select>` : "";
  return { turns, filter, hasSpeed };
}
