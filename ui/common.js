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
      if (typeof opts.onConfig === "function") {
        const u = listen("config-updated", (e) => opts.onConfig(e?.payload, e));
        if (u) unsubs.push(u);
      }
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
  });
})();
