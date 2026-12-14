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

    let capturingBg = false;
    let backdropQueued = false;
    let backdropQueuedForce = false;
    let preSnap = null;
    let preSnapTs = 0;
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
    let fastUntilTs = 0;
    let backdropTimer = 0;
    let directTex = null;
    let paused = opts.autoStart === false;
    let explicitlyPaused = opts.autoStart === false;
    let nativeBackdropEnabled = false;
    let colorScheme = "system";
    let inViewTransitionUntil = 0;
    const lightMql = window.matchMedia ? window.matchMedia("(prefers-color-scheme: light)") : null;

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
    let fallback2dCtx = null;

    let ptrX = 0.5;
    let ptrY = 0.5;
    let ptrActive = 0.0;
    let ptrTarget = 0.0;
    let ptrRaf = 0;
    let ptrLastTs = 0;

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
        float sdBubbleRightBeak(vec2 p, vec2 s, float beakPos) {
          float margin = 10.0;
          float bw = max(16.0, s.x - margin);
          float body = sdRoundedBox(
            p - vec2(0.5 * bw, 0.5 * s.y),
            vec2(0.5 * bw, 0.5 * s.y),
            15.0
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

        vec2 toUv(vec2 q) {
          return clamp((q + uPad) / (uRes + 2.0 * uPad), vec2(0.002), vec2(0.998));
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

          float eps = 0.75;
          float gx = shapeSdf(p + vec2(eps, 0.0), uRes, uMode, uEarMix, uBeakPos) - shapeSdf(p - vec2(eps, 0.0), uRes, uMode, uEarMix, uBeakPos);
          float gy = shapeSdf(p + vec2(0.0, eps), uRes, uMode, uEarMix, uBeakPos) - shapeSdf(p - vec2(0.0, eps), uRes, uMode, uEarMix, uBeakPos);
          vec2 g = vec2(gx, gy);
          float gLen = length(g);
          vec2 n = gLen > 1e-4 ? g / gLen : vec2(0.0, -1.0);

          float distIn = max(-d, 0.0);
          float rim = 13.5;
          float u = clamp(1.0 - distIn / rim, 0.0, 1.0);
          float seamFade = 1.0;
          if (uMode == 1) {
            seamFade = smoothstep(0.0, 3.5, p.y);
          } else if (uMode == 2) {
            seamFade = smoothstep(0.0, 3.5, uRes.x - p.x);
          } else if (uMode == 3) {
            seamFade = smoothstep(0.0, 3.5, p.x);
          }
          float lens = 1.0 - sqrt(max(0.0, 1.0 - u * u));
          float refractPx = 14.5 * lens * seamFade;
          float dispPx = 1.15 * lens * seamFade;
          vec2 sampleP = p - n * refractPx;

          float edgeMix = smoothstep(0.0, 16.0, distIn);
          vec3 col;
          if (uHasBlurTex == 1) {
            if (distIn >= 16.0) {
              col = texture2D(uBlurTex, toUv(sampleP)).rgb;
            } else {
              vec3 sharpCol = sampleTap(sampleP, n, dispPx);
              vec3 blurCol = texture2D(uBlurTex, toUv(sampleP)).rgb;
              col = mix(sharpCol, blurCol, edgeMix);
            }
          } else {
            float blurR = mix(uBlurRange.x, uBlurRange.y, edgeMix);
            col = sampleBlur21(sampleP, n, dispPx, blurR);
          }
          float rawLuma = dot(col, vec3(0.299, 0.587, 0.114));
          col = mix(vec3(rawLuma), col, 1.14);
          col = clamp((col - 0.5) * 1.04 + 0.5, 0.0, 1.0);
          float adaptiveTint = mix(uTintRange.x, uTintRange.y, smoothstep(0.24, 0.94, rawLuma));
          col = mix(col, uTintColor, adaptiveTint);

          float luma = dot(col, vec3(0.299, 0.587, 0.114));
          col += vec3(0.045, 0.047, 0.050) * (1.0 - smoothstep(0.0, 0.42, luma));
          float diagPos = (p.y / max(uRes.y, 1.0)) * 0.65 + (p.x / max(uRes.x, 1.0)) * 0.35;
          float sheen = smoothstep(0.52, 0.0, diagPos) * 0.042 - smoothstep(0.48, 1.0, diagPos) * 0.042;
          col = clamp(col + vec3(0.97, 0.975, 0.985) * sheen, 0.0, 1.0);

          float ptrDist = length((p / max(uRes, vec2(1.0)) - uPointer) * vec2(uRes.x / max(uRes.y, 1.0), 1.0));
          col = clamp(col + vec3(0.97, 0.975, 0.985) * (0.058 * uPointerActive * exp(-ptrDist * ptrDist * 22.0)), 0.0, 1.0);

          if (distIn < 3.2) {
            // 紧贴内侧受光倒角高光（Inner Specular Bevel：左上更亮、右下微暗）
            float bevelBand = smoothstep(0.45, 1.0, distIn) * (1.0 - smoothstep(1.3, 2.5, distIn));
            vec2 lDir = normalize(vec2(-0.7071, -0.7071));
            float diagSpec = pow(abs(dot(n, lDir)), 2.4);
            float topLeftLit = clamp(-n.y * 0.55 - n.x * 0.45 + 0.5, 0.0, 1.0);
            vec3 edgeBg = texture2D(uTex, toUv(p)).rgb;
            float edgeLuma = dot(edgeBg, vec3(0.299, 0.587, 0.114));
            vec3 rimCol = mix(vec3(0.95, 0.96, 0.98), clamp(edgeBg * 1.6 + 0.28, 0.0, 1.0), 0.40);
            float bevelStrength = mix(0.10, 0.42, diagSpec) * mix(0.55, 1.15, topLeftLit) + 0.10 * edgeLuma;
            col = mix(col, rimCol, bevelBand * clamp(bevelStrength, 0.0, 0.58));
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
    initRenderer();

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

    function ensureBlurFbos(tw, th) {
      if (!gl || !blurProgram || fboBroken || tw <= 0 || th <= 0) return false;
      if (fboOk && fboW === tw && fboH_sz === th) return true;
      try {
        if (!fboH) fboH = gl.createFramebuffer();
        if (!fboV) fboV = gl.createFramebuffer();
        if (texH) gl.deleteTexture(texH);
        if (texV) gl.deleteTexture(texV);
        texH = createRenderTex(tw, th);
        texV = createRenderTex(tw, th);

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
        fboW = tw;
        fboH_sz = th;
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
          hasPrev = true;
        } else if (oldW > 0 && oldH > 0) {
          prevSrcCanvas.width = oldW;
          prevSrcCanvas.height = oldH;
          prevSrcCtx.drawImage(srcCanvas, 0, 0);
          hasPrev = true;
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
      if (!directTex && (srcCanvas.width <= 0 || srcCanvas.height <= 0)) return;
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

        const hasBlur = ensureBlurFbos(texW, texH_in);
        if (hasBlur) {
          const blurR = blurRange[1];
          const step1 = Math.min(blurR * 0.22, 1.25);
          const step2 = Math.min(blurR * 0.32, 2.2);

          gl.useProgram(blurProgram);
          gl.uniform1i(blurUniforms.uSrcTex, 0);
          gl.uniform2f(blurUniforms.uTexSize, texW, texH_in);

          // 第 1 轮预柔化（消除 1px 细白字锐边）
          gl.uniform1f(blurUniforms.uRadius, step1);
          gl.bindFramebuffer(gl.FRAMEBUFFER, fboH);
          gl.viewport(0, 0, texW, texH_in);
          gl.bindTexture(gl.TEXTURE_2D, glTex);
          gl.uniform2f(blurUniforms.uDir, 1.0, 0.0);
          gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

          gl.bindFramebuffer(gl.FRAMEBUFFER, fboV);
          gl.viewport(0, 0, texW, texH_in);
          gl.bindTexture(gl.TEXTURE_2D, texH);
          gl.uniform2f(blurUniforms.uDir, 0.0, 1.0);
          gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

          // 第 2 轮平滑扩散
          gl.uniform1f(blurUniforms.uRadius, step2);
          gl.bindFramebuffer(gl.FRAMEBUFFER, fboH);
          gl.viewport(0, 0, texW, texH_in);
          gl.bindTexture(gl.TEXTURE_2D, texV);
          gl.uniform2f(blurUniforms.uDir, 1.0, 0.0);
          gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

          gl.bindFramebuffer(gl.FRAMEBUFFER, fboV);
          gl.viewport(0, 0, texW, texH_in);
          gl.bindTexture(gl.TEXTURE_2D, texH);
          gl.uniform2f(blurUniforms.uDir, 0.0, 1.0);
          gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);

          gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        }

        // Pass 3: 主液态玻璃合成
        gl.viewport(0, 0, bw, bh);
        gl.clearColor(0, 0, 0, 0);
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.useProgram(glProgram);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, glTex);
        gl.uniform1i(glUniforms.uTex, 0);
        if (hasBlur) {
          gl.activeTexture(gl.TEXTURE1);
          gl.bindTexture(gl.TEXTURE_2D, texV);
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
      if (!moveRafId && preSnap) {
        moveRafId = requestAnimationFrame(flushMoveFrame);
      }
    }

    async function prepMonitorSnapshot(force = false) {
      if (nativeBackdropEnabled || staticBackdrop || !enableDrag || snapBusy || !window.__TAURI__) return;
      if (!force && preSnap && Date.now() - preSnapTs < 1500) return;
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
            const sc = document.createElement("canvas");
            sc.width = dw;
            sc.height = dh;
            sc.getContext("2d", { alpha: false }).putImageData(new ImageData(rgba, dw, dh), 0, 0);
            preSnap = { canvas: sc, rgba, monX, monY, dw, dh, div, winX, winY, monW, monH };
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
      }
      if (isTakingShot || isDragging || !window.__TAURI__) return;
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
            const img = new ImageData(new Uint8ClampedArray(buf, 28, w * h * 4), w, h);
            if (gl && glProgram && w === targetW && h === targetH && offXPhys === -padPhys && offYPhys === -padPhys) {
              directTex = { data: new Uint8Array(buf, 28, w * h * 4), w, h };
            } else {
              directTex = null;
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
          }
        }
      } catch (_) {
      } finally {
        capturingBg = false;
        if (backdropQueued && !isTakingShot && !isDragging && !paused) {
          const nextForce = backdropQueuedForce;
          backdropQueued = false;
          backdropQueuedForce = false;
          setTimeout(() => refreshBackdrop(nextForce), 0);
        }
      }
    }

    function scheduleNextBackdrop() {
      if (nativeBackdropEnabled || paused || staticBackdrop) return;
      if (backdropTimer) {
        clearTimeout(backdropTimer);
        backdropTimer = 0;
      }
      const run = async () => {
        backdropTimer = 0;
        if (paused) return;
        const t0 = performance.now();
        await refreshBackdrop(false);
        const elapsed = performance.now() - t0;
        const budget = Date.now() < fastUntilTs ? 16 : 50;
        const delay = Math.max(0, budget - elapsed);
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
      }, 300);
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
      startDragSnapLoop();
      const dragPromise = getWin()?.startDragging();
      if (dragPromise && typeof dragPromise.catch === "function") {
        dragPromise.catch(() => {
          isDragging = false;
          dragMoved = false;
          stopDragSnapLoop();
        });
      }
      if (!preSnap || Date.now() - preSnapTs > 600) {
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

    window.addEventListener("mousemove", (e) => {
      ptrX = Math.max(0, Math.min(1, e.clientX / Math.max(1, window.innerWidth)));
      ptrY = Math.max(0, Math.min(1, e.clientY / Math.max(1, window.innerHeight)));
      ptrTarget = 1.0;
      schedulePointerTick();
    });
    document.addEventListener("mouseleave", () => {
      ptrTarget = 0.0;
      schedulePointerTick();
    });
    window.addEventListener("blur", () => {
      ptrTarget = 0.0;
      schedulePointerTick();
    });

    window.addEventListener("resize", () => {
      ensureFixedBackdropCanvasSize();
      renderGlassFrame();
    });

    if (enableDrag) {
      const dragEl = opts.dragTarget || document.body;
      dragEl.addEventListener("mouseenter", () => prepMonitorSnapshot(false));
      dragEl.addEventListener("mousedown", (e) => {
        if (e.button !== 0 || e.detail > 1) return;
        if (!shouldStartDrag(e)) return;
        e.preventDefault();
        beginDrag();
      });

      const clearIdleDrag = () => {
        isDragging = false;
        dragMoved = false;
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
        isDragging = false;
        dragMoved = false;
        stopDragSnapLoop();
        pendingMovePos = null;
        dragEpoch++;
        if (moveRafId) {
          cancelAnimationFrame(moveRafId);
          moveRafId = 0;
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
      fastUntilTs = Math.max(fastUntilTs, Date.now() + 650);
      if (!nativeBackdropEnabled && !paused) {
        ensureFixedBackdropCanvasSize();
        renderGlassFrame();
        if (!staticBackdrop) {
          refreshBackdrop(false);
          scheduleNextBackdrop();
        }
      }
      if (dirtySnapTimer) clearTimeout(dirtySnapTimer);
      dirtySnapTimer = setTimeout(() => {
        dirtySnapTimer = 0;
        if (!staticBackdrop && !isDragging && !isTakingShot && !paused) prepMonitorSnapshot(true);
      }, 160);
    });

    if (!paused) {
      setTimeout(() => {
        refreshBackdrop(true);
        scheduleNextBackdrop();
      }, 60);
    }

    return {
      render: renderGlassFrame,
      ensureCanvasSize: ensureFixedBackdropCanvasSize,
      refreshBackdrop,
      prepMonitorSnapshot,
      beginDrag,
      setEarTargetImmediate,
      updateEarTargetFromPos,
      setInViewTransition(ms) {
        inViewTransitionUntil = Date.now() + ms;
      },
      resetDragState() {
        isDragging = false;
        dragMoved = false;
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
        stopDragSnapLoop();
        if (backdropTimer) {
          clearTimeout(backdropTimer);
          backdropTimer = 0;
        }
      },
      async resume() {
        explicitlyPaused = false;
        if (nativeBackdropEnabled) {
          paused = true;
          return;
        }
        paused = false;
        fastUntilTs = Math.max(fastUntilTs, Date.now() + 650);
        await refreshBackdrop(true);
        scheduleNextBackdrop();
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
          paused = true;
          stopDragSnapLoop();
          if (backdropTimer) {
            clearTimeout(backdropTimer);
            backdropTimer = 0;
          }
          if (moveRafId) {
            cancelAnimationFrame(moveRafId);
            moveRafId = 0;
          }
          bgCanvas.style.display = "none";
          document.body.classList.add("native-backdrop", `mat-${mat}`);
          syncNativeLightClass();
        } else {
          const wasNative = nativeBackdropEnabled;
          nativeBackdropEnabled = false;
          document.body.classList.remove("native-backdrop", "native-light");
          bgCanvas.style.display = "";
          if (wasNative && !explicitlyPaused) {
            paused = false;
            ensureFixedBackdropCanvasSize();
            fastUntilTs = Math.max(fastUntilTs, Date.now() + 650);
            refreshBackdrop(true);
            scheduleNextBackdrop();
          } else if (!explicitlyPaused) {
            ensureFixedBackdropCanvasSize();
            renderGlassFrame();
          }
        }
      },
    };
  }

  window.LiquidGlass = { create };
})();
