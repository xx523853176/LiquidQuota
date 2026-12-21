(() => {
  const PAD_CSS = 18.0;

  function create(opts = {}) {
    const bgCanvas = opts.canvas || document.getElementById("bgCanvas");
    if (!bgCanvas) return null;

    const invoke = (cmd, args = {}) => window.__TAURI__?.core?.invoke(cmd, args);
    const getWin = () => window.__TAURI__?.window?.getCurrentWindow();
    const listenWin = (ev, cb) => {
      const w = getWin();
      if (w && typeof w.listen === "function") return w.listen(ev, cb);
      return window.__TAURI__?.event?.listen(ev, cb);
    };
    const listenGlobal = (ev, cb) => {
      if (window.__TAURI__?.event?.listen) return window.__TAURI__.event.listen(ev, cb);
      return listenWin(ev, cb);
    };

    const DEFAULT_DARK_TUNING = {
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
    const DEFAULT_LIGHT_TUNING = {
      refractPx: 15,
      thickness: 6,
      blurScale: 1.6,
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
    const DEFAULT_TUNING = { ...DEFAULT_DARK_TUNING };
    let tuningProfiles = {
      dark: { ...DEFAULT_DARK_TUNING },
      light: { ...DEFAULT_LIGHT_TUNING },
    };
    let adaptConfig = {
      autoAdaptFg: "auto",
      lumaThreshold: 0.55,
    };
    let curLuma = null;
    let lastLumaSampleTs = 0;
    let lastBgChangedTs = 0;
    let bgChangedTrailTimer = 0;
    let lgLightActive = false;
    let firstFrameRendered = false;
    let firstFrameResolve = null;
    const firstFramePromise = new Promise((r) => { firstFrameResolve = r; });
    let capturingBg = false;
    let backdropQueued = false;
    let backdropQueuedForce = false;
    let preSnap = null;
    let preSnapTs = 0;
    let preSnapStale = false;
    let isDragging = false;
    let isTakingShot = false;
    let dragMoved = false;
    let dragStartTs = 0;
    let lastWinMovedTs = 0;
    let dragEpoch = 0;
    let dragEndSnapTimer = 0;
    let dragSnapInterval = 0;
    let dirtySnapTimer = 0;
    let snapBusy = false;
    let latestWinPos = null;
    let pendingMovePos = null;
    let moveRafId = 0;
    let awaitingLiveBackdrop = false;
    let fastUntilTs = 0;
    let backdropTimer = 0;
    let queuedBackdropTimer = 0;
    let bootStartTimer = 0;
    let resumeSnapTimer = 0;
    let directTex = null;
    let paused = opts.autoStart === false;
    let explicitlyPaused = opts.autoStart === false;
    let rendererInitTried = false;
    let nativeBackdropEnabled = false;
    let colorScheme = "system";
    let inViewTransitionUntil = 0;
    const lightMql = window.matchMedia ? window.matchMedia("(prefers-color-scheme: light)") : null;

    function setDraggingClass(active) {
      if (document.body) {
        document.body.classList.toggle("lg-dragging", Boolean(active));
      }
    }

    function activeTuningMode() {
      return lgLightActive ? "light" : "dark";
    }

    function getActiveTuning() {
      return tuningProfiles[activeTuningMode()];
    }

    function resolveLgLight(effLuma) {
      if (nativeBackdropEnabled) return false;
      if (adaptConfig.autoAdaptFg === "dark") return false;
      if (adaptConfig.autoAdaptFg === "light") return true;
      const thr = Math.max(0.35, Math.min(0.80, adaptConfig.lumaThreshold));
      if (lgLightActive) {
        return effLuma >= (thr - 0.06);
      }
      return effLuma > (thr + 0.06);
    }

    function applyCssTuningVars() {
      const rootStyle = document.documentElement?.style;
      if (!rootStyle) return;
      const effLuma = curLuma === null ? 0.25 : curLuma;
      rootStyle.setProperty("--bg-luma", effLuma.toFixed(3));

      const nextLight = resolveLgLight(effLuma);
      const changedLight = nextLight !== lgLightActive;
      lgLightActive = nextLight;
      if (document.body) {
        document.body.classList.toggle("lg-light", !nativeBackdropEnabled && lgLightActive);
      }

      const activeTuning = getActiveTuning();
      const ct = activeTuning.cardTint;
      const cs = Math.max(0.0, Math.min(0.8, activeTuning.cardSpec));
      const lf = Math.max(0.0, Math.min(1.0, activeTuning.lightFrost));
      const es = Math.max(0.0, Math.min(2.5, activeTuning.edgeSpec));
      rootStyle.setProperty("--lg-light-frost", lf.toFixed(3));
      rootStyle.setProperty("--lg-edge-spec", es.toFixed(3));

      if (!nativeBackdropEnabled && lgLightActive) {
        if (Math.abs(ct) < 0.01) {
          const baseFrost = lf * 0.28;
          rootStyle.setProperty("--lg-card-bg", baseFrost > 0.005 ? `rgba(255, 255, 255, ${baseFrost.toFixed(3)})` : "transparent");
          rootStyle.setProperty("--lg-card-hv", "rgba(15, 23, 42, 0.06)");
        } else if (ct < 0) {
          const frost = Math.min(0.86, 0.08 + lf * 0.36 + Math.abs(ct) * 0.42);
          rootStyle.setProperty("--lg-card-bg", `rgba(255, 255, 255, ${frost.toFixed(3)})`);
          rootStyle.setProperty("--lg-card-hv", `rgba(255, 255, 255, ${Math.min(0.92, frost + 0.14).toFixed(3)})`);
        } else {
          const frost = Math.min(0.90, 0.10 + lf * 0.38 + ct * 0.65);
          rootStyle.setProperty("--lg-card-bg", `rgba(255, 255, 255, ${frost.toFixed(3)})`);
          rootStyle.setProperty("--lg-card-hv", `rgba(255, 255, 255, ${Math.min(0.94, frost + 0.12).toFixed(3)})`);
        }
        const bdAlpha = Math.max(0.08, Math.min(0.28, cs * 0.75));
        rootStyle.setProperty("--lg-card-bd", `rgba(15, 23, 42, ${bdAlpha.toFixed(3)})`);
        const topSpecAlpha = Math.min(0.95, (0.45 + cs * 1.65) * (0.4 + 0.6 * Math.min(1.6, es)));
        rootStyle.setProperty(
          "--lg-card-top-spec",
          cs > 0.005
            ? `inset 0 1px 0 rgba(255, 255, 255, ${topSpecAlpha.toFixed(3)}), 0 1px 3px rgba(15, 23, 42, 0.06)`
            : "none"
        );
        rootStyle.setProperty("--lg-light-text-halo", "0 1px 1.5px rgba(255, 255, 255, 0.42)");
      } else {
        if (Math.abs(ct) < 0.01) {
          rootStyle.setProperty("--lg-card-bg", "transparent");
          rootStyle.setProperty("--lg-card-hv", "rgba(255, 255, 255, 0.06)");
        } else if (ct < 0) {
          const a = Math.abs(ct);
          rootStyle.setProperty("--lg-card-bg", `rgba(10, 16, 28, ${a.toFixed(3)})`);
          rootStyle.setProperty("--lg-card-hv", `rgba(10, 16, 28, ${Math.min(0.72, a + 0.12).toFixed(3)})`);
        } else {
          rootStyle.setProperty("--lg-card-bg", `rgba(255, 255, 255, ${ct.toFixed(3)})`);
          rootStyle.setProperty("--lg-card-hv", `rgba(255, 255, 255, ${Math.min(0.72, ct + 0.08).toFixed(3)})`);
        }
        rootStyle.setProperty("--lg-card-bd", `rgba(255, 255, 255, ${cs.toFixed(3)})`);
        const topSpecAlpha = Math.min(0.92, cs * 1.65 * (0.45 + 0.55 * Math.min(1.8, es)));
        rootStyle.setProperty(
          "--lg-card-top-spec",
          cs > 0.005
            ? `inset 0 1px 0 rgba(255, 255, 255, ${topSpecAlpha.toFixed(3)}), inset 0 -1px 0 rgba(0, 0, 0, ${Math.min(0.45, cs * 0.65).toFixed(3)})`
            : "none"
        );
        rootStyle.setProperty("--lg-light-text-halo", "none");
      }

      const cb = Math.max(0.0, Math.min(24.0, activeTuning.cardBlur));
      rootStyle.setProperty("--lg-card-blur", cb >= 0.25 ? `blur(${cb.toFixed(1)}px)` : "none");

      if (changedLight) {
        try {
          window.dispatchEvent(new CustomEvent("lg-theme-changed", { detail: { lgLight: lgLightActive } }));
        } catch (_) {}
      }
    }

    function updateBgLumaFromRgba(rgbaBytes, w, h) {
      if (!rgbaBytes || w <= 0 || h <= 0 || isDragging) return;
      const now = performance.now();
      if (curLuma !== null && (now - lastLumaSampleTs) < 120) return;
      lastLumaSampleTs = now;
      const pts = [0.2, 0.5, 0.8];
      let sum = 0;
      let cnt = 0;
      for (const gy of pts) {
        const py = Math.min(h - 1, Math.max(0, Math.floor(gy * h)));
        for (const gx of pts) {
          const px = Math.min(w - 1, Math.max(0, Math.floor(gx * w)));
          const idx = (py * w + px) * 4;
          if (idx + 2 < rgbaBytes.length) {
            const l = (0.299 * rgbaBytes[idx] + 0.587 * rgbaBytes[idx + 1] + 0.114 * rgbaBytes[idx + 2]) / 255.0;
            sum += l;
            cnt++;
          }
        }
      }
      if (cnt > 0) {
        curLuma = sum / cnt;
        applyCssTuningVars();
      }
    }

    const getModeInt = typeof opts.getModeInt === "function" ? opts.getModeInt : () => 0;
    const getBeakPos = typeof opts.getBeakPos === "function" ? opts.getBeakPos : () => 40.0;
    const enableDrag = opts.enableDrag !== false;
    const enableSpringEar = Boolean(opts.enableSpringEar);
    const staticBackdrop = Boolean(opts.staticBackdrop);
    const shouldStartDrag = typeof opts.shouldStartDrag === "function"
      ? opts.shouldStartDrag
      : (e) => !e.target.closest("button, input, select, textarea, label, a, .ctx-menu");
    const parseRange = (arr, def) => (
      Array.isArray(arr) && arr.length >= 2 && Number.isFinite(Number(arr[0])) && Number.isFinite(Number(arr[1]))
        ? [Number(arr[0]), Number(arr[1])]
        : def
    );
    const blurRange = parseRange(opts.blurRange, [2.8, 5.8]);
    const tintRange = parseRange(opts.tintRange, [0.06, 0.34]);
    const parseColor3 = (arr, def) => (
      Array.isArray(arr) && arr.length >= 3 && arr.slice(0, 3).every((v) => Number.isFinite(Number(v)))
        ? [Number(arr[0]), Number(arr[1]), Number(arr[2])]
        : def
    );
    const tintColor = parseColor3(opts.tintColor, [0.045, 0.060, 0.095]);
    const fallbackBgCss = `rgb(${Math.round(Math.max(0, Math.min(1, tintColor[0])) * 255)}, ${Math.round(Math.max(0, Math.min(1, tintColor[1])) * 255)}, ${Math.round(Math.max(0, Math.min(1, tintColor[2])) * 255)})`;

    const srcCanvas = document.createElement("canvas");
    const srcCtx = srcCanvas.getContext("2d", { alpha: false });
    const prevSrcCanvas = document.createElement("canvas");
    const prevSrcCtx = prevSrcCanvas.getContext("2d", { alpha: false });
    const tmpBackdropCanvas = document.createElement("canvas");
    const tmpBackdropCtx = tmpBackdropCanvas.getContext("2d", { alpha: false });

    applyCssTuningVars();

    function syncNativeLightClass() {
      let isLight = false;
      if (colorScheme === "light") {
        isLight = true;
      } else if (colorScheme === "dark") {
        isLight = false;
      } else {
        isLight = Boolean(lightMql && lightMql.matches);
      }
      document.body.classList.toggle("native-light", nativeBackdropEnabled && isLight);
    }

    if (lightMql) {
      const onSchemeChange = () => {
        if (colorScheme !== "system") return;
        syncNativeLightClass();
        if (nativeBackdropEnabled && window.__TAURI__) {
          invoke("sync_system_theme")?.catch(() => {});
        }
      };
      if (typeof lightMql.addEventListener === "function") {
        lightMql.addEventListener("change", onSchemeChange);
      } else if (typeof lightMql.addListener === "function") {
        lightMql.addListener(onSchemeChange);
      }
    }

    // ---- 阻尼弹簧驱动 uEarMix (Q 弹收放凹弧耳) ----
    let earMix = 1.0;
    let earVel = 0.0;
    let targetEarMix = 1.0;
    let earSpringRaf = 0;
    let earLastTs = 0;

    function tickEarSpring(ts) {
      earSpringRaf = 0;
      if (!earLastTs) earLastTs = ts;
      const dt = Math.min(0.032, Math.max(0.001, (ts - earLastTs) / 1000));
      earLastTs = ts;

      const stiffness = 260;
      const damping = 18;
      const accel = stiffness * (targetEarMix - earMix) - damping * earVel;
      earVel += accel * dt;
      earMix += earVel * dt;

      if (Math.abs(targetEarMix - earMix) < 0.002 && Math.abs(earVel) < 0.002) {
        earMix = targetEarMix;
        earVel = 0.0;
        earLastTs = 0;
        renderGlassFrame();
        return;
      }
      renderGlassFrame();
      earSpringRaf = requestAnimationFrame(tickEarSpring);
    }

    function startEarSpring() {
      if (!earSpringRaf) {
        earLastTs = 0;
        earSpringRaf = requestAnimationFrame(tickEarSpring);
      }
    }

    function setEarTargetImmediate(nextTarget) {
      targetEarMix = nextTarget;
      if (getModeInt() === 0) {
        earMix = 0.0;
        earVel = 0.0;
        if (earSpringRaf) {
          cancelAnimationFrame(earSpringRaf);
          earSpringRaf = 0;
        }
        return;
      }
      if (Math.abs(targetEarMix - earMix) >= 0.002) {
        startEarSpring();
      }
    }

    function updateEarTargetFromPos(wx, wy, viewMode) {
      if (!enableSpringEar || viewMode === "full" || !preSnap) return;
      const dpr = window.devicePixelRatio || 1;
      let distToEdge = 0;
      if (viewMode === "notch") {
        distToEdge = (wy - preSnap.monY) / dpr;
      } else if (viewMode === "dock-left") {
        distToEdge = (wx - preSnap.monX) / dpr;
      } else if (viewMode === "dock-right") {
        distToEdge = (preSnap.monX + preSnap.monW - (wx + window.innerWidth * dpr)) / dpr;
      }
      const nextTarget = distToEdge > 12 ? 0.0 : 1.0;
      if (nextTarget !== targetEarMix) {
        targetEarMix = nextTarget;
        startEarSpring();
      }
    }

    // ---- WebGL1 Liquid Glass v3 初始化（失败自动降级到 2D Canvas / 单 Pass 兜底） ----
    let gl = null;
    let glProgram = null;
    let glTex = null;
    let glPreSnapTex = null;
    let glUniforms = null;
    let blurProgram = null;
    let blurUniforms = null;
    let fboH = null;
    let texH = null;
    let fboV = null;
    let texV = null;
    let fboW = 0;
    let fboH_sz = 0;
    let fboOk = false;
    let fboBroken = false;
    let preSnapFboH = null;
    let preSnapTexH = null;
    let preSnapFboV = null;
    let preSnapTexV = null;
    let preSnapFboW = 0;
    let preSnapFboH_sz = 0;
    let preSnapFboOk = false;
    let fallback2dCtx = null;

    let ptrX = 0.5;
    let ptrY = 0.5;
    let ptrActive = 0.0;
    let ptrTarget = 0.0;
    let ptrRaf = 0;
    let ptrLastTs = 0;

    let clickX = 0.5;
    let clickY = 0.5;
    let clickPulse = 0.0;
    let clickVel = 0.0;
    let clickTarget = 0.0;
    let clickDown = false;
    let clickRaf = 0;
    let clickLastTs = 0;

    function initRenderer() {
      const ctx = bgCanvas.getContext("webgl", {
        alpha: true,
        premultipliedAlpha: true,
        antialias: false,
        depth: false,
        stencil: false,
        preserveDrawingBuffer: false,
      });
      if (!ctx) {
        fallback2dCtx = bgCanvas.getContext("2d", { alpha: false });
        return;
      }

      const vsSrc = `
        attribute vec2 aPos;
        varying vec2 vPos;
        void main() {
          vPos = aPos * 0.5 + 0.5;
          gl_Position = vec4(aPos, 0.0, 1.0);
        }
      `;

      const blurFsSrc = `
        precision highp float;
        varying vec2 vPos;
        uniform sampler2D uSrcTex;
        uniform vec2 uDir;
        uniform vec2 uTexSize;
        uniform float uRadius;

        void main() {
          vec2 stepUv = (uDir * max(uRadius, 0.0)) / max(uTexSize, vec2(1.0));
          vec3 acc = texture2D(uSrcTex, clamp(vPos, vec2(0.001), vec2(0.999))).rgb * 0.227027;
          acc += texture2D(uSrcTex, clamp(vPos + stepUv * 1.0, vec2(0.001), vec2(0.999))).rgb * 0.1945946;
          acc += texture2D(uSrcTex, clamp(vPos - stepUv * 1.0, vec2(0.001), vec2(0.999))).rgb * 0.1945946;
          acc += texture2D(uSrcTex, clamp(vPos + stepUv * 2.0, vec2(0.001), vec2(0.999))).rgb * 0.1216216;
          acc += texture2D(uSrcTex, clamp(vPos - stepUv * 2.0, vec2(0.001), vec2(0.999))).rgb * 0.1216216;
          acc += texture2D(uSrcTex, clamp(vPos + stepUv * 3.0, vec2(0.001), vec2(0.999))).rgb * 0.054054;
          acc += texture2D(uSrcTex, clamp(vPos - stepUv * 3.0, vec2(0.001), vec2(0.999))).rgb * 0.054054;
          acc += texture2D(uSrcTex, clamp(vPos + stepUv * 4.0, vec2(0.001), vec2(0.999))).rgb * 0.016216;
          acc += texture2D(uSrcTex, clamp(vPos - stepUv * 4.0, vec2(0.001), vec2(0.999))).rgb * 0.016216;
          gl_FragColor = vec4(acc, 1.0);
        }
      `;

      const fsSrc = `
        precision highp float;
        varying vec2 vPos;
        uniform sampler2D uTex;
        uniform sampler2D uBlurTex;
        uniform int uHasBlurTex;
        uniform vec2 uRes;
        uniform float uPad;
        uniform int uMode;
        uniform float uEarMix;
        uniform float uBeakPos;
        uniform vec2 uBlurRange;
        uniform vec2 uTintRange;
        uniform vec3 uTintColor;
        uniform vec2 uPointer;
        uniform float uPointerActive;
        uniform vec2 uClickPos;
        uniform float uClickPulse;
        uniform vec4 uSnapCrop;
        uniform float uRefractPx;
        uniform float uThickness;
        uniform float uBlurScale;
        uniform float uSaturation;
        uniform float uDispPx;
        uniform float uTintMax;
        uniform float uElasticity;
        uniform float uLightFrost;
        uniform float uLgLight;
        uniform float uEdgeSpec;

        float sdRoundedBox(vec2 p, vec2 b, float r) {
          vec2 q = abs(p) - b + r;
          return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
        }

        float sdSquircleBox(vec2 p, vec2 b, float r) {
          vec2 q = abs(p) - b + r;
          vec2 c = max(q, 0.0);
          float lp = (c.x + c.y > 1e-4)
            ? pow(pow(max(c.x, 1e-5), 2.5) + pow(max(c.y, 1e-5), 2.5), 0.4)
            : 0.0;
          return min(max(q.x, q.y), 0.0) + lp - r;
        }

        float smin(float a, float b, float k) {
          float h = clamp(0.5 + 0.5 * (b - a) / k, 0.0, 1.0);
          return mix(b, a, h) - k * h * (1.0 - h);
        }

        // 右侧预留 10px 尖角区的液态融合气泡 SDF（其它方向通过坐标镜像/转置复用）
        float sdBubbleRightBeakWithR(vec2 p, vec2 s, float beakPos, float r) {
          float margin = 10.0;
          float bw = max(16.0, s.x - margin);
          float body = sdRoundedBox(
            p - vec2(0.5 * bw, 0.5 * s.y),
            vec2(0.5 * bw, 0.5 * s.y),
            r
          );
          float by = clamp(beakPos, 20.0, max(20.0, s.y - 20.0));
          vec2 q = vec2(p.x - bw, abs(p.y - by));
          vec2 p0 = vec2(-4.0, 7.5);
          vec2 p1 = vec2(7.0, 0.0);
          vec2 e = p1 - p0;
          vec2 w = q - p0;
          vec2 b = w - e * clamp(dot(w, e) / dot(e, e), 0.0, 1.0);
          float dEdge = length(b);
          float side = (q.x - p0.x) * e.y - (q.y - p0.y) * e.x;
          float dist = (q.x >= -4.0 && side >= 0.0)
            ? -min(dEdge, q.x + 4.0)
            : (q.x < -4.0 ? length(vec2(-4.0 - q.x, max(q.y - 7.5, 0.0))) : dEdge);
          float beak = dist - 1.8;
          return smin(body, beak, 6.0);
        }

        float sdBubbleRightBeak(vec2 p, vec2 s, float beakPos) {
          return sdBubbleRightBeakWithR(p, s, beakPos, 15.0);
        }

        float shapeSdf(vec2 p, vec2 s, int mode, float earMix, float beakPos) {
          float em = clamp(earMix, 0.0, 1.0);
          if (mode == 1) {
            float ear = 14.0 * em;
            float topExt = 20.0 * em;
            float topInset = 1.0 - em;
            float hx = 0.5 * s.x;
            float px = abs(p.x - hx);
            float bodyHalf = hx - 14.0;
            float b = sdRoundedBox(
              vec2(px, p.y) - vec2(0.0, 0.5 * (s.y - topExt) + 0.5 * topInset),
              vec2(bodyHalf, 0.5 * (s.y + topExt) - 0.5 * topInset),
              16.0
            );
            float earFade = smoothstep(0.05, 0.55, em);
            float earSdf = max(
              max(p.y - ear, px - (bodyHalf + ear)),
              ear - length(vec2(px - (bodyHalf + ear), p.y - ear))
            ) + (1.0 - earFade) * 18.0;
            return min(b, earSdf);
          }
          if (mode == 2 || mode == 3) {
            float px = (mode == 3) ? (s.x - p.x) : p.x;
            float ear = 16.0 * em;
            float sideExt = 20.0 * em;
            float sideInset = 1.0 - em;
            float hy = 0.5 * s.y;
            float py = abs(p.y - hy);
            float bodyHalfY = hy - 16.0;
            float b = sdRoundedBox(
              vec2(px, py) - vec2(0.5 * (s.x + sideExt), 0.0),
              vec2(0.5 * (s.x + sideExt) - sideInset, bodyHalfY),
              18.0
            );
            float earFade = smoothstep(0.05, 0.55, em);
            float earSdf = max(
              max(s.x - ear - px, py - (bodyHalfY + ear)),
              ear - length(vec2(px - (s.x - ear), py - (bodyHalfY + ear)))
            ) + (1.0 - earFade) * 18.0;
            return min(b, earSdf);
          }
          if (mode == 4) {
            return sdBubbleRightBeak(p, s, beakPos);
          }
          if (mode == 5) {
            return sdBubbleRightBeak(vec2(s.x - p.x, p.y), s, beakPos);
          }
          if (mode == 6) {
            return sdBubbleRightBeak(vec2(s.y - p.y, p.x), vec2(s.y, s.x), beakPos);
          }
          if (mode == 7) {
            return sdBubbleRightBeak(vec2(p.y, p.x), vec2(s.y, s.x), beakPos);
          }
          // mode 0: 主卡片 / 设置窗 / 详情窗 16px 平滑 Squircle 悬浮卡片
          return sdSquircleBox(p - 0.5 * s, 0.5 * s, 16.0);
        }

        // 法线梯度专用的软化圆角 SDF：避免厚壁折射在大厚度下在四角 45° 对角线处产生斜裂纹
        float shapeSdfNormal(vec2 p, vec2 s, int mode, float earMix, float beakPos, float rim) {
          float em = clamp(earMix, 0.0, 1.0);
          if (mode == 1) {
            float ear = 14.0 * em;
            float topExt = 20.0 * em;
            float topInset = 1.0 - em;
            float hx = 0.5 * s.x;
            float px = abs(p.x - hx);
            float bodyHalf = hx - 14.0;
            float halfH = 0.5 * (s.y + topExt) - 0.5 * topInset;
            float rNorm = max(16.0, min(min(bodyHalf, halfH) - 1.0, rim * 0.65));
            float b = sdRoundedBox(
              vec2(px, p.y) - vec2(0.0, 0.5 * (s.y - topExt) + 0.5 * topInset),
              vec2(bodyHalf, halfH),
              rNorm
            );
            float earFade = smoothstep(0.05, 0.55, em);
            float earSdf = max(
              max(p.y - ear, px - (bodyHalf + ear)),
              ear - length(vec2(px - (bodyHalf + ear), p.y - ear))
            ) + (1.0 - earFade) * 18.0;
            return smin(b, earSdf, 6.0);
          }
          if (mode == 2 || mode == 3) {
            float px = (mode == 3) ? (s.x - p.x) : p.x;
            float ear = 16.0 * em;
            float sideExt = 20.0 * em;
            float sideInset = 1.0 - em;
            float hy = 0.5 * s.y;
            float py = abs(p.y - hy);
            float halfW = 0.5 * (s.x + sideExt) - sideInset;
            float bodyHalfY = hy - 16.0;
            float rNorm = max(18.0, min(min(halfW, bodyHalfY) - 1.0, rim * 0.65));
            float b = sdRoundedBox(
              vec2(px, py) - vec2(0.5 * (s.x + sideExt), 0.0),
              vec2(halfW, bodyHalfY),
              rNorm
            );
            float earFade = smoothstep(0.05, 0.55, em);
            float earSdf = max(
              max(s.x - ear - px, py - (bodyHalfY + ear)),
              ear - length(vec2(px - (s.x - ear), py - (bodyHalfY + ear)))
            ) + (1.0 - earFade) * 18.0;
            return smin(b, earSdf, 6.0);
          }
          if (mode == 4 || mode == 5) {
            float bw = max(16.0, s.x - 10.0);
            float rNorm = max(15.0, min(min(0.5 * bw, 0.5 * s.y) - 1.0, rim * 0.65));
            vec2 bp = (mode == 5) ? vec2(s.x - p.x, p.y) : p;
            return sdBubbleRightBeakWithR(bp, s, beakPos, rNorm);
          }
          if (mode == 6 || mode == 7) {
            vec2 rs = vec2(s.y, s.x);
            float bw = max(16.0, rs.x - 10.0);
            float rNorm = max(15.0, min(min(0.5 * bw, 0.5 * rs.y) - 1.0, rim * 0.65));
            vec2 bp = (mode == 6) ? vec2(s.y - p.y, p.x) : vec2(p.y, p.x);
            return sdBubbleRightBeakWithR(bp, rs, beakPos, rNorm);
          }
          float halfW = 0.5 * s.x;
          float halfH = 0.5 * s.y;
          float rNorm = max(16.0, min(min(halfW, halfH) - 1.0, rim * 0.65));
          return sdSquircleBox(p - 0.5 * s, vec2(halfW, halfH), rNorm);
        }

        vec2 toUv(vec2 q) {
          vec2 localUv = clamp((q + uPad) / (uRes + 2.0 * uPad), vec2(0.002), vec2(0.998));
          return clamp(uSnapCrop.xy + localUv * uSnapCrop.zw, vec2(0.001), vec2(0.999));
        }

        vec3 sampleTap(vec2 q, vec2 n, float disp) {
          if (disp > 0.01) {
            float r = texture2D(uTex, toUv(q + n * disp)).r;
            float g = texture2D(uTex, toUv(q)).g;
            float b = texture2D(uTex, toUv(q - n * disp)).b;
            return vec3(r, g, b);
          }
          return texture2D(uTex, toUv(q)).rgb;
        }

        // 3 圈共 21 点加权圆形真高斯采样（动态半径，中心柔焦 + 边缘锐利折射）
        vec3 sampleBlur21(vec2 q, vec2 n, float disp, float radius) {
          float r1 = radius * 0.33;
          float r2 = radius * 0.66;
          float d2 = r2 * 0.70710678;
          float a3 = radius * 0.92387953;
          float b3 = radius * 0.38268343;

          vec3 acc = sampleTap(q, n, disp) * 0.14;
          acc += sampleTap(q + vec2( r1, 0.0), n, disp) * 0.06;
          acc += sampleTap(q + vec2(-r1, 0.0), n, disp) * 0.06;
          acc += sampleTap(q + vec2(0.0,  r1), n, disp) * 0.06;
          acc += sampleTap(q + vec2(0.0, -r1), n, disp) * 0.06;
          acc += sampleTap(q + vec2( r2, 0.0), n, disp) * 0.045;
          acc += sampleTap(q + vec2(-r2, 0.0), n, disp) * 0.045;
          acc += sampleTap(q + vec2(0.0,  r2), n, disp) * 0.045;
          acc += sampleTap(q + vec2(0.0, -r2), n, disp) * 0.045;
          acc += sampleTap(q + vec2( d2,  d2), n, disp) * 0.045;
          acc += sampleTap(q + vec2(-d2,  d2), n, disp) * 0.045;
          acc += sampleTap(q + vec2( d2, -d2), n, disp) * 0.045;
          acc += sampleTap(q + vec2(-d2, -d2), n, disp) * 0.045;
          acc += sampleTap(q + vec2( a3,  b3), n, disp) * 0.0325;
          acc += sampleTap(q + vec2(-a3,  b3), n, disp) * 0.0325;
          acc += sampleTap(q + vec2( a3, -b3), n, disp) * 0.0325;
          acc += sampleTap(q + vec2(-a3, -b3), n, disp) * 0.0325;
          acc += sampleTap(q + vec2( b3,  a3), n, disp) * 0.0325;
          acc += sampleTap(q + vec2(-b3,  a3), n, disp) * 0.0325;
          acc += sampleTap(q + vec2( b3, -a3), n, disp) * 0.0325;
          acc += sampleTap(q + vec2(-b3, -a3), n, disp) * 0.0325;
          return acc;
        }

        void main() {
          vec2 p = vec2(vPos.x, 1.0 - vPos.y) * uRes;
          float d = shapeSdf(p, uRes, uMode, uEarMix, uBeakPos);
          float alpha = 1.0 - smoothstep(-0.75, 0.75, d);
          if (alpha <= 0.001) discard;

          float distIn = max(-d, 0.0);
          float thick = max(uThickness, 0.20);
          float rim = 13.5 * thick;
          bool isNarrowBar = (uMode == 1 || uMode == 2 || uMode == 3);
          float minSide = min(uRes.x, uRes.y);
          float effRim = isNarrowBar ? min(rim, minSide * 0.48) : rim;

          float eps = 0.75;
          float gx = shapeSdfNormal(p + vec2(eps, 0.0), uRes, uMode, uEarMix, uBeakPos, effRim) - shapeSdfNormal(p - vec2(eps, 0.0), uRes, uMode, uEarMix, uBeakPos, effRim);
          float gy = shapeSdfNormal(p + vec2(0.0, eps), uRes, uMode, uEarMix, uBeakPos, effRim) - shapeSdfNormal(p - vec2(0.0, eps), uRes, uMode, uEarMix, uBeakPos, effRim);
          vec2 g = vec2(gx, gy);
          float gLen = length(g);
          vec2 n = gLen > 1e-4 ? g / gLen : vec2(0.0, -1.0);
          float edgeSpan = clamp(10.5 + 0.6 * min(thick, 5.0), 8.0, 14.0);
          float u = clamp(1.0 - distIn / effRim, 0.0, 1.0);
          float seamFade = 1.0;
          if (uMode == 1) {
            seamFade = smoothstep(0.0, 3.5, p.y);
          } else if (uMode == 2) {
            seamFade = smoothstep(0.0, 3.5, uRes.x - p.x);
          } else if (uMode == 3) {
            seamFade = smoothstep(0.0, 3.5, p.x);
          }
          float lens = 1.0 - sqrt(max(0.0, 1.0 - u * u));
          float refractScale = pow(thick, 0.65);
          float outerCurve = smoothstep(4.5, 0.0, distIn) * (0.28 + 0.22 * clamp((thick - 1.0) / 3.0, 0.0, 1.0));
          float refractPx = uRefractPx * refractScale * (lens + outerCurve * (1.0 - lens * 0.35)) * seamFade;
          if (isNarrowBar) {
            refractPx = min(refractPx, minSide * 0.28);
          }
          float dispPx = uDispPx * refractScale * lens * seamFade;
          vec2 sampleP = p - n * refractPx;
          float ptrDist = length((p / max(uRes, vec2(1.0)) - uPointer) * vec2(uRes.x / max(uRes.y, 1.0), 1.0));
          float clickDist = 0.0;
          if (uElasticity > 0.001 && abs(uClickPulse) > 0.001) {
            clickDist = length((p / max(uRes, vec2(1.0)) - uClickPos) * vec2(uRes.x / max(uRes.y, 1.0), 1.0));
            vec2 clickDelta = p - uClickPos * uRes;
            sampleP -= clickDelta * (uElasticity * 0.42 * uClickPulse * exp(-clickDist * clickDist * 9.5));
          }

          float edgeMix = smoothstep(0.0, edgeSpan, distIn);
          float fboBlend = smoothstep(0.0, 0.35, max(uBlurScale, 0.0));
          vec3 col;
          if (uHasBlurTex == 1) {
            vec3 sharpCol = sampleTap(sampleP, n, dispPx);
            vec3 blurCol = texture2D(uBlurTex, toUv(sampleP)).rgb;
            vec3 edgeCol = mix(sharpCol, blurCol, fboBlend * 0.68);
            vec3 centerCol = mix(sharpCol, blurCol, fboBlend);
            col = mix(edgeCol, centerCol, edgeMix);
          } else {
            float blurR = mix(uBlurRange.y * 0.68, uBlurRange.y, edgeMix) * max(uBlurScale, 0.0);
            col = sampleBlur21(sampleP, n, dispPx, blurR);
          }
          float rawLuma = dot(col, vec3(0.299, 0.587, 0.114));
          col = mix(vec3(rawLuma), col, uSaturation);
          col = clamp((col - 0.5) * 1.04 + 0.5, 0.0, 1.0);
          float effTintMax = (uTintMax >= 0.0) ? uTintMax : uTintRange.y;
          float adaptiveTint = mix(uTintRange.x, effTintMax, smoothstep(0.24, 0.94, rawLuma));
          if (uLgLight > 0.5) {
            float lf = clamp(uLightFrost, 0.0, 1.0);
            col = mix(col, uTintColor, adaptiveTint * 0.22);
            col = mix(col, vec3(0.955, 0.968, 0.988), lf * 0.46);
          } else {
            col = mix(col, uTintColor, adaptiveTint);
          }

          float luma = dot(col, vec3(0.299, 0.587, 0.114));
          col += vec3(0.045, 0.047, 0.050) * (1.0 - smoothstep(0.0, 0.42, luma));
          float diagPos = (p.y / max(uRes.y, 1.0)) * 0.65 + (p.x / max(uRes.x, 1.0)) * 0.35;
          float sheen = smoothstep(0.52, 0.0, diagPos) * 0.042 - smoothstep(0.48, 1.0, diagPos) * 0.042;
          col = clamp(col + vec3(0.97, 0.975, 0.985) * sheen, 0.0, 1.0);

          col = clamp(col + vec3(0.97, 0.975, 0.985) * (0.042 * uPointerActive * exp(-ptrDist * ptrDist * 24.0)), 0.0, 1.0);
          if (uElasticity > 0.001 && uClickPulse > 0.001) {
            col = clamp(col + vec3(0.97, 0.975, 0.985) * (0.045 * uClickPulse * exp(-clickDist * clickDist * 16.0) * min(1.0, uElasticity * 4.0 + 0.35)), 0.0, 1.0);
          }

          float thickNorm = clamp((uThickness - 0.20) / 5.80, 0.0, 1.0);
          float bevelScale = (uThickness <= 1.0)
            ? mix(0.68, 1.0, clamp((uThickness - 0.20) / 0.80, 0.0, 1.0))
            : mix(1.0, 2.25, clamp((uThickness - 1.0) / 5.0, 0.0, 1.0));
          float bevelLimit = 3.2 * bevelScale;
          if (distIn < bevelLimit) {
            // 紧贴内侧受光倒角高光（Inner Specular Bevel：左上更亮、右下微暗）
            float bevelBand = smoothstep(0.45 * bevelScale, 1.0 * bevelScale, distIn) * (1.0 - smoothstep(1.3 * bevelScale, 2.5 * bevelScale, distIn));
            vec2 lDir = normalize(vec2(-0.7071, -0.7071));
            float diagSpec = pow(abs(dot(n, lDir)), 2.4);
            float topLeftLit = clamp(-n.y * 0.55 - n.x * 0.45 + 0.5, 0.0, 1.0);
            vec3 edgeBg = texture2D(uTex, toUv(p)).rgb;
            float edgeLuma = dot(edgeBg, vec3(0.299, 0.587, 0.114));
            vec3 rimCol = mix(vec3(0.95, 0.96, 0.98), clamp(edgeBg * 1.6 + 0.28, 0.0, 1.0), 0.40);
            float bevelStrength = (mix(0.10, 0.42, diagSpec) * mix(0.55, 1.15, topLeftLit) + 0.10 * edgeLuma) * mix(0.78, 1.38, thickNorm) * max(uEdgeSpec, 0.0);
            col = mix(col, rimCol, bevelBand * clamp(bevelStrength, 0.0, 0.92));
            float bottomRightShade = (1.0 - topLeftLit) * bevelBand * mix(0.05, 0.12, smoothstep(0.35, 0.90, rawLuma));
            col *= 1.0 - bottomRightShade;

            // 最外缘 0..0.9px 克制接触边（Outer Dark Rim）
            float outerRim = 1.0 - smoothstep(0.45, 0.9, distIn);
            float outerDark = mix(0.08, 0.15, smoothstep(0.35, 0.90, rawLuma));
            col *= 1.0 - outerRim * outerDark;
          }

          gl_FragColor = vec4(col * alpha, alpha);
        }
      `;

      function compileShader(type, src) {
        const sh = ctx.createShader(type);
        ctx.shaderSource(sh, src);
        ctx.compileShader(sh);
        if (!ctx.getShaderParameter(sh, ctx.COMPILE_STATUS)) {
          ctx.deleteShader(sh);
          return null;
        }
        return sh;
      }

      const vs = compileShader(ctx.VERTEX_SHADER, vsSrc);
      const fs = compileShader(ctx.FRAGMENT_SHADER, fsSrc);
      if (!vs || !fs) {
        fallback2dCtx = bgCanvas.getContext("2d", { alpha: false });
        return;
      }

      const prog = ctx.createProgram();
      ctx.attachShader(prog, vs);
      ctx.attachShader(prog, fs);
      ctx.bindAttribLocation(prog, 0, "aPos");
      ctx.linkProgram(prog);
      if (!ctx.getProgramParameter(prog, ctx.LINK_STATUS)) {
        ctx.deleteProgram(prog);
        fallback2dCtx = bgCanvas.getContext("2d", { alpha: false });
        return;
      }

      const buf = ctx.createBuffer();
      ctx.bindBuffer(ctx.ARRAY_BUFFER, buf);
      ctx.bufferData(ctx.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), ctx.STATIC_DRAW);
      ctx.enableVertexAttribArray(0);
      ctx.vertexAttribPointer(0, 2, ctx.FLOAT, false, 0, 0);

      const tex = ctx.createTexture();
      ctx.bindTexture(ctx.TEXTURE_2D, tex);
      ctx.texParameteri(ctx.TEXTURE_2D, ctx.TEXTURE_WRAP_S, ctx.CLAMP_TO_EDGE);
      ctx.texParameteri(ctx.TEXTURE_2D, ctx.TEXTURE_WRAP_T, ctx.CLAMP_TO_EDGE);
      ctx.texParameteri(ctx.TEXTURE_2D, ctx.TEXTURE_MIN_FILTER, ctx.LINEAR);
      ctx.texParameteri(ctx.TEXTURE_2D, ctx.TEXTURE_MAG_FILTER, ctx.LINEAR);

      gl = ctx;
      glProgram = prog;
      glTex = tex;
      glUniforms = {
        uTex: ctx.getUniformLocation(prog, "uTex"),
        uBlurTex: ctx.getUniformLocation(prog, "uBlurTex"),
        uHasBlurTex: ctx.getUniformLocation(prog, "uHasBlurTex"),
        uRes: ctx.getUniformLocation(prog, "uRes"),
        uPad: ctx.getUniformLocation(prog, "uPad"),
        uMode: ctx.getUniformLocation(prog, "uMode"),
        uEarMix: ctx.getUniformLocation(prog, "uEarMix"),
        uBeakPos: ctx.getUniformLocation(prog, "uBeakPos"),
        uBlurRange: ctx.getUniformLocation(prog, "uBlurRange"),
        uTintRange: ctx.getUniformLocation(prog, "uTintRange"),
        uTintColor: ctx.getUniformLocation(prog, "uTintColor"),
        uPointer: ctx.getUniformLocation(prog, "uPointer"),
        uPointerActive: ctx.getUniformLocation(prog, "uPointerActive"),
        uClickPos: ctx.getUniformLocation(prog, "uClickPos"),
        uClickPulse: ctx.getUniformLocation(prog, "uClickPulse"),
        uSnapCrop: ctx.getUniformLocation(prog, "uSnapCrop"),
        uRefractPx: ctx.getUniformLocation(prog, "uRefractPx"),
        uThickness: ctx.getUniformLocation(prog, "uThickness"),
        uBlurScale: ctx.getUniformLocation(prog, "uBlurScale"),
        uSaturation: ctx.getUniformLocation(prog, "uSaturation"),
        uDispPx: ctx.getUniformLocation(prog, "uDispPx"),
        uTintMax: ctx.getUniformLocation(prog, "uTintMax"),
        uElasticity: ctx.getUniformLocation(prog, "uElasticity"),
        uLightFrost: ctx.getUniformLocation(prog, "uLightFrost"),
        uLgLight: ctx.getUniformLocation(prog, "uLgLight"),
        uEdgeSpec: ctx.getUniformLocation(prog, "uEdgeSpec"),
      };

      const bvs = compileShader(ctx.VERTEX_SHADER, vsSrc);
      const bfs = compileShader(ctx.FRAGMENT_SHADER, blurFsSrc);
      if (bvs && bfs) {
        const bprog = ctx.createProgram();
        ctx.attachShader(bprog, bvs);
        ctx.attachShader(bprog, bfs);
        ctx.bindAttribLocation(bprog, 0, "aPos");
        ctx.linkProgram(bprog);
        if (ctx.getProgramParameter(bprog, ctx.LINK_STATUS)) {
          blurProgram = bprog;
          blurUniforms = {
            uSrcTex: ctx.getUniformLocation(bprog, "uSrcTex"),
            uDir: ctx.getUniformLocation(bprog, "uDir"),
            uTexSize: ctx.getUniformLocation(bprog, "uTexSize"),
            uRadius: ctx.getUniformLocation(bprog, "uRadius"),
          };
        } else {
          ctx.deleteProgram(bprog);
        }
      }
    }
    function ensureRendererInitialized() {
      if (nativeBackdropEnabled) return false;
      if (rendererInitTried) return Boolean((gl && glProgram) || fallback2dCtx);
      rendererInitTried = true;
      initRenderer();
      return Boolean((gl && glProgram) || fallback2dCtx);
    }

    function createRenderTex(tw, th) {
      const t = gl.createTexture();
      gl.bindTexture(gl.TEXTURE_2D, t);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, tw, th, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
      return t;
    }

    function ensurePreSnapBlurFbos(tw, th) {
      if (!gl || !blurProgram || fboBroken || tw <= 0 || th <= 0) return false;
      const fw = Math.max(1, Math.round(tw * 0.5));
      const fh = Math.max(1, Math.round(th * 0.5));
      if (preSnapFboOk && preSnapFboW === fw && preSnapFboH_sz === fh) return true;
      try {
        if (!preSnapFboH) preSnapFboH = gl.createFramebuffer();
        if (!preSnapFboV) preSnapFboV = gl.createFramebuffer();
        if (preSnapTexH) gl.deleteTexture(preSnapTexH);
        if (preSnapTexV) gl.deleteTexture(preSnapTexV);
        preSnapTexH = createRenderTex(fw, fh);
        preSnapTexV = createRenderTex(fw, fh);

        gl.bindFramebuffer(gl.FRAMEBUFFER, preSnapFboH);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, preSnapTexH, 0);
        const stH = gl.checkFramebufferStatus(gl.FRAMEBUFFER);

        gl.bindFramebuffer(gl.FRAMEBUFFER, preSnapFboV);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, preSnapTexV, 0);
        const stV = gl.checkFramebufferStatus(gl.FRAMEBUFFER);

        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        if (stH !== gl.FRAMEBUFFER_COMPLETE || stV !== gl.FRAMEBUFFER_COMPLETE) {
          preSnapFboOk = false;
          return false;
        }
        preSnapFboW = fw;
        preSnapFboH_sz = fh;
        preSnapFboOk = true;
        return true;
      } catch (_) {
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        preSnapFboOk = false;
        return false;
      }
    }

    function runTwoPassBlur(srcTex, dstFboH, dstTexH, dstFboV, dstTexV, fw, fh, bScale, radiusFactor) {
      const halfBlurR = blurRange[1] * 0.5 * bScale * radiusFactor;
      const step1 = Math.min(halfBlurR * 0.24, 0.72 * bScale * radiusFactor);
      const step2 = Math.min(halfBlurR * 0.36, 1.32 * bScale * radiusFactor);

      gl.useProgram(blurProgram);
      gl.activeTexture(gl.TEXTURE0);
      gl.uniform1i(blurUniforms.uSrcTex, 0);
      gl.uniform2f(blurUniforms.uTexSize, fw, fh);

      gl.uniform1f(blurUniforms.uRadius, step1);
      gl.bindFramebuffer(gl.FRAMEBUFFER, dstFboH);
      gl.viewport(0, 0, fw, fh);
      gl.bindTexture(gl.TEXTURE_2D, srcTex);
      gl.uniform2f(blurUniforms.uDir, 1.0, 0.0);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

      gl.bindFramebuffer(gl.FRAMEBUFFER, dstFboV);
      gl.viewport(0, 0, fw, fh);
      gl.bindTexture(gl.TEXTURE_2D, dstTexH);
      gl.uniform2f(blurUniforms.uDir, 0.0, 1.0);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

      gl.uniform1f(blurUniforms.uRadius, step2);
      gl.bindFramebuffer(gl.FRAMEBUFFER, dstFboH);
      gl.viewport(0, 0, fw, fh);
      gl.bindTexture(gl.TEXTURE_2D, dstTexV);
      gl.uniform2f(blurUniforms.uDir, 1.0, 0.0);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

      gl.bindFramebuffer(gl.FRAMEBUFFER, dstFboV);
      gl.viewport(0, 0, fw, fh);
      gl.bindTexture(gl.TEXTURE_2D, dstTexH);
      gl.uniform2f(blurUniforms.uDir, 0.0, 1.0);
      gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

      gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    }

    function blurPreSnapGpu(snapObj, bScale) {
      if (!gl || !glPreSnapTex || !snapObj) return false;
      const hasBlur = ensurePreSnapBlurFbos(snapObj.dw, snapObj.dh);
      if (!hasBlur) {
        snapObj.hasBlur = false;
        return false;
      }
      const dpr = window.devicePixelRatio || 1;
      const radiusFactor = Math.max(0.5, dpr / Math.max(1, snapObj.div || 2));
      runTwoPassBlur(
        glPreSnapTex,
        preSnapFboH,
        preSnapTexH,
        preSnapFboV,
        preSnapTexV,
        preSnapFboW,
        preSnapFboH_sz,
        Math.max(0.0, bScale),
        radiusFactor
      );
      snapObj.hasBlur = true;
      snapObj.blurScaleUsed = bScale;
      return true;
    }

    function uploadPreSnapToGpu(snapObj) {
      if (!gl || !glProgram || !snapObj) return false;
      try {
        if (!glPreSnapTex) {
          glPreSnapTex = gl.createTexture();
          gl.bindTexture(gl.TEXTURE_2D, glPreSnapTex);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
          gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
        } else {
          gl.bindTexture(gl.TEXTURE_2D, glPreSnapTex);
        }
        gl.texImage2D(
          gl.TEXTURE_2D,
          0,
          gl.RGBA,
          snapObj.dw,
          snapObj.dh,
          0,
          gl.RGBA,
          gl.UNSIGNED_BYTE,
          snapObj.rgba
        );
        snapObj.gpuReady = true;
        const bScale = Math.max(0.0, getActiveTuning().blurScale);
        blurPreSnapGpu(snapObj, bScale);
        return true;
      } catch (_) {
        snapObj.gpuReady = false;
        snapObj.hasBlur = false;
        return false;
      }
    }

    function ensureBlurFbos(tw, th) {
      if (!gl || !blurProgram || fboBroken || tw <= 0 || th <= 0) return false;
      const fw = Math.max(1, Math.round(tw * 0.5));
      const fh = Math.max(1, Math.round(th * 0.5));
      if (fboOk && fboW === fw && fboH_sz === fh) return true;
      try {
        if (!fboH) fboH = gl.createFramebuffer();
        if (!fboV) fboV = gl.createFramebuffer();
        if (texH) gl.deleteTexture(texH);
        if (texV) gl.deleteTexture(texV);
        texH = createRenderTex(fw, fh);
        texV = createRenderTex(fw, fh);

        gl.bindFramebuffer(gl.FRAMEBUFFER, fboH);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texH, 0);
        const stH = gl.checkFramebufferStatus(gl.FRAMEBUFFER);

        gl.bindFramebuffer(gl.FRAMEBUFFER, fboV);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texV, 0);
        const stV = gl.checkFramebufferStatus(gl.FRAMEBUFFER);

        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        if (stH !== gl.FRAMEBUFFER_COMPLETE || stV !== gl.FRAMEBUFFER_COMPLETE) {
          fboOk = false;
          fboBroken = true;
          return false;
        }
        fboW = fw;
        fboH_sz = fh;
        fboOk = true;
        return true;
      } catch (_) {
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        fboOk = false;
        fboBroken = true;
        return false;
      }
    }

    function drawClampedToSrcCanvas(srcEl, sx, sy, sw, sh, dx, dy, dw, dh, targetW, targetH) {
      srcCtx.drawImage(srcEl, sx, sy, sw, sh, dx, dy, dw, dh);
      if (dx > 0) srcCtx.drawImage(srcEl, sx, sy, 1, sh, 0, dy, dx, dh);
      if (dx + dw < targetW) srcCtx.drawImage(srcEl, sx + sw - 1, sy, 1, sh, dx + dw, dy, targetW - (dx + dw), dh);
      if (dy > 0) srcCtx.drawImage(srcEl, sx, sy, sw, 1, dx, 0, dw, dy);
      if (dy + dh < targetH) srcCtx.drawImage(srcEl, sx, sy + sh - 1, sw, 1, dx, dy + dh, dw, targetH - (dy + dh));

      if (dx > 0 && dy > 0) srcCtx.drawImage(srcEl, sx, sy, 1, 1, 0, 0, dx, dy);
      if (dx + dw < targetW && dy > 0) srcCtx.drawImage(srcEl, sx + sw - 1, sy, 1, 1, dx + dw, 0, targetW - (dx + dw), dy);
      if (dx > 0 && dy + dh < targetH) srcCtx.drawImage(srcEl, sx, sy + sh - 1, 1, 1, 0, dy + dh, dx, targetH - (dy + dh));
      if (dx + dw < targetW && dy + dh < targetH) srcCtx.drawImage(srcEl, sx + sw - 1, sy + sh - 1, 1, 1, dx + dw, dy + dh, targetW - (dx + dw), targetH - (dy + dh));
    }

    function drawPreSnapToSrcCanvas(wx, wy, dpr, padPhys, targetW, targetH) {
      if (!preSnap) return false;
      if (!preSnap.canvas && preSnap.rgba) {
        const sc = document.createElement("canvas");
        sc.width = preSnap.dw;
        sc.height = preSnap.dh;
        sc.getContext("2d", { alpha: false }).putImageData(new ImageData(preSnap.rgba, preSnap.dw, preSnap.dh), 0, 0);
        preSnap.canvas = sc;
      }
      if (!preSnap.canvas) return false;
      const sx = (wx - padPhys - preSnap.monX) / 2;
      const sy = (wy - padPhys - preSnap.monY) / 2;
      const sw = (window.innerWidth * dpr + 2 * padPhys) / 2;
      const sh = (window.innerHeight * dpr + 2 * padPhys) / 2;

      const csx = Math.max(0, sx);
      const csy = Math.max(0, sy);
      const cex = Math.min(preSnap.dw, sx + sw);
      const cey = Math.min(preSnap.dh, sy + sh);
      const csw = cex - csx;
      const csh = cey - csy;
      if (csw <= 0 || csh <= 0) return false;

      const scaleX = targetW / sw;
      const scaleY = targetH / sh;
      const dx = (csx - sx) * scaleX;
      const dy = (csy - sy) * scaleY;
      const dwDest = csw * scaleX;
      const dhDest = csh * scaleY;

      drawClampedToSrcCanvas(preSnap.canvas, csx, csy, csw, csh, dx, dy, dwDest, dhDest, targetW, targetH);
      return true;
    }

    function ensureFixedBackdropCanvasSize() {
      const dpr = window.devicePixelRatio || 1;
      const padPhys = Math.round(PAD_CSS * dpr);
      const targetW = Math.max(8, Math.round(window.innerWidth + 2 * PAD_CSS));
      const targetH = Math.max(8, Math.round(window.innerHeight + 2 * PAD_CSS));
      if (srcCanvas.width !== targetW || srcCanvas.height !== targetH) {
        let oldW = srcCanvas.width;
        let oldH = srcCanvas.height;
        let hasPrev = false;
        if (directTex && directTex.w > 0 && directTex.h > 0) {
          oldW = directTex.w;
          oldH = directTex.h;
          prevSrcCanvas.width = oldW;
          prevSrcCanvas.height = oldH;
          const clamped = new Uint8ClampedArray(
            directTex.data.buffer,
            directTex.data.byteOffset,
            directTex.data.byteLength
          );
          prevSrcCtx.putImageData(new ImageData(clamped, oldW, oldH), 0, 0);
          directTex = null;
          awaitingLiveBackdrop = true;
          hasPrev = true;
        } else if (oldW > 0 && oldH > 0) {
          prevSrcCanvas.width = oldW;
          prevSrcCanvas.height = oldH;
          prevSrcCtx.drawImage(srcCanvas, 0, 0);
          awaitingLiveBackdrop = true;
          hasPrev = true;
        } else {
          awaitingLiveBackdrop = true;
        }

        srcCanvas.width = targetW;
        srcCanvas.height = targetH;

        const pos = latestWinPos || (preSnap ? { x: preSnap.winX, y: preSnap.winY } : null);
        if (!pos || !drawPreSnapToSrcCanvas(pos.x, pos.y, dpr, padPhys, targetW, targetH)) {
          if (hasPrev) {
            srcCtx.drawImage(prevSrcCanvas, 0, 0, oldW, oldH, 0, 0, targetW, targetH);
          } else {
            srcCtx.fillStyle = fallbackBgCss;
            srcCtx.fillRect(0, 0, targetW, targetH);
          }
        }
      }
      return { dpr, padPhys, targetW, targetH };
    }

    function renderGlassFrame() {
      if (nativeBackdropEnabled) return;
      ensureRendererInitialized();
      const activeTuning = getActiveTuning();
      const cropPos = pendingMovePos || latestWinPos || (preSnap ? { x: preSnap.winX, y: preSnap.winY } : null);
      const inTransition = Date.now() < inViewTransitionUntil || awaitingLiveBackdrop;
      const canUseGpuPreSnap = Boolean(
        gl && glProgram && preSnap && preSnap.gpuReady && cropPos && (isDragging || inTransition)
      );
      if (!canUseGpuPreSnap && !directTex && (srcCanvas.width <= 0 || srcCanvas.height <= 0)) return;
      const W = Math.max(1, window.innerWidth);
      const H = Math.max(1, window.innerHeight);
      const dpr = window.devicePixelRatio || 1;
      const modeInt = getModeInt();

      if (gl && glProgram) {
        const bw = Math.max(1, Math.round(W * dpr));
        const bh = Math.max(1, Math.round(H * dpr));
        if (bgCanvas.width !== bw || bgCanvas.height !== bh) {
          bgCanvas.width = bw;
          bgCanvas.height = bh;
        }

        let mainTex = glTex;
        let blurTex = texV;
        let hasBlur = false;
        let cropU0 = 0.0;
        let cropV0 = 0.0;
        let cropUw = 1.0;
        let cropVh = 1.0;

        if (canUseGpuPreSnap) {
          const padPhys = Math.round(PAD_CSS * dpr);
          const div = preSnap.div || 2;
          const sx = (cropPos.x - padPhys - preSnap.monX) / div;
          const sy = (cropPos.y - padPhys - preSnap.monY) / div;
          const sw = (W * dpr + 2 * padPhys) / div;
          const sh = (H * dpr + 2 * padPhys) / div;
          cropU0 = sx / preSnap.dw;
          cropV0 = sy / preSnap.dh;
          cropUw = sw / preSnap.dw;
          cropVh = sh / preSnap.dh;

          const bScale = Math.max(0.0, activeTuning.blurScale);
          if (preSnap.blurScaleUsed !== bScale) {
            blurPreSnapGpu(preSnap, bScale);
          }
          mainTex = glPreSnapTex;
          blurTex = preSnapTexV;
          hasBlur = Boolean(preSnap.hasBlur && preSnapTexV);
        } else {
          const texW = directTex ? directTex.w : srcCanvas.width;
          const texH_in = directTex ? directTex.h : srcCanvas.height;

          gl.activeTexture(gl.TEXTURE0);
          gl.bindTexture(gl.TEXTURE_2D, glTex);
          if (directTex) {
            gl.texImage2D(
              gl.TEXTURE_2D,
              0,
              gl.RGBA,
              directTex.w,
              directTex.h,
              0,
              gl.RGBA,
              gl.UNSIGNED_BYTE,
              directTex.data
            );
          } else {
            gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, srcCanvas);
          }

          hasBlur = ensureBlurFbos(texW, texH_in);
          if (hasBlur) {
            runTwoPassBlur(
              glTex,
              fboH,
              texH,
              fboV,
              texV,
              fboW,
              fboH_sz,
              Math.max(0.0, activeTuning.blurScale),
              1.0
            );
          }
        }

        // Pass 3: 主液态玻璃合成
        gl.viewport(0, 0, bw, bh);
        gl.clearColor(0, 0, 0, 0);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.useProgram(glProgram);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, mainTex);
        gl.uniform1i(glUniforms.uTex, 0);
        if (hasBlur && blurTex) {
          gl.activeTexture(gl.TEXTURE1);
          gl.bindTexture(gl.TEXTURE_2D, blurTex);
          gl.uniform1i(glUniforms.uBlurTex, 1);
          gl.uniform1i(glUniforms.uHasBlurTex, 1);
        } else {
          gl.uniform1i(glUniforms.uHasBlurTex, 0);
        }
        gl.uniform2f(glUniforms.uRes, W, H);
        gl.uniform1f(glUniforms.uPad, PAD_CSS);
        gl.uniform1i(glUniforms.uMode, modeInt);
        gl.uniform1f(glUniforms.uEarMix, (modeInt === 1 || modeInt === 2 || modeInt === 3) ? earMix : 0.0);
        gl.uniform1f(glUniforms.uBeakPos, Number(getBeakPos()) || 40.0);
        gl.uniform2f(glUniforms.uBlurRange, blurRange[0], blurRange[1]);
        gl.uniform2f(glUniforms.uTintRange, tintRange[0], tintRange[1]);
        gl.uniform3f(glUniforms.uTintColor, tintColor[0], tintColor[1], tintColor[2]);
        gl.uniform2f(glUniforms.uPointer, ptrX, ptrY);
        gl.uniform1f(glUniforms.uPointerActive, ptrActive);
        gl.uniform2f(glUniforms.uClickPos, clickX, clickY);
        gl.uniform1f(glUniforms.uClickPulse, clickPulse);
        gl.uniform4f(glUniforms.uSnapCrop, cropU0, cropV0, cropUw, cropVh);
        gl.uniform1f(glUniforms.uRefractPx, activeTuning.refractPx);
        gl.uniform1f(glUniforms.uThickness, activeTuning.thickness);
        gl.uniform1f(glUniforms.uBlurScale, activeTuning.blurScale);
        gl.uniform1f(glUniforms.uSaturation, activeTuning.saturation);
        gl.uniform1f(glUniforms.uDispPx, activeTuning.dispPx);
        gl.uniform1f(glUniforms.uTintMax, activeTuning.tintMax);
        gl.uniform1f(glUniforms.uElasticity, activeTuning.elasticity);
        gl.uniform1f(glUniforms.uLightFrost, activeTuning.lightFrost);
        gl.uniform1f(glUniforms.uLgLight, (!nativeBackdropEnabled && lgLightActive) ? 1.0 : 0.0);
        gl.uniform1f(glUniforms.uEdgeSpec, activeTuning.edgeSpec);
        gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
      } else if (fallback2dCtx) {
        if (bgCanvas.width !== srcCanvas.width || bgCanvas.height !== srcCanvas.height) {
          bgCanvas.width = srcCanvas.width;
          bgCanvas.height = srcCanvas.height;
        }
        fallback2dCtx.drawImage(srcCanvas, 0, 0);
      }
    }

    function flushMoveFrame() {
      moveRafId = 0;
      if (!preSnap || !pendingMovePos) return;
      if (gl && glProgram && preSnap.gpuReady) {
        renderGlassFrame();
        return;
      }
      const { x: wx, y: wy } = pendingMovePos;
      directTex = null;
      const { dpr, padPhys, targetW, targetH } = ensureFixedBackdropCanvasSize();
      if (drawPreSnapToSrcCanvas(wx, wy, dpr, padPhys, targetW, targetH)) {
        renderGlassFrame();
      }
    }

    function scheduleMoveFrame(wx, wy) {
      latestWinPos = { x: wx, y: wy };
      pendingMovePos = latestWinPos;
      if (!preSnap) return;
      if (!moveRafId) {
        moveRafId = requestAnimationFrame(flushMoveFrame);
      }
    }

    async function prepMonitorSnapshot(force = false) {
      if (nativeBackdropEnabled || staticBackdrop || !enableDrag || snapBusy || !window.__TAURI__) return;
      if (!force && !preSnapStale && preSnap && Date.now() - preSnapTs < 3000) return;
      ensureRendererInitialized();
      snapBusy = true;
      try {
        const buf = await invoke("capture_monitor_snapshot");
        if (buf && buf.byteLength > 36) {
          const dv = new DataView(buf);
          const monX = dv.getInt32(0, true);
          const monY = dv.getInt32(4, true);
          const dw = dv.getUint32(8, true);
          const dh = dv.getUint32(12, true);
          const div = dv.getUint32(16, true);
          const winX = dv.getInt32(20, true);
          const winY = dv.getInt32(24, true);
          const monW = dv.getUint32(28, true);
          const monH = dv.getUint32(32, true);
          if (dw > 0 && dh > 0 && div > 0 && monW > 0 && monH > 0 && buf.byteLength >= 36 + dw * dh * 4) {
            const rgba = new Uint8ClampedArray(buf, 36, dw * dh * 4);
            let sc = null;
            if (!(gl && glProgram)) {
              sc = document.createElement("canvas");
              sc.width = dw;
              sc.height = dh;
              sc.getContext("2d", { alpha: false }).putImageData(new ImageData(rgba, dw, dh), 0, 0);
            }
            preSnap = {
              canvas: sc,
              rgba,
              monX,
              monY,
              dw,
              dh,
              div,
              winX,
              winY,
              monW,
              monH,
              gpuReady: false,
              hasBlur: false,
              blurScaleUsed: -1,
            };
            if (!latestWinPos) {
              latestWinPos = { x: winX, y: winY };
            }
            preSnapStale = false;
            uploadPreSnapToGpu(preSnap);
            preSnapTs = Date.now();
            if (isDragging && pendingMovePos && !moveRafId) {
              moveRafId = requestAnimationFrame(flushMoveFrame);
            }
          }
        }
      } catch (_) {
      } finally {
        snapBusy = false;
      }
    }

    async function refreshBackdrop(force = false) {
      if (nativeBackdropEnabled) return;
      if (paused && !force) return;
      if ((isDragging && !dragMoved && Date.now() - dragStartTs > 700) ||
          (isDragging && dragMoved && Date.now() - lastWinMovedTs > 1500)) {
        isDragging = false;
        dragMoved = false;
        setDraggingClass(false);
      }
      if (isTakingShot || isDragging || !window.__TAURI__) return;
      ensureRendererInitialized();
      if (capturingBg) {
        backdropQueued = true;
        if (force) backdropQueuedForce = true;
        return;
      }
      capturingBg = true;
      backdropQueued = false;
      const runForce = force || backdropQueuedForce;
      backdropQueuedForce = false;
      const myEpoch = dragEpoch;
      try {
        const buf = await invoke("capture_backdrop", { force: runForce });
        if (isTakingShot || isDragging || myEpoch !== dragEpoch) return;
        if (buf && buf.byteLength > 28) {
          const dv = new DataView(buf);
          const w = dv.getUint32(0, true);
          const h = dv.getUint32(4, true);
          const offXPhys = dv.getInt32(12, true);
          const offYPhys = dv.getInt32(16, true);
          if (w > 0 && h > 0 && buf.byteLength >= 28 + w * h * 4) {
            fastUntilTs = Math.max(fastUntilTs, Date.now() + 650);
            const { dpr, padPhys, targetW, targetH } = ensureFixedBackdropCanvasSize();
            const rgbaBytes = new Uint8Array(buf, 28, w * h * 4);
            updateBgLumaFromRgba(rgbaBytes, w, h);
            const img = new ImageData(new Uint8ClampedArray(buf, 28, w * h * 4), w, h);
            if (gl && glProgram && w === targetW && h === targetH && offXPhys === -padPhys && offYPhys === -padPhys) {
              directTex = { data: rgbaBytes, w, h };
              awaitingLiveBackdrop = false;
              inViewTransitionUntil = 0;
            } else {
              directTex = null;
              awaitingLiveBackdrop = false;
              inViewTransitionUntil = 0;
              if (w === targetW && h === targetH && offXPhys === -padPhys && offYPhys === -padPhys) {
                srcCtx.putImageData(img, 0, 0);
              } else {
                if (tmpBackdropCanvas.width !== w || tmpBackdropCanvas.height !== h) {
                  tmpBackdropCanvas.width = w;
                  tmpBackdropCanvas.height = h;
                }
                tmpBackdropCtx.putImageData(img, 0, 0);
                const dx = Math.round((offXPhys + padPhys) / dpr);
                const dy = Math.round((offYPhys + padPhys) / dpr);
                drawClampedToSrcCanvas(tmpBackdropCanvas, 0, 0, w, h, dx, dy, w, h, targetW, targetH);
              }
            }
            renderGlassFrame();
            if (!firstFrameRendered) {
              firstFrameRendered = true;
              if (firstFrameResolve) {
                firstFrameResolve(true);
                firstFrameResolve = null;
              }
            }
            if (preSnapStale && !isDragging && !isTakingShot && !paused) {
              prepMonitorSnapshot(true);
            }
          }
        }
      } catch (_) {
      } finally {
        capturingBg = false;
        if (backdropQueued && !isTakingShot && !isDragging && !paused) {
          const nextForce = backdropQueuedForce;
          backdropQueued = false;
          backdropQueuedForce = false;
          if (queuedBackdropTimer) clearTimeout(queuedBackdropTimer);
          queuedBackdropTimer = setTimeout(() => {
            queuedBackdropTimer = 0;
            if (!paused && !nativeBackdropEnabled) refreshBackdrop(nextForce);
          }, 0);
        }
      }
    }

    function scheduleNextBackdrop() {
      if (nativeBackdropEnabled || paused || staticBackdrop) return;
      if (backdropTimer) {
        clearTimeout(backdropTimer);
        backdropTimer = 0;
      }
      if (queuedBackdropTimer) {
        clearTimeout(queuedBackdropTimer);
        queuedBackdropTimer = 0;
      }
      if (bootStartTimer) {
        clearTimeout(bootStartTimer);
        bootStartTimer = 0;
      }
      const run = async () => {
        backdropTimer = 0;
        if (paused) return;
        const t0 = performance.now();
        await refreshBackdrop(false);
        const elapsed = performance.now() - t0;
        const budget = Date.now() < fastUntilTs ? 16 : 50;
        const delay = Math.max(0, budget - elapsed);
        function stopAllLoopsAndTimers() {
      isDragging = false;
      dragMoved = false;
      setDraggingClass(false);
      stopDragSnapLoop();
      backdropQueued = false;
      backdropQueuedForce = false;
      pendingMovePos = null;
      if (backdropTimer) {
        clearTimeout(backdropTimer);
        backdropTimer = 0;
      }
      if (queuedBackdropTimer) {
        clearTimeout(queuedBackdropTimer);
        queuedBackdropTimer = 0;
      }
      if (bootStartTimer) {
        clearTimeout(bootStartTimer);
        bootStartTimer = 0;
      }
      if (resumeSnapTimer) {
        clearTimeout(resumeSnapTimer);
        resumeSnapTimer = 0;
      }
      if (dragEndSnapTimer) {
        clearTimeout(dragEndSnapTimer);
        dragEndSnapTimer = 0;
      }
      if (dirtySnapTimer) {
        clearTimeout(dirtySnapTimer);
        dirtySnapTimer = 0;
      }
      if (bgChangedTrailTimer) {
        clearTimeout(bgChangedTrailTimer);
        bgChangedTrailTimer = 0;
      }
      if (moveRafId) {
        cancelAnimationFrame(moveRafId);
        moveRafId = 0;
      }
      if (earSpringRaf) {
        cancelAnimationFrame(earSpringRaf);
        earSpringRaf = 0;
      }
      if (ptrRaf) {
        cancelAnimationFrame(ptrRaf);
        ptrRaf = 0;
      }
      if (clickRaf) {
        cancelAnimationFrame(clickRaf);
        clickRaf = 0;
      }
    }

    if (!paused) {
          backdropTimer = setTimeout(run, delay);
        }
      };
      const delay = Date.now() < fastUntilTs ? 16 : 50;
      backdropTimer = setTimeout(run, delay);
    }

    function stopDragSnapLoop() {
      if (dragSnapInterval) {
        clearInterval(dragSnapInterval);
        dragSnapInterval = 0;
      }
    }

    function startDragSnapLoop() {
      if (dragSnapInterval || nativeBackdropEnabled || staticBackdrop) return;
      dragSnapInterval = setInterval(() => {
        if (!isDragging || nativeBackdropEnabled || staticBackdrop || paused || isTakingShot) {
          stopDragSnapLoop();
          return;
        }
        prepMonitorSnapshot(true);
      }, 1200);
    }

    function beginDrag() {
      if (dragEndSnapTimer) {
        clearTimeout(dragEndSnapTimer);
        dragEndSnapTimer = 0;
      }
      if (dirtySnapTimer) {
        clearTimeout(dirtySnapTimer);
        dirtySnapTimer = 0;
      }
      isDragging = true;
      dragMoved = false;
      dragStartTs = Date.now();
      dragEpoch++;
      setDraggingClass(true);
      releaseClickPulse();
      startDragSnapLoop();
      const dragPromise = getWin()?.startDragging();
      if (dragPromise && typeof dragPromise.catch === "function") {
        dragPromise.catch(() => {
          isDragging = false;
          dragMoved = false;
          setDraggingClass(false);
          stopDragSnapLoop();
        });
      }
      if (!preSnap || preSnapStale || Date.now() - preSnapTs > 2500) {
        prepMonitorSnapshot(true);
      }
    }

    function tickPointer(ts) {
      ptrRaf = 0;
      if (!ptrLastTs) ptrLastTs = ts;
      const dt = Math.min(0.05, Math.max(0.001, (ts - ptrLastTs) / 1000));
      ptrLastTs = ts;
      const diff = ptrTarget - ptrActive;
      if (Math.abs(diff) <= 0.01) {
        ptrActive = ptrTarget;
        ptrLastTs = 0;
        renderGlassFrame();
        return;
      }
      ptrActive += diff * Math.min(1.0, dt * 14.0);
      renderGlassFrame();
      ptrRaf = requestAnimationFrame(tickPointer);
    }

    function schedulePointerTick() {
      if (!ptrRaf) {
        ptrLastTs = 0;
        ptrRaf = requestAnimationFrame(tickPointer);
      }
    }

    function tickClickSpring(ts) {
      clickRaf = 0;
      if (!clickLastTs) clickLastTs = ts;
      const dt = Math.min(0.032, Math.max(0.001, (ts - clickLastTs) / 1000));
      clickLastTs = ts;

      if (clickDown && !isDragging && clickPulse > 0.92 && clickTarget > 0.5) {
        // 保持按下微膨胀态直至松手
      }

      const stiffness = 280;
      const damping = 16;
      const accel = stiffness * (clickTarget - clickPulse) - damping * clickVel;
      clickVel += accel * dt;
      clickPulse += clickVel * dt;

      if (
        !clickDown
        && Math.abs(clickTarget - clickPulse) < 0.002
        && Math.abs(clickVel) < 0.002
      ) {
        clickPulse = 0.0;
        clickVel = 0.0;
        clickLastTs = 0;
        renderGlassFrame();
        return;
      }
      renderGlassFrame();
      clickRaf = requestAnimationFrame(tickClickSpring);
    }

    function scheduleClickSpring() {
      if (!clickRaf) {
        clickLastTs = 0;
        clickRaf = requestAnimationFrame(tickClickSpring);
      }
    }

    function triggerClickPulse(clientX, clientY) {
      if (nativeBackdropEnabled || paused) return;
      if (getActiveTuning().elasticity <= 0.001) return;
      clickX = Math.max(0, Math.min(1, clientX / Math.max(1, window.innerWidth)));
      clickY = Math.max(0, Math.min(1, clientY / Math.max(1, window.innerHeight)));
      clickDown = true;
      clickTarget = 1.0;
      clickVel = Math.max(clickVel, 5.5);
      scheduleClickSpring();
    }

    function releaseClickPulse() {
      if (!clickDown && clickTarget === 0.0) return;
      clickDown = false;
      clickTarget = 0.0;
      if (Math.abs(clickPulse) > 0.001 || Math.abs(clickVel) > 0.001) {
        scheduleClickSpring();
      }
    }

    window.addEventListener("pointerdown", (e) => {
      if (e.button !== 0) return;
      triggerClickPulse(e.clientX, e.clientY);
    }, true);
    window.addEventListener("pointerup", releaseClickPulse, true);
    window.addEventListener("mouseup", releaseClickPulse, true);

    window.addEventListener("mousemove", (e) => {
      if (paused || nativeBackdropEnabled) return;
      ptrX = Math.max(0, Math.min(1, e.clientX / Math.max(1, window.innerWidth)));
      ptrY = Math.max(0, Math.min(1, e.clientY / Math.max(1, window.innerHeight)));
      ptrTarget = 1.0;
      schedulePointerTick();
    });
    document.addEventListener("mouseleave", () => {
      if (paused || nativeBackdropEnabled) return;
      ptrTarget = 0.0;
      schedulePointerTick();
    });
    window.addEventListener("blur", () => {
      if (paused || nativeBackdropEnabled) return;
      ptrTarget = 0.0;
      schedulePointerTick();
      releaseClickPulse();
    });

    window.addEventListener("resize", () => {
      if (paused || nativeBackdropEnabled) return;
      ensureFixedBackdropCanvasSize();
      renderGlassFrame();
    });

    if (enableDrag) {
      const dragEl = opts.dragTarget || document.body;
      dragEl.addEventListener("mouseenter", () => {
        if (paused || nativeBackdropEnabled) return;
        prepMonitorSnapshot(preSnapStale);
      });
      dragEl.addEventListener("mousedown", (e) => {
        if (e.button !== 0 || e.detail > 1) return;
        if (!shouldStartDrag(e)) return;
        e.preventDefault();
        beginDrag();
      });

      const clearIdleDrag = () => {
        isDragging = false;
        dragMoved = false;
        setDraggingClass(false);
        stopDragSnapLoop();
      };
      window.addEventListener("mouseup", clearIdleDrag);
      window.addEventListener("pointerup", clearIdleDrag);
      window.addEventListener("blur", clearIdleDrag);

      listenWin("win-moved", (e) => {
        if (Array.isArray(e.payload) && e.payload.length >= 2) {
          const wx = e.payload[0];
          const wy = e.payload[1];
          if (Date.now() >= inViewTransitionUntil) {
            isDragging = true;
            dragMoved = true;
            setDraggingClass(true);
            startDragSnapLoop();
            if (enableSpringEar && typeof opts.getViewModeName === "function") {
              updateEarTargetFromPos(wx, wy, opts.getViewModeName());
            }
          }
          lastWinMovedTs = Date.now();
          dragEpoch++;
          scheduleMoveFrame(wx, wy);
        }
      });

      listenWin("drag-ended", () => {
        const handoffPos = pendingMovePos || latestWinPos;
        isDragging = false;
        dragMoved = false;
        setDraggingClass(false);
        stopDragSnapLoop();
        pendingMovePos = null;
        releaseClickPulse();
        dragEpoch++;
        if (moveRafId) {
          cancelAnimationFrame(moveRafId);
          moveRafId = 0;
        }
        if (handoffPos && preSnap) {
          directTex = null;
          awaitingLiveBackdrop = true;
          if (!(gl && glProgram && preSnap.gpuReady)) {
            const { dpr, padPhys, targetW, targetH } = ensureFixedBackdropCanvasSize();
            drawPreSnapToSrcCanvas(handoffPos.x, handoffPos.y, dpr, padPhys, targetW, targetH);
          }
          renderGlassFrame();
        }
        if (!staticBackdrop) {
          fastUntilTs = Math.max(fastUntilTs, Date.now() + 650);
          refreshBackdrop(true);
          if (dragEndSnapTimer) clearTimeout(dragEndSnapTimer);
          dragEndSnapTimer = setTimeout(() => {
            dragEndSnapTimer = 0;
            if (!isDragging) prepMonitorSnapshot(true);
          }, 180);
        }
      });
    }

    listenWin("backdrop-dirty", () => {
      preSnap = null;
      preSnapTs = 0;
      preSnapStale = false;
      fastUntilTs = Math.max(fastUntilTs, Date.now() + 650);
      if (dirtySnapTimer) {
        clearTimeout(dirtySnapTimer);
        dirtySnapTimer = 0;
      }
      if (!nativeBackdropEnabled && !paused) {
        ensureFixedBackdropCanvasSize();
        renderGlassFrame();
        if (!staticBackdrop) {
          refreshBackdrop(false);
          scheduleNextBackdrop();
          dirtySnapTimer = setTimeout(() => {
            dirtySnapTimer = 0;
            if (!staticBackdrop && !isDragging && !isTakingShot && !paused) prepMonitorSnapshot(true);
          }, 160);
        }
      }
    });

    function triggerBgChangedRefresh() {
      if (nativeBackdropEnabled || paused || isDragging || isTakingShot || staticBackdrop) return;
      lastBgChangedTs = performance.now();
      lastLumaSampleTs = 0;
      preSnapStale = true;
      fastUntilTs = Math.max(fastUntilTs, Date.now() + 650);
      refreshBackdrop(false);
    }

    listenWin("glass-bg-changed", () => {
      if (nativeBackdropEnabled || paused || isDragging || isTakingShot || staticBackdrop) return;
      const now = performance.now();
      const elapsed = now - lastBgChangedTs;
      if (elapsed >= 60) {
        if (bgChangedTrailTimer) {
          clearTimeout(bgChangedTrailTimer);
          bgChangedTrailTimer = 0;
        }
        triggerBgChangedRefresh();
      } else if (!bgChangedTrailTimer) {
        const waitMs = Math.max(1, Math.ceil(60 - elapsed));
        bgChangedTrailTimer = setTimeout(() => {
          bgChangedTrailTimer = 0;
          triggerBgChangedRefresh();
        }, waitMs);
      }
    });

    function sanitizeProfile(patch, base) {
      const num = (k, def, min, max) => {
        const v = Number(patch[k]);
        return Number.isFinite(v) ? Math.min(max, Math.max(min, v)) : def;
      };
      const rawTint = patch.tintMax !== undefined ? Number(patch.tintMax) : base.tintMax;
      const rawAdapt = patch.autoAdaptFg !== undefined
        ? String(patch.autoAdaptFg || base.autoAdaptFg)
        : base.autoAdaptFg;
      return {
        refractPx: num("refractPx", base.refractPx, 0.0, 80.0),
        thickness: num("thickness", base.thickness, 0.20, 6.0),
        blurScale: num("blurScale", base.blurScale, 0.0, 4.0),
        saturation: num("saturation", base.saturation, 0.0, 3.0),
        dispPx: num("dispPx", base.dispPx, 0.0, 12.0),
        tintMax: (Number.isFinite(rawTint) && rawTint >= 0) ? Math.min(0.95, Math.max(0.0, rawTint)) : -1.0,
        elasticity: num("elasticity", base.elasticity, 0.0, 0.5),
        cardTint: num("cardTint", base.cardTint, -0.60, 0.60),
        cardSpec: num("cardSpec", base.cardSpec, 0.0, 0.80),
        lightFrost: num("lightFrost", base.lightFrost, 0.0, 1.0),
        edgeSpec: num("edgeSpec", base.edgeSpec, 0.0, 2.5),
        cardBlur: num("cardBlur", base.cardBlur, 0.0, 24.0),
        autoAdaptFg: (rawAdapt === "dark" || rawAdapt === "light") ? rawAdapt : "auto",
        lumaThreshold: num("lumaThreshold", base.lumaThreshold, 0.35, 0.80),
      };
    }

    function syncAdaptFromProfile(p) {
      if (!p || typeof p !== "object") return;
      if (p.autoAdaptFg !== undefined) {
        const rawAdapt = String(p.autoAdaptFg || DEFAULT_TUNING.autoAdaptFg);
        adaptConfig.autoAdaptFg = (rawAdapt === "dark" || rawAdapt === "light") ? rawAdapt : "auto";
      }
      if (p.lumaThreshold !== undefined) {
        const thr = Number(p.lumaThreshold);
        if (Number.isFinite(thr)) {
          adaptConfig.lumaThreshold = Math.min(0.80, Math.max(0.35, thr));
        }
      }
    }

    function setTuning(obj, mode) {
      if (!obj || typeof obj !== "object") {
        if (mode === "dark") {
          tuningProfiles.dark = { ...DEFAULT_DARK_TUNING };
        } else if (mode === "light") {
          tuningProfiles.light = { ...DEFAULT_LIGHT_TUNING };
        } else {
          tuningProfiles = {
            dark: { ...DEFAULT_DARK_TUNING },
            light: { ...DEFAULT_LIGHT_TUNING },
          };
          adaptConfig = {
            autoAdaptFg: DEFAULT_TUNING.autoAdaptFg,
            lumaThreshold: DEFAULT_TUNING.lumaThreshold,
          };
        }
      } else if ("dark" in obj || "light" in obj) {
        if ("dark" in obj) {
          tuningProfiles.dark = (obj.dark && typeof obj.dark === "object")
            ? sanitizeProfile(obj.dark, tuningProfiles.dark)
            : { ...DEFAULT_DARK_TUNING };
        }
        if ("light" in obj) {
          tuningProfiles.light = (obj.light && typeof obj.light === "object")
            ? sanitizeProfile(obj.light, tuningProfiles.light)
            : { ...DEFAULT_LIGHT_TUNING };
        }
        const editKey = (obj.activeEditMode === "light" || obj.activeEditMode === "dark")
          ? obj.activeEditMode
          : activeTuningMode();
        const adaptSrc = (obj[editKey] && typeof obj[editKey] === "object")
          ? obj[editKey]
          : (obj.dark || obj.light || obj);
        syncAdaptFromProfile(adaptSrc);
        if (obj.autoAdaptFg !== undefined || obj.lumaThreshold !== undefined) {
          syncAdaptFromProfile(obj);
        }
      } else {
        const targetMode = (mode === "dark" || mode === "light") ? mode : activeTuningMode();
        tuningProfiles[targetMode] = sanitizeProfile(obj, tuningProfiles[targetMode]);
        syncAdaptFromProfile(tuningProfiles[targetMode]);
      }
      applyCssTuningVars();
      if (!nativeBackdropEnabled && !paused) {
        renderGlassFrame();
      }
    }

    function getTuning(mode) {
      if (mode === "dark" || mode === "light") {
        return { ...tuningProfiles[mode], ...adaptConfig };
      }
      return {
        dark: { ...tuningProfiles.dark },
        light: { ...tuningProfiles.light },
        activeMode: activeTuningMode(),
      };
    }

    async function captureBackdropOnce() {
      if (nativeBackdropEnabled || firstFrameRendered) return;
      if (!capturingBg) {
        await refreshBackdrop(true);
      } else {
        await firstFramePromise;
      }
    }

    if (window.__TAURI__) {
      invoke("get_debug_glass_tuning")?.then((t) => {
        if (t) setTuning(t);
      }).catch(() => {});
      const onDebugTuningMsg = (e) => {
        setTuning(e?.payload ?? null);
      };
      listenGlobal("glass-tuning-updated", onDebugTuningMsg);
      listenGlobal("debug-glass-tuning", onDebugTuningMsg);
    }

    function stopAllLoopsAndTimers() {
      isDragging = false;
      dragMoved = false;
      setDraggingClass(false);
      stopDragSnapLoop();
      backdropQueued = false;
      backdropQueuedForce = false;
      pendingMovePos = null;
      if (backdropTimer) {
        clearTimeout(backdropTimer);
        backdropTimer = 0;
      }
      if (queuedBackdropTimer) {
        clearTimeout(queuedBackdropTimer);
        queuedBackdropTimer = 0;
      }
      if (bootStartTimer) {
        clearTimeout(bootStartTimer);
        bootStartTimer = 0;
      }
      if (resumeSnapTimer) {
        clearTimeout(resumeSnapTimer);
        resumeSnapTimer = 0;
      }
      if (dragEndSnapTimer) {
        clearTimeout(dragEndSnapTimer);
        dragEndSnapTimer = 0;
      }
      if (dirtySnapTimer) {
        clearTimeout(dirtySnapTimer);
        dirtySnapTimer = 0;
      }
      if (bgChangedTrailTimer) {
        clearTimeout(bgChangedTrailTimer);
        bgChangedTrailTimer = 0;
      }
      if (moveRafId) {
        cancelAnimationFrame(moveRafId);
        moveRafId = 0;
      }
      if (earSpringRaf) {
        cancelAnimationFrame(earSpringRaf);
        earSpringRaf = 0;
      }
      if (ptrRaf) {
        cancelAnimationFrame(ptrRaf);
        ptrRaf = 0;
      }
      if (clickRaf) {
        cancelAnimationFrame(clickRaf);
        clickRaf = 0;
      }
    }

    if (!paused) {
      bootStartTimer = setTimeout(() => {
        bootStartTimer = 0;
        if (paused || nativeBackdropEnabled) return;
        refreshBackdrop(true);
        scheduleNextBackdrop();
      }, 60);
    }

    return {
      render: renderGlassFrame,
      setTuning,
      getTuning,
      captureBackdropOnce,
      ensureCanvasSize: ensureFixedBackdropCanvasSize,
      refreshBackdrop,
      prepMonitorSnapshot,
      beginDrag,
      setEarTargetImmediate,
      updateEarTargetFromPos,
      setInViewTransition(ms) {
        inViewTransitionUntil = Date.now() + ms;
        awaitingLiveBackdrop = true;
      },
      resetDragState() {
        isDragging = false;
        dragMoved = false;
        setDraggingClass(false);
        stopDragSnapLoop();
        dragEpoch++;
      },
      setTakingShot(v) {
        isTakingShot = Boolean(v);
      },
      hasPreSnap() {
        return Boolean(preSnap);
      },
      commitDirectTexToCanvas() {
        if (directTex && directTex.w === srcCanvas.width && directTex.h === srcCanvas.height) {
          const clamped = new Uint8ClampedArray(
            directTex.data.buffer,
            directTex.data.byteOffset,
            directTex.data.byteLength
          );
          srcCtx.putImageData(new ImageData(clamped, directTex.w, directTex.h), 0, 0);
        }
        directTex = null;
      },
      pause() {
        explicitlyPaused = true;
        paused = true;
        stopAllLoopsAndTimers();
        ptrTarget = 0.0;
        ptrActive = 0.0;
        ptrLastTs = 0;
        clickDown = false;
        clickTarget = 0.0;
        clickPulse = 0.0;
        clickVel = 0.0;
        clickLastTs = 0;
        preSnap = null;
        preSnapTs = 0;
        preSnapStale = false;
        latestWinPos = null;
        directTex = null;
      },
      async resume() {
        explicitlyPaused = false;
        if (nativeBackdropEnabled) {
          paused = true;
          return;
        }
        paused = false;
        if (backdropTimer) {
          clearTimeout(backdropTimer);
          backdropTimer = 0;
        }
        if (resumeSnapTimer) {
          clearTimeout(resumeSnapTimer);
          resumeSnapTimer = 0;
        }
        ensureRendererInitialized();
        ensureFixedBackdropCanvasSize();
        fastUntilTs = Math.max(fastUntilTs, Date.now() + 650);
        await refreshBackdrop(true);
        if (paused || nativeBackdropEnabled) return;
        scheduleNextBackdrop();
        if (!staticBackdrop && enableDrag) {
          resumeSnapTimer = setTimeout(() => {
            resumeSnapTimer = 0;
            if (!paused && !nativeBackdropEnabled && !staticBackdrop) {
              prepMonitorSnapshot(false);
            }
          }, 120);
        }
      },
      setColorScheme(scheme) {
        colorScheme = (scheme === "dark" || scheme === "light") ? scheme : "system";
        syncNativeLightClass();
      },
      setNativeBackdrop(enabled, material) {
        const useNative = Boolean(enabled) && material !== "liquid_glass";
        const mat = material || "liquid_glass";
        document.body.classList.remove("mat-liquid_glass", "mat-acrylic", "mat-mica", "mat-blur");
        if (useNative) {
          nativeBackdropEnabled = true;
          lgLightActive = false;
          document.body.classList.remove("lg-light");
          paused = true;
          stopAllLoopsAndTimers();
          bgCanvas.style.display = "none";
          document.body.classList.add("native-backdrop", `mat-${mat}`);
          syncNativeLightClass();
        } else {
          const wasNative = nativeBackdropEnabled;
          nativeBackdropEnabled = false;
          document.body.classList.remove("native-backdrop", "native-light");
          bgCanvas.style.display = "";
          applyCssTuningVars();
          if (wasNative && !explicitlyPaused) {
            paused = false;
            ensureRendererInitialized();
            ensureFixedBackdropCanvasSize();
            fastUntilTs = Math.max(fastUntilTs, Date.now() + 650);
            refreshBackdrop(true);
            scheduleNextBackdrop();
          } else if (!explicitlyPaused) {
            ensureRendererInitialized();
            ensureFixedBackdropCanvasSize();
            renderGlassFrame();
          }
        }
      },
    };
  }

  window.LiquidGlass = { create };
})();
