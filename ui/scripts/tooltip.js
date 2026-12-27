/* LiquidQuota 全站唯一公共 Tooltip 引擎（DOM 接管 + 图表避让定位 + 主浮窗原生穿透桥） */
(function (global) {
  "use strict";

  const SHOW_DELAY_MS = 180;

  function detectTheme() {
    const b = global.document && global.document.body;
    if (!b || !b.classList) return "dark";
    if (
      b.classList.contains("lg-light")
      || b.classList.contains("native-light")
      || b.dataset?.theme === "light"
    ) {
      return "light";
    }
    return "dark";
  }

  function findTipTarget(node) {
    let cur = node;
    while (cur && cur.nodeType === 1) {
      const tip = cur.getAttribute("data-tip");
      if (tip && tip.trim()) return cur;
      const nativeTitle = cur.getAttribute("title");
      if (nativeTitle && nativeTitle.trim()) return cur;
      const savedTitle = cur.getAttribute("data-lq-title");
      if (savedTitle && savedTitle.trim()) return cur;
      cur = cur.parentElement;
    }
    return null;
  }

  function readTipText(el) {
    if (!el || el.nodeType !== 1) return "";
    const dataTip = el.getAttribute("data-tip");
    if (dataTip && dataTip.trim()) return dataTip.trim();
    // 优先读取最新原生 title，兼容 JS 动态赋值 el.title = "..."
    const rawTitle = el.getAttribute("title");
    if (rawTitle !== null) {
      if (rawTitle.trim()) {
        el.setAttribute("data-lq-title", rawTitle);
        el.removeAttribute("title");
        return rawTitle.trim();
      }
      el.removeAttribute("data-lq-title");
      return "";
    }
    const saved = el.getAttribute("data-lq-title");
    return saved && saved.trim() ? saved.trim() : "";
  }

  /**
   * 统一计算 DOM Tooltip 避让坐标：
   * 默认锚定元素正上方外侧 10px；上方不足时翻到元素正下方外侧且避开大号指针热点。
   */
  function computeAnchorRect(rect, ttW, ttH, mouseX, mouseY, vw, vh) {
    const pad = 10;
    let left = rect.left + rect.width / 2 - ttW / 2;
    left = Math.max(pad, Math.min(Math.max(pad, vw - ttW - pad), left));

    let top = rect.top - ttH - 10;
    if (top < pad) {
      const belowEl = rect.bottom + 12;
      const belowCursor = Number.isFinite(mouseY) ? mouseY + 38 : belowEl;
      top = Math.max(belowEl, belowCursor);
      if (top + ttH > vh - pad) {
        // 实在触底则尝试停靠到元素右侧或左侧外
        const rightX = rect.right + 14;
        const leftX = rect.left - ttW - 14;
        if (rightX + ttW <= vw - pad) {
          left = rightX;
          top = Math.max(pad, Math.min(Math.max(pad, vh - ttH - pad), rect.top));
        } else if (leftX >= pad) {
          left = leftX;
          top = Math.max(pad, Math.min(Math.max(pad, vh - ttH - pad), rect.top));
        } else {
          top = Math.max(pad, vh - ttH - pad);
        }
      }
    }
    return { left: Math.round(left), top: Math.round(top) };
  }

  /**
   * 统一收拢图表跟随定位（左 18px / 右 26px 不对称避让 + 极窄屏禁区兜底）。
   */
  function positionChartTooltip(ttEl, anchorX, anchorY, containerW, containerH) {
    if (!ttEl) return { left: 4, top: 4 };
    const gapLeft = 18;
    const gapRight = 26;
    const pad = 8;
    const w = Math.max(1, Number(containerW || 0));
    const h = Math.max(1, Number(containerH || 0));
    const ttW = ttEl.offsetWidth || parseFloat(ttEl.style.minWidth) || 190;
    const ttH = ttEl.offsetHeight || 72;

    let left = anchorX > w * 0.52 ? (anchorX - ttW - gapLeft) : (anchorX + gapRight);
    left = Math.max(pad, Math.min(Math.max(pad, w - ttW - pad), left));
    let top = Number.isFinite(anchorY) ? Math.round(anchorY - ttH * 0.35) : pad;
    top = Math.max(pad, Math.min(Math.max(pad, h - ttH - pad), top));

    // 极窄屏兜底：仅当浮层矩形与大号指针禁区盒相交时上下避让
    if (Number.isFinite(anchorX) && Number.isFinite(anchorY)) {
      const zL = anchorX - 10;
      const zR = anchorX + 34;
      const zT = anchorY - 8;
      const zB = anchorY + 44;
      const overlap = left < zR && left + ttW > zL && top < zB && top + ttH > zT;
      if (overlap) {
        const aboveTop = anchorY - ttH - 14;
        const belowTop = anchorY + 46;
        if (aboveTop >= pad) {
          top = aboveTop;
        } else if (belowTop + ttH <= h - pad) {
          top = belowTop;
        }
      }
    }

    const res = { left: Math.round(left), top: Math.round(top) };
    ttEl.style.left = `${res.left}px`;
    ttEl.style.top = `${res.top}px`;
    return res;
  }

  let domInitialized = false;
  function initDom() {
    if (domInitialized || !global.document) return;
    domInitialized = true;

    const doc = global.document;
    const tipEl = doc.createElement("div");
    tipEl.className = "lq-tooltip";
    tipEl.setAttribute("role", "tooltip");
    tipEl.setAttribute("aria-hidden", "true");
    doc.body.appendChild(tipEl);

    let activeEl = null;
    let showTimer = null;
    let isVisible = false;
    let lastX = 0;
    let lastY = 0;

    function clearTimer() {
      if (showTimer !== null) {
        global.clearTimeout(showTimer);
        showTimer = null;
      }
    }

    function hide() {
      clearTimer();
      activeEl = null;
      if (isVisible) {
        isVisible = false;
        tipEl.classList.remove("show");
        tipEl.setAttribute("aria-hidden", "true");
      }
    }

    function place(el, text) {
      tipEl.textContent = text;
      tipEl.classList.toggle("light", detectTheme() === "light");
      const rect = el.getBoundingClientRect();
      const vw = global.innerWidth || doc.documentElement.clientWidth || 800;
      const vh = global.innerHeight || doc.documentElement.clientHeight || 600;
      const ttW = tipEl.offsetWidth || 160;
      const ttH = tipEl.offsetHeight || 28;
      const pos = computeAnchorRect(rect, ttW, ttH, lastX, lastY, vw, vh);
      tipEl.style.left = `${pos.left}px`;
      tipEl.style.top = `${pos.top}px`;
      tipEl.classList.add("show");
      tipEl.setAttribute("aria-hidden", "false");
      isVisible = true;
    }

    doc.addEventListener("mouseover", (e) => {
      const target = findTipTarget(e.target);
      if (!target) {
        hide();
        return;
      }
      const text = readTipText(target);
      if (!text) {
        hide();
        return;
      }
      lastX = e.clientX;
      lastY = e.clientY;
      if (activeEl === target && isVisible) {
        place(target, text);
        return;
      }
      clearTimer();
      activeEl = target;
      if (isVisible) {
        place(target, text);
      } else {
        showTimer = global.setTimeout(() => {
          showTimer = null;
          if (activeEl === target) {
            const latest = readTipText(target);
            if (latest) place(target, latest);
            else hide();
          }
        }, SHOW_DELAY_MS);
      }
    }, true);

    doc.addEventListener("mousemove", (e) => {
      lastX = e.clientX;
      lastY = e.clientY;
    }, true);

    doc.addEventListener("mouseout", (e) => {
      if (!activeEl) return;
      const rel = e.relatedTarget;
      if (rel && activeEl.contains && activeEl.contains(rel)) return;
      const next = rel ? findTipTarget(rel) : null;
      if (next !== activeEl) {
        if (!next) hide();
      }
    }, true);

    doc.addEventListener("scroll", hide, true);
    doc.addEventListener("mousedown", hide, true);
    doc.addEventListener("keydown", hide, true);
    global.addEventListener("blur", hide);
  }

  let nativeInitialized = false;
  function initNativeBridge() {
    if (nativeInitialized || !global.document) return;
    nativeInitialized = true;

    const doc = global.document;
    const invoke = (cmd, args) => {
      try {
        const fn = global.__TAURI__?.core?.invoke;
        if (typeof fn === "function") {
          return fn(cmd, args).catch(() => {});
        }
      } catch (_) {}
      return undefined;
    };

    let activeEl = null;
    let showTimer = null;
    let isShowing = false;
    let lastX = 0;
    let lastY = 0;

    function clearTimer() {
      if (showTimer !== null) {
        global.clearTimeout(showTimer);
        showTimer = null;
      }
    }

    function hide() {
      clearTimer();
      activeEl = null;
      if (isShowing) {
        isShowing = false;
        invoke("hide_native_tooltip");
      }
    }

    function show(target, text) {
      const rect = target.getBoundingClientRect();
      isShowing = true;
      invoke("show_native_tooltip", {
        text,
        theme: detectTheme(),
        elemLeft: rect.left,
        elemTop: rect.top,
        elemWidth: rect.width,
        elemHeight: rect.height,
        mouseX: lastX,
        mouseY: lastY,
      });
    }

    doc.addEventListener("mouseover", (e) => {
      const target = findTipTarget(e.target);
      if (!target) {
        hide();
        return;
      }
      const text = readTipText(target);
      if (!text) {
        hide();
        return;
      }
      lastX = e.clientX;
      lastY = e.clientY;
      if (activeEl === target && isShowing) return;
      clearTimer();
      activeEl = target;
      if (isShowing) {
        show(target, text);
      } else {
        showTimer = global.setTimeout(() => {
          showTimer = null;
          if (activeEl === target) {
            const latest = readTipText(target);
            if (latest) show(target, latest);
            else hide();
          }
        }, SHOW_DELAY_MS);
      }
    }, true);

    doc.addEventListener("mousemove", (e) => {
      lastX = e.clientX;
      lastY = e.clientY;
    }, true);

    doc.addEventListener("mouseout", (e) => {
      if (!activeEl) return;
      const rel = e.relatedTarget;
      if (rel && activeEl.contains && activeEl.contains(rel)) return;
      if (!rel || findTipTarget(rel) !== activeEl) {
        hide();
      }
    }, true);

    doc.addEventListener("mouseleave", hide);
    doc.addEventListener("mousedown", hide, true);
    doc.addEventListener("click", hide, true);
    doc.addEventListener("wheel", hide, true);
    global.addEventListener("blur", hide);
  }

  global.LQTooltip = {
    initDom,
    initNativeBridge,
    positionChartTooltip,
    computeAnchorRect,
    readTipText,
  };
})(typeof window !== "undefined" ? window : globalThis);
