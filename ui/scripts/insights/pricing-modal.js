/* ==================== 定价 / 费率弹窗与官方源状态（pricing-modal.js） ==================== */

const RATE_ATTN_TOAST_KEY = "lq_rate_attn_toast_v1";
const RATE_ATTN_THROTTLE_MS = 86_400_000;

function formatOfficialSourceStatusText(src) {
  if (!src || src.pending) return { txt: "待同步", cls: "" };
  if (src.ok) {
    if (src.healed_via) {
      return { txt: "已自动迁址", cls: "var(--c-ok-txt)" };
    }
    return { txt: `✓ ${Number(src.models_count || 0)}`, cls: "var(--c-ok-txt)" };
  }
  const kind = String(src.status_kind || "");
  if (kind === "not_found") {
    const code = Number(src.http_status || 404);
    return { txt: `地址失效(${code})`, cls: "var(--c-warn-txt)" };
  }
  if (kind === "empty_parse") {
    return { txt: "疑似改版(0条)", cls: "var(--c-warn-txt)" };
  }
  if (kind === "network_error") {
    return { txt: "临时断网", cls: "var(--text-3)" };
  }
  return { txt: src.models_count ? "缓存" : "备用", cls: "var(--c-warn-txt)" };
}

function updateRatesAttentionBadge(pricing, allowToast = true) {
  const sources = Array.isArray(pricing?.official_sources) ? pricing.official_sources : [];
  const attnSources = sources.filter((s) => s && s.needs_attention === true);
  const btn = document.getElementById("btnRates");
  if (btn) {
    btn.classList.toggle("has-warn", attnSources.length > 0);
    btn.title = attnSources.length > 0
      ? `${attnSources.map((s) => s.name || s.provider).join("、")} 官方定价页可能已改版或迁移，暂用上次缓存`
      : "查看参考费率与汇率";
  }
  if (!allowToast || attnSources.length === 0) return;
  const sig = attnSources.map((s) => String(s.provider || s.name || "")).sort().join(",");
  const nowMs = Date.now();
  try {
    const raw = localStorage.getItem(RATE_ATTN_TOAST_KEY);
    if (raw) {
      const prev = JSON.parse(raw);
      if (prev && prev.sig === sig && (nowMs - Number(prev.ts || 0)) < RATE_ATTN_THROTTLE_MS) {
        return;
      }
    }
    localStorage.setItem(RATE_ATTN_TOAST_KEY, JSON.stringify({ sig, ts: nowMs }));
  } catch (_) {}
  const names = attnSources.map((s) => s.name || s.provider).filter(Boolean).join("、");
  if (typeof showToast === "function" && names) {
    showToast(`${names} 官方定价页可能已改版或迁移，暂用上次缓存`);
  }
}

function renderPricingModal(pricing) {
  if (!pricing) return;
  latestPricing = pricing;
  if (pricing.fx_rates) {
    setCurrencyState(undefined, pricing.fx_rates);
  }
  const curState = getCurrencyState();
  const activeRatePill = curState.currencyMode === "auto" ? "AUTO" : curState.currency;
  document.querySelectorAll("#rateCurrencyTabs .seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.ratecur === activeRatePill);
  });
  document.querySelectorAll("#rateModalSubTabs .seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.ratesub === rateModalSubTab);
  });
  document.querySelectorAll("#rateFxBaseTabs .seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.fxbase === rateFxBaseCur);
  });
  const apiPane = document.getElementById("rateApiPane");
  const packPane = document.getElementById("ratePackPane");
  const fxPane = document.getElementById("rateFxPane");
  if (apiPane) apiPane.style.display = rateModalSubTab === "api" ? "" : "none";
  if (packPane) packPane.style.display = rateModalSubTab === "packs" ? "" : "none";
  if (fxPane) fxPane.style.display = rateModalSubTab === "fx" ? "" : "none";

  const metaEl = document.getElementById("rateMetaTxt");
  if (metaEl) {
    if (rateModalSubTab === "fx") {
      const fxUpd = pricing.fx_updated_at > 0
        ? new Date(pricing.fx_updated_at * 1000).toLocaleString()
        : "内置兜底";
      metaEl.textContent = `${pricing.fx_source || "内置参考汇率"} · 更新于 ${fxUpd}`;
    } else if (rateModalSubTab === "packs") {
      const packsList = Array.isArray(pricing.credit_packs) ? pricing.credit_packs : [];
      const firstDate = packsList.map((p) => String(p.updated_at || "").trim()).find(Boolean) || "内置基准";
      metaEl.textContent = `平台官方积分包基准 · 核对于 ${firstDate}`;
    } else {
      const upd = pricing.updated_at > 0
        ? new Date(pricing.updated_at * 1000).toLocaleString()
        : "内置参考单价";
      const hasOfficialOk = Array.isArray(pricing.official_sources) && pricing.official_sources.some((s) => s && s.ok);
      const shortSrc = hasOfficialOk ? "官方优先" : "聚合参考";
      metaEl.textContent = `${shortSrc} · 更新于 ${upd}`;
      metaEl.title = `${pricing.source || "LiteLLM"} · 更新于 ${upd}`;
    }
  }
  const footLinks = document.getElementById("rateFootLinks");
  const footHint = document.getElementById("rateFootHint");
  if (footLinks) {
    if (rateModalSubTab === "packs") {
      const firstUrl = (Array.isArray(pricing.credit_packs) ? pricing.credit_packs : [])
        .map((p) => String(p.source_url || "").trim())
        .find(Boolean) || "https://www.workbuddy.ai/";
      footLinks.innerHTML = `<button type="button" class="tool-btn" data-ext-url="${esc(firstUrl)}">WorkBuddy 官方计费说明</button>`;
      if (footHint) footHint.textContent = "每平台仅列 1 行标准加量包";
    } else if (rateModalSubTab === "fx") {
      footLinks.innerHTML = `<button type="button" class="tool-btn" data-ext-url="https://www.exchangerate-api.com/">ExchangeRate-API (open.er-api.com)</button>`;
      if (footHint) footHint.textContent = "实时汇率失败时保留上次成功值";
    } else {
      const sources = pricing.official_sources || [];
      const qwenCurKey = String(pricing.qwen_region || "beijing");
      const qwenRegionTables = pricing.qwen_region_tables || {};
      const qwenRegionLbl = qwenRegionTables[qwenCurKey]?.label || "北京";
      const offList = [
        ["google","Google","https://aistudio.google.com/docs/pricing"],
        ["openai","OpenAI","https://developers.openai.com/api/docs/pricing"],
        ["anthropic","Anthropic","https://platform.claude.com/docs/en/about-claude/pricing"],
        ["bigmodel","智谱国内","https://docs.bigmodel.cn/cn/guide/start/pricing"],
        ["zai","Z.AI 国际","https://docs.z.ai/guides/overview/pricing"],
        ["deepseek","DeepSeek","https://api-docs.deepseek.com/zh-cn/quick_start/pricing"],
        ["minimax","MiniMax","https://platform.minimax.cn/docs/pricing/overview"],
        ["kimi","Kimi","https://platform.kimi.com/docs/pricing/chat"],
        ["qwen",`千问(${qwenRegionLbl})`,"https://platform.qianwenai.com/docs/developer-guides/getting-started/model-prices"],
        ["ark","火山方舟","https://ark.volcengine.com/region:cn-beijing/docs/model-pricing"],
        ["xai","xAI","https://docs.grok.com/developers/models"],
      ].map(([provider,name,url]) => {
        const s = sources.find(x=>x.provider===provider || x.url===url);
        return {...s,provider,name: provider === "qwen" ? name : (s?.name || name),url,pending:!s};
      });
      const offButtons = offList.map((src) => {
        const shortName = String(src.name || "官方定价").replace(/\s*官方定价$/, "").replace(/\s*定价$/, "");
        const stInfo = formatOfficialSourceStatusText(src);
        const healedTip = src.healed_via ? `已通过 ${src.healed_via} 自动迁址` : "";
        const tip = src.ok
          ? (healedTip || `正常（${Number(src.models_count || 0)} 条）`)
          : (src.fallback_note || "官方定价获取失败，当前使用后续聚合/内置参考价");
        const badge = src.pending
          ? ` · 待同步`
          : `<span style="color:${stInfo.cls};margin-left:3px;" title="${esc(tip)}">${esc(stInfo.txt)}</span>`;
        return `<button type="button" class="tool-btn" data-ext-url="${esc(src.url || "https://aistudio.google.com/docs/pricing")}">${esc(shortName)}${badge}</button>`;
      });
      footLinks.innerHTML = [
        ...offButtons,
        `<button type="button" class="tool-btn" style="opacity:0.78;" data-ext-url="https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json">LiteLLM</button>`,
        `<button type="button" class="tool-btn" style="opacity:0.78;" data-ext-url="https://openrouter.ai/models">OpenRouter</button>`,
      ].join("");
      if (footHint) {
        footHint.textContent = "每百万 Token · 官方优先";
        footHint.style.whiteSpace = "nowrap";
        footHint.style.flexShrink = "0";
      }
      const qwenWrap = document.getElementById("qwenRegionWrap");
      const qwenTabs = document.getElementById("qwenRegionTabs");
      if (qwenWrap && qwenTabs) {
        const entries = Object.entries(qwenRegionTables);
        if (entries.length > 0) {
          const order = { beijing: 0, singapore: 1, virginia: 2, frankfurt: 3, global: 4 };
          entries.sort((a, b) => (order[a[0]] ?? 9) - (order[b[0]] ?? 9));
          qwenWrap.style.display = "inline-flex";
          qwenTabs.innerHTML = entries.map(([k, v]) => {
            const lbl = String(v?.label || k);
            const active = k === qwenCurKey ? " active" : "";
            return `<button type="button" class="seg-btn${active}" data-qwenreg="${esc(k)}" style="height:18px;padding:0 6px;font-size:9.5px;">${esc(lbl)}</button>`;
          }).join("");
        } else {
          qwenWrap.style.display = "none";
          qwenTabs.innerHTML = "";
        }
      }
    }
  }

  const rawList = Array.isArray(pricing.prices) ? [...pricing.prices] : [];
  for (const [key,rates] of Object.entries(pricing.tables?.openai?.rates||{})) {
    const [id,tier,context]=key.split("|");
    if (!context || (tier==="standard" && context==="short")) continue;
    const suffix=[tier==="standard"?"标准":tier.toUpperCase(),context==="long"?"长上下文":"短上下文"].join(" · ");
    rawList.push({model_key:key,display_name:id+" · "+suffix,input_per_m:rates[0],cache_read_per_m:rates[1],output_per_m:rates[2]});
  }
  const vendorOrder = VENDOR_ORDER;
  const vendorCounts = new Map();
  rawList.forEach((p) => {
    const v = classifyModelVendor(p.model_key, p.display_name);
    vendorCounts.set(v, (vendorCounts.get(v) || 0) + 1);
  });
  const presentVendors = vendorOrder.filter((v) => (vendorCounts.get(v) || 0) > 0);
  if (rateVendorFilter !== "all" && !presentVendors.includes(rateVendorFilter)) {
    rateVendorFilter = "all";
  }

  const vendorTabsEl = document.getElementById("rateVendorTabs");
  if (vendorTabsEl) {
    vendorTabsEl.innerHTML = [
      `<button type="button" class="seg-btn ${rateVendorFilter === "all" ? "active" : ""}" data-ratevendor="all">全部 (${rawList.length})</button>`,
      ...presentVendors.map((v) => `<button type="button" class="seg-btn ${rateVendorFilter === v ? "active" : ""}" data-ratevendor="${esc(v)}">${esc(v)} (${vendorCounts.get(v) || 0})</button>`),
    ].join("");
  }

  const q = rateFilterText.trim().toLowerCase();
  const list = rawList.filter((p) => {
    if (rateVendorFilter !== "all" && classifyModelVendor(p.model_key, p.display_name) !== rateVendorFilter) return false;
    if (q && !(p.display_name || "").toLowerCase().includes(q) && !(p.model_key || "").toLowerCase().includes(q)) return false;
    return true;
  });

  const tbody = document.getElementById("rateTbody");
  tbody.innerHTML = list.length === 0
    ? `<tr><td colspan="5" style="text-align:center;color:var(--text-muted);padding:18px;">暂无匹配的模型费率</td></tr>`
    : list.map((p) => {
      const vendor = classifyModelVendor(p.model_key, p.display_name);
      const isFree = p.pool === "free";
      const inp = Number(p.input_per_m || 0);
      const cr = Number(p.cache_read_per_m || 0);
      const out = Number(p.output_per_m || 0);
      const hasPrice = inp > 0 || out > 0;
      const cellOrEmpty = (val, dec) => {
        if (isFree) return `<span style="color:var(--c-ok-txt);">免费</span>`;
        if (!hasPrice) return `<span style="color:var(--text-muted);">暂无公开价</span>`;
        return formatMoney(val, { decimals: dec, jpyDecimals: dec >= 3 ? 2 : 1 });
      };
      return `
      <tr>
        <td title="${esc(p.model_key)}">${esc(p.display_name || p.model_key)}</td>
        <td>${esc(vendor)}</td>
        <td>${cellOrEmpty(inp, 2)}</td>
        <td>${cellOrEmpty(cr, 3)}</td>
        <td>${cellOrEmpty(out, 2)}</td>
      </tr>
    `;
    }).join("");

  const packTbody = document.getElementById("ratePackTbody");
  const packs = Array.isArray(pricing.credit_packs) ? pricing.credit_packs : [];
  if (packTbody) {
    packTbody.innerHTML = packs.length === 0
      ? `<tr><td colspan="6" style="text-align:center;color:var(--text-muted);padding:18px;">暂无积分包参考价</td></tr>`
      : packs.map((pk) => {
        const unitUsd = cnyToUsd(pk.unit_price_cny);
        const rulerTag = pk.is_default_ruler ? ` <span class="fit-badge high">默认标尺</span>` : "";
        return `
          <tr>
            <td>${esc(pk.platform || "WorkBuddy")}</td>
            <td>${esc(pk.name || "")}${rulerTag}</td>
            <td>${Number(pk.credits || 0).toLocaleString()}</td>
            <td>¥${Number(pk.price_cny || 0).toFixed(0)}</td>
            <td><b>${formatMoney(unitUsd, { decimals: 4, jpyDecimals: 2 })}</b>/积分</td>
            <td style="color:var(--text-muted);white-space:nowrap;" title="${esc(`${pk.note || ""}${pk.updated_at ? ` · 核对于 ${pk.updated_at}` : ""}`)}">${esc(pk.note || "")}</td>
          </tr>
        `;
      }).join("");
  }
  const fxTbody = document.getElementById("rateFxTbody");
  if (fxTbody) {
    const names = { USD: "美元 (USD)", CNY: "人民币 (CNY)", JPY: "日元 (JPY)" };
    const syms = { USD: "$", CNY: "¥", JPY: "JP¥" };
    const baseRate = Number(curState.fxRates[rateFxBaseCur] || (rateFxBaseCur === "CNY" ? 7.25 : rateFxBaseCur === "JPY" ? 155 : 1));
    const fmtFx = (code, val) => {
      const d = code === "JPY" ? (val < 1 ? 4 : 2) : (val < 0.05 ? 5 : 4);
      return `${syms[code]}${val.toFixed(d)}`;
    };
    const targets = ["USD", "CNY", "JPY"].filter((c) => c !== rateFxBaseCur);
    fxTbody.innerHTML = targets.map((t) => {
      const tRate = Number(curState.fxRates[t] || (t === "CNY" ? 7.25 : t === "JPY" ? 155 : 1));
      const fwd = tRate / baseRate;
      const rev = baseRate / tRate;
      return `
        <tr>
          <td>${names[t]}</td>
          <td><b>1 ${syms[rateFxBaseCur]} = ${fmtFx(t, fwd)}</b></td>
          <td style="color:var(--text-muted);">1 ${syms[t]} = ${fmtFx(rateFxBaseCur, rev)}</td>
        </tr>
      `;
    }).join("");
  }
  const fxNote = document.getElementById("fxMetaNote");
  if (fxNote) {
    const fxUpd = pricing.fx_updated_at > 0
      ? new Date(pricing.fx_updated_at * 1000).toLocaleString()
      : "内置兜底";
    fxNote.textContent = `汇率来源：${pricing.fx_source || "内置参考汇率"} · 最后成功获取：${fxUpd}（若同步失败将保留上次成功汇率）`;
  }
}
