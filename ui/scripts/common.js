(() => {
  const root = typeof window !== "undefined" ? window : globalThis;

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
    studio: Object.freeze({ dark: "#34C78A", light: "#059669" }),
  });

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

  root.applyWindowMaterial = applyWindowMaterial;
  root.sortWbPackagesByExpire = sortWbPackagesByExpire;

  root.LQCommon = Object.freeze({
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
  });
})();
