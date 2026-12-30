(() => {
  const root = typeof window !== "undefined" ? window : globalThis;

  // 单色矢量图标，随主题自适应纯白/深炭
  const MONO_LOGOS = {
    codex: `<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="var(--mono-icon)" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round">
      <rect x="2" y="3" width="20" height="18" rx="5"/><path d="m6.5 8 4 4-4 4M13 16h4"/>
    </svg>`,
    // 1. Gemini 官方饱满四芒星（去色单色）
    gem: `<svg width="13" height="13" viewBox="0 0 28 28" fill="var(--mono-icon)">
      <path d="M13.2 1.8 Q14 0.5 14.8 1.8 Q17.5 10.5 26.2 13.2 Q27.5 14 26.2 14.8 Q17.5 17.5 14.8 26.2 Q14 27.5 13.2 26.2 Q10.5 17.5 1.8 14.8 Q0.5 14 1.8 13.2 Q10.5 10.5 13.2 1.8 Z"/>
    </svg>`,
    // 2. Antigravity 官方圆润拱形 A 桥（对照图 2）
    ag_gem: `<svg width="13" height="13" viewBox="0 0 24 24" fill="var(--mono-icon)">
      <path d="M12 3.2C8.7 3.2 7.2 7.6 5.4 13.4C4.4 16.5 3.4 18.6 2.8 19.6C2.4 20.3 2.9 21.1 3.7 21.1C5.2 21.1 6.7 19.5 8.1 17.5C9.3 15.8 10.5 14.2 12 14.2C13.5 14.2 14.7 15.8 15.9 17.5C17.3 19.5 18.8 21.1 20.3 21.1C21.1 21.1 21.6 20.3 21.2 19.6C20.6 18.6 19.6 16.5 18.6 13.4C16.8 7.6 15.3 3.2 12 3.2Z"/>
    </svg>`,
    // 3. Claude 官方有机 11 瓣圆头星芒（对照图 3）
    ag_cg: `<svg width="13" height="13" viewBox="0 0 24 24" fill="var(--mono-icon)">
      <g transform="translate(12,12)">
        <circle r="3.4"/>
        <rect x="-1.1" y="-9.6" width="2.2" height="7.5" rx="1.1" transform="rotate(-18)"/>
        <rect x="-1.0" y="-9.0" width="2.0" height="7.0" rx="1.0" transform="rotate(14)"/>
        <rect x="-1.1" y="-9.3" width="2.2" height="7.3" rx="1.1" transform="rotate(44)"/>
        <rect x="-0.95" y="-9.2" width="1.9" height="7.2" rx="0.95" transform="rotate(78)"/>
        <rect x="-1.0" y="-8.6" width="2.0" height="6.6" rx="1.0" transform="rotate(106)"/>
        <rect x="-0.9" y="-9.1" width="1.8" height="7.1" rx="0.9" transform="rotate(138)"/>
        <rect x="-0.95" y="-9.5" width="1.9" height="7.5" rx="0.95" transform="rotate(174)"/>
        <rect x="-1.0" y="-9.0" width="2.0" height="7.0" rx="1.0" transform="rotate(208)"/>
        <rect x="-1.05" y="-9.2" width="2.1" height="7.2" rx="1.05" transform="rotate(238)"/>
        <rect x="-0.95" y="-9.4" width="1.9" height="7.4" rx="0.95" transform="rotate(272)"/>
        <rect x="-1.05" y="-9.0" width="2.1" height="7.0" rx="1.05" transform="rotate(306)"/>
      </g>
    </svg>`,
    // 4. Google AI Studio 官方双斜切圆角水滴块（对照图 4）
    studio: `<svg width="13" height="13" viewBox="0 0 24 24" fill="var(--mono-icon)">
      <path d="M5.2 3.8H18.4C20.2 3.8 21.0 5.9 19.6 7.0L10.4 11.4C7.0 13.0 3.6 10.5 3.6 6.8V5.4C3.6 4.5 4.3 3.8 5.2 3.8Z"/>
      <path d="M18.8 20.2H5.6C3.8 20.2 3.0 18.1 4.4 17.0L13.6 12.6C17.0 11.0 20.4 13.5 20.4 17.2V18.6C20.4 19.5 19.7 20.2 18.8 20.2Z"/>
    </svg>`,
    // 5. WorkBuddy 官方斜向猫耳兜帽剪影（无外框，约 -20° 倾斜，空心脸内含斜向药丸双眼）
    wb: `<svg width="13" height="13" viewBox="0 0 24 24" fill="var(--mono-icon)">
      <g transform="rotate(-20 12 12)">
        <path d="M5.4 18.2C3.8 14.8 4.0 10.2 5.2 6.5C5.8 4.2 7.4 4.2 8.9 5.8Q10.4 7.1 12.0 7.1Q13.6 7.1 15.1 5.8C16.6 4.2 18.2 4.2 18.8 6.5C20.0 10.2 20.2 14.8 18.6 18.2" fill="none" stroke="var(--mono-icon)" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"/>
        <rect x="8.1" y="11.2" width="2.4" height="4.8" rx="1.2" fill="var(--mono-icon)"/>
        <rect x="13.5" y="11.2" width="2.4" height="4.8" rx="1.2" fill="var(--mono-icon)"/>
      </g>
    </svg>`,
  };
  Object.freeze(MONO_LOGOS);
  function logoSvg(id) {
    const key = id === "agy" ? "ag_gem" : id;
    return Object.hasOwn(MONO_LOGOS, key) ? MONO_LOGOS[key] : "";
  }
  function setLogo(el, id) {
    if (el.dataset.logoId === id) return;
    el.innerHTML = logoSvg(id);
    el.dataset.logoId = id;
  }
  root.document?.querySelectorAll("[data-source-logo]").forEach(el => {
    setLogo(el, el.dataset.sourceLogo);
  });

  const invoke = (cmd, args = {}) => root.__TAURI__?.core?.invoke(cmd, args);
  const getWin = () => root.__TAURI__?.window?.getCurrentWindow();
  const listen = (ev, cb) => root.__TAURI__?.event?.listen(ev, cb);
  const listenWin = (ev, cb) => {
    const w = getWin();
    if (w && typeof w.listen === "function") return w.listen(ev, cb);
    return listen(ev, cb);
  };
  const hasTauri = () => Boolean(root.__TAURI__);

  const BRAND_COLORS = Object.freeze({
    gem: Object.freeze({ dark: "#5B9BFF", light: "#2563EB" }),
    ag_gem: Object.freeze({ dark: "#9D7BFF", light: "#7C3AED" }),
    ag_cg: Object.freeze({ dark: "#F06A9E", light: "#DB2777" }),
    wb: Object.freeze({ dark: "#2ED1B2", light: "#0D9488" }),
    codex: Object.freeze({ dark: "#788493", light: "#788493" }),
    studio: Object.freeze({ dark: "#34C78A", light: "#059669" }),
  });

  // 与 src-tauri/src/providers/registry.rs 100% 对齐的首帧内置兜底注册表
  const DEFAULT_PROVIDERS = Object.freeze([
    Object.freeze({
      id: "gem",
      display_name: "Gemini Web",
      short_name: "Gemini",
      order: 1,
      config_key: "show_gemini_web",
      channel_group: "gem",
      quota_primitive: "rolling_window",
      has_weekly_default: true,
      has_insights: true,
      has_forecast: true,
      has_detail_sparkline: false,
      has_model_groups: false,
      supports_work_state: true,
      supports_focus_window: true,
      css_var: "--c-gem",
      default_currency: "USD",
    }),
    Object.freeze({
      id: "ag_gem",
      display_name: "AGY · Gemini",
      short_name: "AG·Gem",
      order: 2,
      config_key: "show_agy",
      channel_group: "agy",
      quota_primitive: "rolling_window",
      has_weekly_default: true,
      has_insights: true,
      has_forecast: true,
      has_detail_sparkline: false,
      has_model_groups: true,
      supports_work_state: true,
      supports_focus_window: true,
      css_var: "--c-aggem",
      default_currency: "USD",
    }),
    Object.freeze({
      id: "ag_cg",
      display_name: "AGY · Claude/GPT",
      short_name: "AG·CG",
      order: 3,
      config_key: "show_agy",
      channel_group: "agy",
      quota_primitive: "rolling_window",
      has_weekly_default: true,
      has_insights: true,
      has_forecast: true,
      has_detail_sparkline: false,
      has_model_groups: true,
      supports_work_state: true,
      supports_focus_window: true,
      css_var: "--c-agcg",
      default_currency: "USD",
    }),
    Object.freeze({
      id: "codex",
      display_name: "Codex",
      short_name: "Codex",
      order: 4,
      config_key: "show_codex",
      channel_group: "codex",
      quota_primitive: "periodic_plan",
      has_weekly_default: true,
      has_insights: true,
      has_forecast: true,
      has_detail_sparkline: true,
      has_model_groups: false,
      supports_work_state: true,
      supports_focus_window: true,
      css_var: "--c-codex",
      default_currency: "USD",
    }),
    Object.freeze({
      id: "studio",
      display_name: "AI Studio",
      short_name: "Studio",
      order: 5,
      config_key: "show_ai_studio",
      channel_group: "studio",
      quota_primitive: "credit_pool",
      has_weekly_default: false,
      has_insights: false,
      has_forecast: false,
      has_detail_sparkline: false,
      has_model_groups: false,
      supports_work_state: false,
      supports_focus_window: true,
      css_var: "--c-studio",
      default_currency: "USD",
    }),
    Object.freeze({
      id: "wb",
      display_name: "WorkBuddy",
      short_name: "WB",
      order: 6,
      config_key: "show_workbuddy",
      channel_group: "wb",
      quota_primitive: "usage_balance",
      has_weekly_default: false,
      has_insights: true,
      has_forecast: true,
      has_detail_sparkline: false,
      has_model_groups: true,
      supports_work_state: true,
      supports_focus_window: true,
      css_var: "--c-wb",
      default_currency: "CNY",
    }),
  ]);

  let activeProviders = DEFAULT_PROVIDERS;
  let providerMap = new Map(activeProviders.map(p => [p.id, p]));
  let registrySyncPromise = null;

  function applyProviderRegistry(list) {
    if (!Array.isArray(list) || list.length === 0) return false;
    const valid = list.filter(p => p && typeof p.id === "string" && p.id.length > 0);
    if (valid.length === 0) return false;
    activeProviders = Object.freeze(valid.map(p => Object.freeze({ ...p })));
    providerMap = new Map(activeProviders.map(p => [p.id, p]));
    return true;
  }

  function getProviders() {
    return activeProviders;
  }

  function getProvider(id) {
    return providerMap.get(id) || null;
  }

  function listProviders(predicate) {
    return typeof predicate === "function" ? activeProviders.filter(predicate) : activeProviders.slice();
  }

  function providerLabel(id, fallback = "") {
    return getProvider(id)?.display_name || fallback || id || "";
  }

  function providerShort(id, fallback = "") {
    return getProvider(id)?.short_name || fallback || id || "";
  }

  function providerColorVar(id, fallback = "") {
    const v = getProvider(id)?.css_var;
    return v ? `var(${v})` : (fallback || "");
  }

  function providerHasInsights(id) {
    return Boolean(getProvider(id)?.has_insights);
  }

  function providerConfigKey(id) {
    return getProvider(id)?.config_key || "";
  }

  function isValidSource(id) {
    return providerMap.has(id);
  }

  function isValidInsightsPool(id) {
    return providerHasInsights(id);
  }

  function syncProviderRegistry() {
    if (typeof root === "undefined" || !root.__TAURI__?.core?.invoke) {
      return Promise.resolve(activeProviders);
    }
    if (registrySyncPromise) return registrySyncPromise;
    registrySyncPromise = Promise.resolve(invoke("get_provider_registry"))
      .then(list => {
        applyProviderRegistry(list);
        return activeProviders;
      })
      .catch(() => activeProviders);
    return registrySyncPromise;
  }

  // 16 个高区分度、色相交错的模型调色板（避免相邻颜色过于接近）
  const MODEL_PALETTE_DARK = Object.freeze([
    "#5B9BFF",
    "#FB923C",
    "#2ED1B2",
    "#A78BFA",
    "#FACC15",
    "#F472B6",
    "#4ADE80",
    "#38BDF8",
    "#F87171",
    "#A3E635",
    "#818CF8",
    "#FBBF24",
    "#E879F9",
    "#22D3EE",
    "#FB7185",
    "#FDBA74",
  ]);

  const MODEL_PALETTE_LIGHT = Object.freeze([
    "#2563EB",
    "#EA580C",
    "#0D9488",
    "#7C3AED",
    "#CA8A04",
    "#DB2777",
    "#16A34A",
    "#0284C7",
    "#DC2626",
    "#65A30D",
    "#4F46E5",
    "#D97706",
    "#C026D3",
    "#0891B2",
    "#E11D48",
    "#C2410C",
  ]);

  function isLightTheme() {
    if (typeof document === "undefined" || !document.body) return false;
    return (
      document.body.classList.contains("native-light")
      || document.body.classList.contains("lg-light")
    );
  }

  function getBrandColor(id, isLight = isLightTheme()) {
    const entry = BRAND_COLORS[id];
    if (!entry) return isLight ? BRAND_COLORS.gem.light : BRAND_COLORS.gem.dark;
    return isLight ? entry.light : entry.dark;
  }

  function getModelColor(index, isLight = isLightTheme()) {
    const idx = Math.max(0, Math.floor(Number(index) || 0));
    const palette = isLight ? MODEL_PALETTE_LIGHT : MODEL_PALETTE_DARK;
    if (idx < palette.length) {
      return palette[idx];
    }
    const extra = idx - palette.length;
    const hue = (extra * 137.508 + 23) % 360;
    const sat = isLight ? 74 : 82;
    const lit = isLight ? 40 : 68;
    return `hsl(${hue.toFixed(1)}, ${sat}%, ${lit}%)`;
  }

  function eventMatchesHotkey(e, hotkeyStr) {
    if (!e || !hotkeyStr) return false;
    const parts = String(hotkeyStr)
      .split("+")
      .map((s) => s.trim().toLowerCase())
      .filter(Boolean);
    if (parts.length === 0) return false;
    const wantCtrl = parts.includes("ctrl") || parts.includes("control");
    const wantAlt = parts.includes("alt");
    const wantShift = parts.includes("shift");
    const wantMeta = parts.includes("meta");
    if (
      Boolean(e.ctrlKey) !== wantCtrl
      || Boolean(e.altKey) !== wantAlt
      || Boolean(e.shiftKey) !== wantShift
      || Boolean(e.metaKey) !== wantMeta
    ) {
      return false;
    }
    const targetKey = parts.find(
      (p) => !["ctrl", "control", "alt", "shift", "meta"].includes(p)
    );
    if (!targetKey) return false;
    const evKey = e.key === " " ? "space" : (e.key || "").toLowerCase();
    if (evKey === targetKey) return true;
    if (targetKey.length === 1 && e.code && e.code.toLowerCase() === `key${targetKey}`) {
      return true;
    }
    if (targetKey.length === 1 && e.code && e.code.toLowerCase() === `digit${targetKey}`) {
      return true;
    }
    return false;
  }

  function bindScreenshotHotkey(opts = {}) {
    const target = opts.target || (typeof window !== "undefined" ? window : null);
    if (!target || typeof target.addEventListener !== "function") {
      return () => {};
    }
    let takingShot = false;
    const handler = async (e) => {
      if (typeof opts.isRecording === "function" && opts.isRecording()) return;
      const hk =
        (typeof opts.getHotkey === "function" ? opts.getHotkey() : opts.hotkey)
        || "Ctrl+Shift+S";
      if (!eventMatchesHotkey(e, hk)) return;
      if (typeof e.preventDefault === "function") e.preventDefault();
      if (typeof e.stopPropagation === "function") e.stopPropagation();
      if (!hasTauri() || takingShot) return;
      takingShot = true;
      const glass = typeof opts.getGlass === "function" ? opts.getGlass() : opts.glass;
      glass?.setTakingShot?.(true);
      try {
        if (typeof opts.onBeforeCapture === "function") {
          await opts.onBeforeCapture();
        }
        const res = await invoke("take_screenshot");
        if (typeof opts.onCaptured === "function") {
          await opts.onCaptured(res);
        }
      } catch (err) {
        if (typeof opts.onError === "function") {
          opts.onError(err);
        }
      } finally {
        takingShot = false;
        glass?.setTakingShot?.(false);
      }
    };
    target.addEventListener("keydown", handler);
    return () => {
      if (typeof target.removeEventListener === "function") {
        target.removeEventListener("keydown", handler);
      }
    };
  }

  function bindThemeSync(opts = {}) {
    const unsubs = [];
    if (hasTauri()) {
      const onConfigCb = typeof opts.onConfig === "function" ? opts.onConfig : null;
      const u = listen("config-updated", (e) => {
        const payload = e?.payload;
        if (payload && typeof payload === "object") {
          if (payload.currency || payload.currency_mode || payload.source_currencies) {
            setCurrencyState(payload.currency, undefined, {
              currencyMode: payload.currency_mode,
              sourceCurrencies: payload.source_currencies,
            });
          }
        }
        if (onConfigCb) onConfigCb(payload, e);
      });
      if (u) unsubs.push(u);
      if (typeof opts.onMaterial === "function") {
        const u = listen("material-changed", (e) => {
          if (e?.payload) opts.onMaterial(e.payload, e);
        });
        if (u) unsubs.push(u);
      }
    }
    if (
      typeof opts.onTheme === "function"
      && typeof window !== "undefined"
      && typeof window.addEventListener === "function"
    ) {
      const handler = (e) => opts.onTheme(e?.detail || {}, e);
      window.addEventListener("lg-theme-changed", handler);
      unsubs.push(() => window.removeEventListener("lg-theme-changed", handler));
    }
    return () => {
      for (const u of unsubs) {
        try {
          if (typeof u === "function") {
            u();
          } else if (u && typeof u.then === "function") {
            u.then((fn) => {
              if (typeof fn === "function") fn();
            }).catch(() => {});
          }
        } catch (_) {}
      }
    };
  }

  const DEFAULT_FX_RATES = Object.freeze({ USD: 1.0, CNY: 7.25, JPY: 155.0 });
  const SUPPORTED_CURRENCIES = Object.freeze([
    Object.freeze({ code: "USD", symbol: "$", label: "美元 ($)", shortLabel: "USD ($)" }),
    Object.freeze({ code: "CNY", symbol: "¥", label: "人民币 (¥)", shortLabel: "CNY (¥)" }),
    Object.freeze({ code: "JPY", symbol: "JP¥", label: "日元 (JP¥)", shortLabel: "JPY (JP¥)" }),
  ]);
  const DEFAULT_SOURCE_CURRENCIES = Object.freeze({
    ag_gem: "USD",
    ag_cg: "USD",
    gem: "USD",
    wb: "CNY",
  });
  const currencyState = {
    currency: "USD",
    currencyMode: "auto",
    sourceCurrencies: { ...DEFAULT_SOURCE_CURRENCIES },
    fxRates: { ...DEFAULT_FX_RATES },
  };

  function normalizeCurrency(cur) {
    const c = String(cur || "USD").trim().toUpperCase();
    return (c === "CNY" || c === "JPY") ? c : "USD";
  }

  function normalizeCurrencyMode(mode) {
    return String(mode || "auto").trim().toLowerCase() === "unified" ? "unified" : "auto";
  }

  function resolveCurrencyForPool(pool) {
    if (!pool || pool === "all" || currencyState.currencyMode !== "auto") {
      return currencyState.currency;
    }
    const key = pool === "wb" ? "wb" : (currencyState.sourceCurrencies[pool] ? pool : "ag_gem");
    return normalizeCurrency(currencyState.sourceCurrencies[key] || currencyState.currency);
  }

  function setCurrencyState(currency, fxRates, extra = {}) {
    let changed = false;
    if (currency !== undefined && currency !== null) {
      const nextCur = normalizeCurrency(currency);
      if (nextCur !== currencyState.currency) {
        currencyState.currency = nextCur;
        changed = true;
      }
    }
    if (extra && typeof extra === "object") {
      if (extra.currencyMode !== undefined && extra.currencyMode !== null) {
        const nextMode = normalizeCurrencyMode(extra.currencyMode);
        if (nextMode !== currencyState.currencyMode) {
          currencyState.currencyMode = nextMode;
          changed = true;
        }
      }
      if (extra.sourceCurrencies && typeof extra.sourceCurrencies === "object") {
        for (const k of ["ag_gem", "ag_cg", "gem", "wb"]) {
          if (extra.sourceCurrencies[k] !== undefined && extra.sourceCurrencies[k] !== null) {
            const nc = normalizeCurrency(extra.sourceCurrencies[k]);
            if (currencyState.sourceCurrencies[k] !== nc) {
              currencyState.sourceCurrencies[k] = nc;
              changed = true;
            }
          }
        }
      }
    }
    if (fxRates && typeof fxRates === "object") {
      for (const k of ["USD", "CNY", "JPY"]) {
        const val = Number(fxRates[k]);
        if (Number.isFinite(val) && val > 0 && currencyState.fxRates[k] !== val) {
          currencyState.fxRates[k] = val;
          changed = true;
        }
      }
    }
    if (changed && typeof window !== "undefined" && typeof window.dispatchEvent === "function" && typeof CustomEvent === "function") {
      window.dispatchEvent(new CustomEvent("lq-currency-changed", { detail: getCurrencyState() }));
    }
    return getCurrencyState();
  }

  function getCurrencyState() {
    return {
      currency: currencyState.currency,
      currencyMode: currencyState.currencyMode,
      sourceCurrencies: { ...currencyState.sourceCurrencies },
      fxRates: { ...currencyState.fxRates },
    };
  }

  function currencySymbol(curOrOpts) {
    let cur = curOrOpts;
    if (curOrOpts && typeof curOrOpts === "object") {
      cur = curOrOpts.currency || (curOrOpts.pool ? resolveCurrencyForPool(curOrOpts.pool) : currencyState.currency);
    }
    const c = normalizeCurrency(cur || currencyState.currency);
    if (c === "CNY") return "¥";
    if (c === "JPY") return "JP¥";
    return "$";
  }

  function convertUsd(usd, curOrOpts) {
    let cur = curOrOpts;
    if (curOrOpts && typeof curOrOpts === "object") {
      cur = curOrOpts.currency || (curOrOpts.pool ? resolveCurrencyForPool(curOrOpts.pool) : currencyState.currency);
    }
    const c = normalizeCurrency(cur || currencyState.currency);
    const rate = Number(currencyState.fxRates[c] || DEFAULT_FX_RATES[c] || 1.0);
    return Number(usd || 0) * rate;
  }

  function cnyToUsd(cny) {
    const cnyRate = Number(currencyState.fxRates.CNY || DEFAULT_FX_RATES.CNY);
    return cnyRate > 0 ? Number(cny || 0) / cnyRate : 0;
  }

  const VENDOR_ORDER = Object.freeze([
    "Anthropic",
    "OpenAI",
    "Google",
    "DeepSeek",
    "GLM",
    "MiniMax",
    "Kimi",
    "混元",
    "Qwen",
    "xAI",
    "Meta",
    "Mistral",
    "其他",
  ]);

  function classifyModelVendor(modelId, displayName) {
    const hay = `${modelId || ""} ${displayName || ""}`.toLowerCase();
    if (hay.includes("claude") || hay.includes("sonnet") || hay.includes("opus") || hay.includes("haiku")) return "Anthropic";
    if (/\bgpt\b|gpt-|openai|\bo1\b|\bo3\b|\bo4\b|codex/.test(hay)) return "OpenAI";
    if (hay.includes("gemini") || hay.includes("gemma") || hay.includes("neon") || hay.includes("carbon") || hay.includes("helium") || hay.includes("hydrogen")) return "Google";
    if (hay.includes("deepseek")) return "DeepSeek";
    if (hay.includes("glm") || hay.includes("zhipu")) return "GLM";
    if (hay.includes("minimax")) return "MiniMax";
    if (hay.includes("kimi") || hay.includes("moonshot")) return "Kimi";
    if (hay.includes("hunyuan") || hay.includes("hy4") || hay.includes("hy-")) return "混元";
    if (hay.includes("qwen") || hay.includes("tongyi")) return "Qwen";
    if (hay.includes("grok") || hay.includes("xai")) return "xAI";
    if (hay.includes("llama") || hay.includes("meta-")) return "Meta";
    if (hay.includes("mistral") || hay.includes("mixtral")) return "Mistral";
    return "其他";
  }

  function formatMoney(usd, opts = {}) {
    const resolvedCur = opts.currency || (opts.pool ? resolveCurrencyForPool(opts.pool) : currencyState.currency);
    const cur = normalizeCurrency(resolvedCur);
    const sym = currencySymbol(cur);
    const val = convertUsd(usd, cur);
    const suffix = opts.unitSuffix || "";
    if (!Number.isFinite(val) || val <= 0) {
      const zeroD = cur === "JPY" ? (opts.jpyZeroDecimals ?? 0) : (opts.zeroDecimals ?? opts.decimals ?? 2);
      return `${sym}${(0).toFixed(zeroD)}${suffix}`;
    }
    let d;
    if (opts.decimals !== undefined) {
      d = cur === "JPY" ? (opts.jpyDecimals ?? (val < 1 ? 2 : 0)) : opts.decimals;
    } else if (cur === "JPY") {
      d = val < 1 ? 3 : (val < 10 ? 2 : 0);
    } else {
      d = val < 0.01 ? 4 : 2;
    }
    return `${sym}${val.toFixed(d)}${suffix}`;
  }

  function applyWindowMaterial(mat, glassInstance, opts = {}) {
    const m = mat || "liquid_glass";
    const g = glassInstance !== undefined ? glassInstance : root.glass;
    g?.setNativeBackdrop?.(m !== "liquid_glass", m);
    if (typeof opts.onAfter === "function") {
      opts.onAfter(m);
    }
    return m;
  }

  function sortWbPackagesByExpire(packages) {
    return (Array.isArray(packages) ? packages : [])
      .filter((p) => Number(p?.total || 0) > 0)
      .slice()
      .sort((a, b) => {
        const ea = Number(a?.reset_at || a?.expire_at || 0);
        const eb = Number(b?.reset_at || b?.expire_at || 0);
        if (ea > 0 && eb > 0) return ea - eb;
        if (ea > 0) return -1;
        if (eb > 0) return 1;
        return 0;
      });
  }

  // 与后端 format_reset_countdown 一致：按绝对时间戳向下取整，<60s 显示 <1m
  function formatResetCountdown(tsSec, fallbackStr, nowMs = Date.now()) {
    const ts = Number(tsSec);
    if (Number.isFinite(ts) && ts > 0) {
      const nowSec = nowMs / 1000;
      const diffSecs = Math.floor(Math.max(0, ts - nowSec));
      if (diffSecs < 60) return "<1m";
      const totalMins = Math.floor(diffSecs / 60);
      if (totalMins < 60) return `${totalMins}m`;
      if (totalMins < 24 * 60) {
        const h = Math.floor(totalMins / 60);
        const m = totalMins % 60;
        return `${h}h ${String(m).padStart(2, "0")}m`;
      }
      const d = Math.floor(totalMins / (24 * 60));
      const h = Math.floor((totalMins % (24 * 60)) / 60);
      return `${d}d ${h}h`;
    }
    const fb = String(fallbackStr ?? "").trim();
    return fb || "—";
  }

  // 工作池卡片单倒计时位：5h / 7d 均未到期时谁先重置优先显示谁，仅其一有效时显示有效项
  function pickSoonestResetWindow(qm, poolId, nowMs = Date.now()) {
    const nowSec = nowMs / 1000;
    const curReset = formatResetCountdown(qm?.curResetTs, qm?.curReset, nowMs);
    const wkReset = formatResetCountdown(qm?.wkResetTs, qm?.wkReset, nowMs);
    const curAllowed = !(poolId === "codex" && qm?.cur == null);
    const wkAllowed = !(poolId === "codex" && qm?.wk == null);
    const curTs = Number(qm?.curResetTs);
    const wkTs = Number(qm?.wkResetTs);
    const curValid = curAllowed && Number.isFinite(curTs) && curTs > nowSec;
    const wkValid = wkAllowed && Number.isFinite(wkTs) && wkTs > nowSec;

    if (curValid && wkValid) {
      return wkTs < curTs
        ? { kind: "wk", label: "7d", countdown: wkReset, text: `7d ${wkReset}` }
        : { kind: "cur", label: "5h", countdown: curReset, text: `5h ${curReset}` };
    }
    if (wkValid) {
      return { kind: "wk", label: "7d", countdown: wkReset, text: `7d ${wkReset}` };
    }
    if (curValid) {
      return { kind: "cur", label: "5h", countdown: curReset, text: `5h ${curReset}` };
    }
    if (poolId === "codex" && qm?.cur == null) {
      return qm?.wk == null
        ? { kind: "none", label: "", countdown: "", text: "本机记录" }
        : { kind: "wk", label: "7d", countdown: wkReset, text: `7d ${wkReset}` };
    }
    if (curAllowed && curReset && curReset !== "—") {
      return { kind: "cur", label: "5h", countdown: curReset, text: `5h ${curReset}` };
    }
    if (wkAllowed && wkReset && wkReset !== "—") {
      return { kind: "wk", label: "7d", countdown: wkReset, text: `7d ${wkReset}` };
    }
    return { kind: "cur", label: "5h", countdown: curReset, text: `5h ${curReset}` };
  }

  root.applyWindowMaterial = applyWindowMaterial;
  root.sortWbPackagesByExpire = sortWbPackagesByExpire;
  root.formatResetCountdown = formatResetCountdown;
  root.pickSoonestResetWindow = pickSoonestResetWindow;

  root.LQCommon = Object.freeze({
    MONO_LOGOS, logoSvg, setLogo,
    invoke,
    getWin,
    listen,
    listenWin,
    hasTauri,
    BRAND_COLORS,
    MODEL_PALETTE_DARK,
    MODEL_PALETTE_LIGHT,
    isLightTheme,
    getBrandColor,
    getModelColor,
    eventMatchesHotkey,
    bindScreenshotHotkey,
    bindThemeSync,
    applyWindowMaterial,
    sortWbPackagesByExpire,
    formatResetCountdown,
    pickSoonestResetWindow,
    SUPPORTED_CURRENCIES,
    resolveCurrencyForPool,
    setCurrencyState,
    getCurrencyState,
    currencySymbol,
    convertUsd,
    cnyToUsd,
    formatMoney,
    VENDOR_ORDER,
    classifyModelVendor,
    DEFAULT_PROVIDERS,
    getProviders,
    getProvider,
    listProviders,
    providerLabel,
    providerShort,
    providerColorVar,
    providerHasInsights,
    providerConfigKey,
    isValidSource,
    isValidInsightsPool,
    syncProviderRegistry,
  });
})();
