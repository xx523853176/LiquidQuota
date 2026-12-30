"use strict";

const { describe, it } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const ROOT = path.resolve(__dirname, "..");
const UI_DIR = path.join(ROOT, "ui");
const STYLES_DIR = path.join(UI_DIR, "styles");
const SCRIPTS_DIR = path.join(UI_DIR, "scripts");

const GLASS_WINDOWS = [
  { name: "index", html: "index.html", scripts: ["scripts/index.js"] },
  { name: "detail", html: "detail.html", scripts: ["scripts/detail.js"] },
  { name: "insights", html: "insights.html", scripts: ["scripts/insights/core.js"] },
  { name: "settings", html: "settings.html", scripts: ["scripts/settings/core.js"] },
  { name: "menu", html: "menu.html", scripts: [] },
  { name: "toast", html: "toast.html", scripts: [] },
];

const ALL_WINDOWS = [
  "index",
  "detail",
  "insights",
  "settings",
  "menu",
  "toast",
  "tooltip",
];

const APPEARANCES = ["dark_glass", "light_glass", "dark_native", "light_native"];

function readText(relPath) {
  return fs.readFileSync(path.join(ROOT, relPath), "utf8");
}

function readUi(relPath) {
  return fs.readFileSync(path.join(UI_DIR, relPath), "utf8");
}

function stripCssComments(css) {
  let out = "";
  let inStr = null;
  for (let i = 0; i < css.length; i++) {
    const ch = css[i];
    const next = css[i + 1];
    if (inStr) {
      out += ch;
      if (ch === "\\" && i + 1 < css.length) {
        out += next;
        i++;
      } else if (ch === inStr) {
        inStr = null;
      }
      continue;
    }
    if (ch === '"' || ch === "'") {
      inStr = ch;
      out += ch;
      continue;
    }
    if (ch === "/" && next === "*") {
      const end = css.indexOf("*/", i + 2);
      const slice = end === -1 ? css.slice(i) : css.slice(i, end + 2);
      // Preserve line count for accurate error reporting
      out += slice.replace(/[^\r\n]/g, " ");
      i = end === -1 ? css.length : end + 1;
      continue;
    }
    out += ch;
  }
  return out;
}

function stripJsComments(js) {
  return js
    .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\r\n]/g, " "))
    .replace(/(^|[^:\\])\/\/[^\r\n]*/g, "$1");
}

function extractInlineStyles(html) {
  const blocks = [];
  const re = /<style\b[^>]*>([\s\S]*?)<\/style>/gi;
  let m;
  while ((m = re.exec(html)) !== null) {
    blocks.push(m[1]);
  }
  return blocks;
}

function extractInlineScripts(html) {
  const blocks = [];
  const re = /<script\b(?![^>]*\bsrc=)[^>]*>([\s\S]*?)<\/script>/gi;
  let m;
  while ((m = re.exec(html)) !== null) {
    blocks.push(m[1]);
  }
  return blocks;
}

function extractLinkedStyles(html) {
  const hrefs = [];
  const re = /<link\b[^>]*rel=["']stylesheet["'][^>]*href=["']([^"']+)["'][^>]*>/gi;
  const reAlt = /<link\b[^>]*href=["']([^"']+)["'][^>]*rel=["']stylesheet["'][^>]*>/gi;
  let m;
  while ((m = re.exec(html)) !== null) hrefs.push(m[1]);
  while ((m = reAlt.exec(html)) !== null) {
    if (!hrefs.includes(m[1])) hrefs.push(m[1]);
  }
  return hrefs;
}

function extractLinkedScripts(html) {
  const srcs = [];
  const re = /<script\b[^>]*\bsrc=["']([^"']+)["'][^>]*>/gi;
  let m;
  while ((m = re.exec(html)) !== null) srcs.push(m[1]);
  return srcs;
}

function findMatchingParen(str, openIdx) {
  let depth = 0;
  let inStr = null;
  for (let i = openIdx; i < str.length; i++) {
    const ch = str[i];
    if (inStr) {
      if (ch === "\\" && i + 1 < str.length) {
        i++;
      } else if (ch === inStr) {
        inStr = null;
      }
      continue;
    }
    if (ch === '"' || ch === "'") {
      inStr = ch;
    } else if (ch === "(") {
      depth++;
    } else if (ch === ")") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

/**
 * Parse all `var(...)` calls from CSS/JS text, preserving nested calls in fallbacks.
 * Returns { refs: Array<{ name, hasFallback, raw, line }>, errors: Array<{ raw, line, reason }> }
 */
function parseVarCalls(rawText, { strictSyntax = true } = {}) {
  const text = rawText;
  const refs = [];
  const errors = [];
  const re = /var\s*\(/g;
  let m;
  while ((m = re.exec(text)) !== null) {
    // Ignore identifiers like foo_var( or .var(
    if (m.index > 0 && /[a-zA-Z0-9_$-]/.test(text[m.index - 1])) continue;
    const openIdx = text.indexOf("(", m.index);
    const closeIdx = findMatchingParen(text, openIdx);
    const line = text.slice(0, m.index).split(/\r?\n/).length;
    if (closeIdx === -1) {
      if (strictSyntax) {
        errors.push({ raw: text.slice(m.index, m.index + 40), line, reason: "unclosed var(" });
      }
      continue;
    }
    const inner = text.slice(openIdx + 1, closeIdx);
    // Split on top-level comma only
    let commaIdx = -1;
    let depth = 0;
    for (let i = 0; i < inner.length; i++) {
      if (inner[i] === "(") depth++;
      else if (inner[i] === ")") depth--;
      else if (inner[i] === "," && depth === 0) {
        commaIdx = i;
        break;
      }
    }
    const name = (commaIdx === -1 ? inner : inner.slice(0, commaIdx)).trim();
    const hasFallback = commaIdx !== -1;
    if (!/^--[a-zA-Z0-9_-]+$/.test(name)) {
      if (strictSyntax) {
        errors.push({ raw: `var(${inner.slice(0, 40)})`, line, reason: `invalid var name "${name}"` });
      }
      continue;
    }
    refs.push({ name, hasFallback, raw: `var(${inner})`, line });
  }
  return { refs, errors };
}

/**
 * Parse a CSS string into flat rules with selector list & declaration text.
 * Tracks surrounding @media / @supports / @keyframes blocks safely.
 */
function parseCssRules(cssRaw) {
  const css = stripCssComments(cssRaw);
  const rules = [];
  const stack = [];
  let buf = "";
  let inStr = null;

  for (let i = 0; i < css.length; i++) {
    const ch = css[i];
    if (inStr) {
      buf += ch;
      if (ch === "\\" && i + 1 < css.length) {
        buf += css[++i];
      } else if (ch === inStr) {
        inStr = null;
      }
      continue;
    }
    if (ch === '"' || ch === "'") {
      inStr = ch;
      buf += ch;
      continue;
    }
    if (ch === "{") {
      const header = buf.trim();
      const parentAt = stack.length > 0 ? stack[stack.length - 1].header : "";
      const isAtRule = header.startsWith("@");
      stack.push({ header, isAtRule, decls: "" });
      buf = "";
    } else if (ch === "}") {
      const node = stack.pop();
      if (!node) break;
      const body = (node.decls + buf).trim();
      buf = "";
      if (!node.isAtRule) {
        rules.push({
          selector: node.header,
          atRule: stack.map((s) => s.header).join(" | "),
          body,
        });
      }
    } else if (ch === ";") {
      if (stack.length > 0 && !stack[stack.length - 1].isAtRule) {
        stack[stack.length - 1].decls += buf + ";";
      }
      buf = "";
    } else {
      buf += ch;
    }
  }
  return rules;
}

/**
 * Determine which of the 4 appearance states a single CSS selector applies to.
 * Uses conservative matching: component/base rules without theme-exclusive classes
 * apply to all 4 states; theme-qualified rules apply only to their matching states.
 */
function selectorMatchesAppearances(sel) {
  const s = sel.trim();
  if (!s) return new Set();

  const matches = new Set(APPEARANCES);
  const hasNative = /\.native-backdrop\b/.test(s);
  const hasNotNative = /:not\(\.native-backdrop\)/.test(s);
  const hasNativeLight = /\.native-light\b/.test(s);
  const hasNotNativeLight = /:not\(\.native-light\)/.test(s);
  const hasLgLight = /\.lg-light\b/.test(s);
  const hasNotLgLight = /:not\(\.lg-light\)/.test(s);

  for (const app of APPEARANCES) {
    const isNative = app.endsWith("_native");
    const isLight = app.startsWith("light_");

    if (hasNative && !hasNotNative && !isNative) matches.delete(app);
    if (hasNotNative && !hasNative && isNative) matches.delete(app);

    if (hasNativeLight && !hasNotNativeLight && !(isNative && isLight)) matches.delete(app);
    if (hasNotNativeLight && isNative && isLight) matches.delete(app);

    if (hasLgLight && !hasNotLgLight && !(!isNative && isLight)) matches.delete(app);
    if (hasNotLgLight && !isNative && isLight) matches.delete(app);
  }
  return matches;
}

function splitSelectors(selectorText) {
  const list = [];
  let cur = "";
  let depth = 0;
  for (let i = 0; i < selectorText.length; i++) {
    const ch = selectorText[i];
    if (ch === "(" || ch === "[") depth++;
    else if (ch === ")" || ch === "]") depth--;
    else if (ch === "," && depth === 0) {
      list.push(cur.trim());
      cur = "";
      continue;
    }
    cur += ch;
  }
  if (cur.trim()) list.push(cur.trim());
  return list;
}

function extractCustomPropDefsFromBody(body) {
  const defs = [];
  const re = /(^|;|\s)(--[a-zA-Z0-9_-]+)\s*:/g;
  let m;
  while ((m = re.exec(body)) !== null) {
    defs.push(m[2]);
  }
  return defs;
}

function extractSetPropertyNames(jsText) {
  const clean = stripJsComments(jsText);
  const names = new Set();
  const re = /\.setProperty\(\s*["'`](--[a-zA-Z0-9_-]+)["'`]/g;
  let m;
  while ((m = re.exec(clean)) !== null) {
    names.add(m[1]);
  }
  return names;
}

function extractInlineStyleVarDefs(text) {
  const names = new Set();
  const re = /style=["'][^"']*?(--[a-zA-Z0-9_-]+)\s*:/g;
  let m;
  while ((m = re.exec(text)) !== null) {
    names.add(m[1]);
  }
  return names;
}

function extractProductionPricingRs(src) {
  const testIdx = src.indexOf("#[cfg(test)]");
  return testIdx === -1 ? src : src.slice(0, testIdx);
}

describe("1. 全窗口保留液态玻璃红线守卫", () => {
  for (const win of GLASS_WINDOWS) {
    it(`${win.name} (${win.html}) 引入 scripts/glass.js 且调用 LiquidGlass.create，未降级 staticBackdrop: true`, () => {
      const html = readUi(win.html);
      const linkedScripts = extractLinkedScripts(html);
      assert.ok(
        linkedScripts.includes("scripts/glass.js"),
        `${win.html} 必须引入 <script src="scripts/glass.js">`,
      );

      const sourcesToCheck = [
        ...win.scripts.map((s) => ({ label: s, code: readUi(s) })),
        ...extractInlineScripts(html).map((code, idx) => ({
          label: `${win.html}#inline-script-${idx + 1}`,
          code,
        })),
      ];

      let foundCreate = false;
      for (const src of sourcesToCheck) {
        const clean = stripJsComments(src.code);
        if (/\bLiquidGlass\.create\s*\(/.test(clean)) {
          foundCreate = true;
        }
        assert.ok(
          !/\bstaticBackdrop\s*:\s*true\b/.test(clean),
          `${src.label} 禁止设置 staticBackdrop: true 降级液态玻璃`,
        );
      }
      assert.ok(foundCreate, `${win.name} 必须调用 LiquidGlass.create(...)`);
    });
  }
});

describe("2. CSS 语法与括号平衡检查", () => {
  const cssFiles = fs
    .readdirSync(STYLES_DIR)
    .filter((f) => f.endsWith(".css"))
    .sort()
    .map((f) => ({ label: `ui/styles/${f}`, content: fs.readFileSync(path.join(STYLES_DIR, f), "utf8") }));

  const htmlInlineCss = fs
    .readdirSync(UI_DIR)
    .filter((f) => f.endsWith(".html"))
    .sort()
    .flatMap((f) => {
      const html = fs.readFileSync(path.join(UI_DIR, f), "utf8");
      return extractInlineStyles(html).map((content, idx) => ({
        label: `ui/${f}#style-${idx + 1}`,
        content,
      }));
    });

  for (const entry of [...cssFiles, ...htmlInlineCss]) {
    it(`${entry.label} 括号严格平衡、无空选择器、无非法 var() 语法`, () => {
      const clean = stripCssComments(entry.content);
      let depth = 0;
      let inStr = null;
      let buf = "";
      const emptySelectors = [];

      for (let i = 0; i < clean.length; i++) {
        const ch = clean[i];
        if (inStr) {
          buf += ch;
          if (ch === "\\" && i + 1 < clean.length) buf += clean[++i];
          else if (ch === inStr) inStr = null;
          continue;
        }
        if (ch === '"' || ch === "'") {
          inStr = ch;
          buf += ch;
          continue;
        }
        if (ch === "{") {
          if (!buf.trim()) {
            const line = clean.slice(0, i).split(/\r?\n/).length;
            emptySelectors.push(line);
          }
          depth++;
          buf = "";
        } else if (ch === "}") {
          depth--;
          assert.ok(depth >= 0, `${entry.label} 出现多余的右花括号 '}'`);
          buf = "";
        } else if (ch === ";") {
          buf = "";
        } else {
          buf += ch;
        }
      }

      assert.equal(depth, 0, `${entry.label} 花括号未闭合 (final depth=${depth})`);
      assert.deepEqual(
        emptySelectors,
        [],
        `${entry.label} 存在空选择器（行号: ${emptySelectors.join(", ")}）`,
      );

      const { errors } = parseVarCalls(clean, { strictSyntax: true });
      assert.deepEqual(
        errors,
        [],
        `${entry.label} 存在非法 var() 语法: ${JSON.stringify(errors)}`,
      );
    });
  }
});

describe("3. 四外观全量 CSS 自定义变量闭环校验", () => {
  const glassJsCode = readUi("scripts/glass.js");
  const glassDynamicVars = extractSetPropertyNames(glassJsCode);

  for (const winName of ALL_WINDOWS) {
    it(`${winName}.html 在 4 种外观态下无任何无 fallback 的悬空 var(--xxx)`, () => {
      const html = readUi(`${winName}.html`);
      const cssHrefs = extractLinkedStyles(html);
      const inlineStyles = extractInlineStyles(html);
      const scriptSrcs = extractLinkedScripts(html);
      const inlineScripts = extractInlineScripts(html);
      const usesGlass = scriptSrcs.includes("scripts/glass.js");

      // Collect definitions per appearance
      const defsByApp = {};
      for (const app of APPEARANCES) defsByApp[app] = new Set();

      // Merge runtime-injected variables from glass.js if loaded
      if (usesGlass) {
        for (const v of glassDynamicVars) {
          for (const app of APPEARANCES) defsByApp[app].add(v);
        }
      }

      // Collect runtime-injected vars from this window's own scripts & inline style attrs
      const windowDynamicDefs = new Set();
      for (const s of inlineStyleVarNames(html)) windowDynamicDefs.add(s);
      for (const code of inlineScripts) {
        for (const v of extractSetPropertyNames(code)) windowDynamicDefs.add(v);
        for (const v of extractInlineStyleVarDefs(code)) windowDynamicDefs.add(v);
      }
      for (const src of scriptSrcs) {
        if (src === "scripts/glass.js") continue;
        const code = readUi(src);
        for (const v of extractSetPropertyNames(code)) windowDynamicDefs.add(v);
        for (const v of extractInlineStyleVarDefs(code)) windowDynamicDefs.add(v);
      }
      for (const v of windowDynamicDefs) {
        for (const app of APPEARANCES) defsByApp[app].add(v);
      }

      // Collect all CSS sources for this window
      const cssSources = [
        ...cssHrefs.map((href) => ({ label: `ui/${href}`, content: readUi(href) })),
        ...inlineStyles.map((content, idx) => ({
          label: `ui/${winName}.html#style-${idx + 1}`,
          content,
        })),
      ];

      // Register CSS custom property definitions per appearance
      for (const cssSrc of cssSources) {
        const rules = parseCssRules(cssSrc.content);
        for (const rule of rules) {
          const propDefs = extractCustomPropDefsFromBody(rule.body);
          if (propDefs.length === 0) continue;
          const sels = splitSelectors(rule.selector);
          const matchedApps = new Set();
          for (const sel of sels) {
            for (const app of selectorMatchesAppearances(sel)) matchedApps.add(app);
          }
          for (const app of matchedApps) {
            for (const prop of propDefs) defsByApp[app].add(prop);
          }
        }
      }

      // Gather all var(--xxx) references without fallback from CSS + JS + HTML inline styles
      const missing = [];
      const refSources = [
        ...cssSources.map((s) => ({ label: s.label, text: stripCssComments(s.content) })),
        ...scriptSrcs
          .filter((s) => s !== "scripts/glass.js")
          .map((s) => ({ label: `ui/${s}`, text: stripJsComments(readUi(s)) })),
        ...inlineScripts.map((code, idx) => ({
          label: `ui/${winName}.html#script-${idx + 1}`,
          text: stripJsComments(code),
        })),
      ];

      for (const refSrc of refSources) {
        const { refs } = parseVarCalls(refSrc.text, { strictSyntax: false });
        for (const ref of refs) {
          if (ref.hasFallback) continue;
          for (const app of APPEARANCES) {
            if (!defsByApp[app].has(ref.name)) {
              missing.push(`${refSrc.label}:${ref.line} [${app}] ${ref.name}`);
            }
          }
        }
      }

      const uniqueMissing = [...new Set(missing)];
      assert.deepEqual(
        uniqueMissing,
        [],
        `${winName}.html 存在未定义的无 fallback CSS 变量:\n  ${uniqueMissing.join("\n  ")}`,
      );
    });
  }
});

function inlineStyleVarNames(html) {
  return extractInlineStyleVarDefs(html);
}

describe("4. 窗口级光学微调保护校验", () => {
  it("tokens.css 与 insights.css 联合保留高密度卡片底色、毛玻璃柔焦与 --c-gem 语义", () => {
    const tokens = readUi("styles/tokens.css");
    const css = readUi("styles/insights.css");
    assert.match(tokens, /body:not\(\.native-backdrop\)\s*\{[^}]*--card-bg\s*:\s*var\(--lg-card-bg/s);
    assert.match(tokens, /body:not\(\.native-backdrop\)\.lg-light\s*\{[^}]*--card-bg\s*:\s*var\(--lg-card-bg/s);
    assert.match(css, /body\.native-backdrop\.native-light\s*\{[^}]*--card-bg\s*:\s*rgba\(255,\s*255,\s*255,\s*0\.44\)/s);
    assert.match(css, /backdrop-filter\s*:\s*var\(--lg-card-blur/);
    assert.match(css, /--c-gem\s*:\s*var\(--c-aggem\)/);
  });

  it("index.css 保留 --lg-light-text-halo 护眼光晕", () => {
    const css = readUi("styles/index.css");
    assert.match(css, /--lg-light-text-halo/);
  });

  it("主浮窗 index.html 与 index.js 保留核心结构", () => {
    const html = readUi("index.html");
    for (const id of ["shell", "bgCanvas", "peakVal", "sparkWrap", "sourcesBox", "dockView", "notchView"]) {
      assert.ok(html.includes(`id="${id}"`), `index.html 缺少核心节点 #${id}`);
    }
    const js = readUi("scripts/index.js");
    assert.match(js, /open_insights_window/);
    assert.match(js, /toggle_source_detail/);
    assert.match(js, /SOURCES/);
  });
});

describe("5. 详情页重塑结构与安全契约校验", () => {
  it("detail.html / detail.css / detail.js 三文件分离", () => {
    assert.ok(fs.existsSync(path.join(UI_DIR, "detail.html")));
    assert.ok(fs.existsSync(path.join(STYLES_DIR, "detail.css")));
    assert.ok(fs.existsSync(path.join(SCRIPTS_DIR, "detail.js")));

    const html = readUi("detail.html");
    assert.ok(extractLinkedStyles(html).includes("styles/detail.css"));
    assert.ok(extractLinkedScripts(html).includes("scripts/detail.js"));
    assert.equal(extractInlineStyles(html).length, 0, "detail.html 不应内联大段 <style>");
  });

  it("包含固定顶栏（快切、直达洞察、关闭，不含刷新按钮）、摘要区（KPI+Codex Sparkline）与内部滚动明细区", () => {
    const html = readUi("detail.html");
    for (const sel of [
      'class="detail-head"',
      'id="sourceSwitcher"',
      'id="btnInsights"',
      'id="btnClose"',
      'class="detail-summary"',
      'id="cardsGrid"',
      'id="codexMonitor"',
      'id="codexSparkSvg"',
      'class="detail-scroll"',
    ]) {
      assert.ok(html.includes(sel), `detail.html 缺少 ${sel}`);
    }
    assert.ok(!html.includes('id="btnRefresh"'), "detail.html 不应包含刷新按钮 #btnRefresh");
    const css = readUi("styles/detail.css");
    assert.match(css, /\.detail-scroll\s*\{[^}]*overflow-y\s*:\s*auto\b/s);
    const js = readUi("scripts/detail.js");
    assert.match(js, /computeDesiredDetailHeight/);
    assert.match(js, /child\s*===\s*detailScrollEl\s*\?\s*child\.scrollHeight/);
  });

  it("detail.js 保持 reveal_detail_window focus: false、全 6 源路径、拖拽排除规则与 studio 隐藏洞察按钮", () => {
    const js = readUi("scripts/detail.js");
    assert.match(js, /invoke\(\s*["']reveal_detail_window["'][^)]*focus\s*:\s*false/);

    for (const srcId of ["gem", "ag_gem", "ag_cg", "studio", "codex", "wb"]) {
      assert.match(js, new RegExp(`\\b${srcId}\\s*:`), `detail.js 缺少来源 ${srcId}`);
    }

    const dragMatch = js.match(/shouldStartDrag\s*:\s*\([^)]*\)\s*=>\s*([^\n]+)/);
    assert.ok(dragMatch, "detail.js 必须定义 shouldStartDrag");
    const dragExpr = dragMatch[1];
    for (const excluded of ["button", ".detail-scroll", ".codex-sparkline-card"]) {
      assert.ok(dragExpr.includes(excluded), `shouldStartDrag 必须排除 ${excluded}`);
    }

    assert.match(js, /insightsBtnEl\.hidden\s*=.*===\s*["']studio["']/);
    assert.match(js, /pool\s*===\s*["']studio["']/);
  });
});

describe("6. 洞察页 pool 跳转复用校验", () => {
  it("window_ops.rs 已打通首开注入与复用窗口 insights-select-pool 事件", () => {
    const rs = readText("src-tauri/src/window_ops.rs");
    assert.match(rs, /window\.__LQ_INITIAL_POOL__/);
    assert.match(rs, /emit_to\(\s*["']insights["']\s*,\s*["']insights-select-pool["']/);
    for (const pool of ["ag_gem", "ag_cg", "wb", "codex", "gem"]) {
      assert.ok(rs.includes(`"${pool}"`), `window_ops.rs pool 校验白名单缺少 ${pool}`);
    }
  });

  it("insights/core.js 监听 insights-select-pool 并读取 __LQ_INITIAL_POOL__", () => {
    const js = readUi("scripts/insights/core.js");
    assert.match(js, /listenWin\(\s*["']insights-select-pool["']/);
    assert.match(js, /window\.__LQ_INITIAL_POOL__/);
  });
});

describe("7. 后端优化静态守卫", () => {
  it("Cargo.toml 保留 brotli、rustls-tls、rusqlite bundled、windows crate（未做高危裁剪）", () => {
    const toml = readText("src-tauri/Cargo.toml");
    assert.match(toml, /reqwest\s*=\s*\{[^}]*"brotli"/);
    assert.match(toml, /rustls-tls/);
    assert.match(toml, /rusqlite\s*=\s*\{[^}]*bundled/);
    assert.match(toml, /\[target\.'cfg\(windows\)'\.dependencies\][\s\S]*?\bwindows\s*=/);
  });

  it("pricing/ 生产代码无删除 price_history/ 文件逻辑", () => {
    const pricingDir = path.join(ROOT, "src-tauri/src/pricing");
    const prodFiles = fs
      .readdirSync(pricingDir)
      .filter((name) => name.endsWith(".rs") && name !== "tests.rs")
      .sort();
    assert.ok(prodFiles.length > 0, "src-tauri/src/pricing/ 应包含生产源码文件");
    const dangerous = [];
    for (const file of prodFiles) {
      const prod = extractProductionPricingRs(readText(`src-tauri/src/pricing/${file}`));
      const lines = prod.split(/\r?\n/);
      for (let i = 0; i < lines.length; i++) {
        const line = lines[i];
        if (/(remove_file|remove_dir|remove_dir_all)/.test(line)) {
          const ctx = lines.slice(Math.max(0, i - 3), Math.min(lines.length, i + 4)).join("\n");
          if (/price_history/.test(ctx)) {
            dangerous.push(`pricing/${file}:${i + 1}: ${line.trim()}`);
          }
        }
      }
    }
    assert.deepEqual(
      dangerous,
      [],
      `pricing/ 生产代码不应删除 price_history/:\n  ${dangerous.join("\n  ")}`,
    );
  });

  it("前后端 Provider 注册表（registry.rs 与 common.js）ID 集合与顺序 100% 一致", () => {
    const rs = readText("src-tauri/src/providers/registry.rs");
    const js = readText("ui/scripts/common.js");
    const rsBlock = rs.match(/pub const PROVIDERS:[\s\S]*?\n\];/);
    assert.ok(rsBlock, "未找到 registry.rs 中的 PROVIDERS 常量");
    const rsIds = [...rsBlock[0].matchAll(/id:\s*"([^"]+)"/g)].map(m => m[1]);
    const jsBlock = js.match(/const DEFAULT_PROVIDERS = Object\.freeze\(\[[\s\S]*?\]\);/);
    assert.ok(jsBlock, "未找到 common.js 中的 DEFAULT_PROVIDERS 常量");
    const jsIds = [...jsBlock[0].matchAll(/id:\s*"([^"]+)"/g)].map(m => m[1]);
    assert.equal(rsIds.length, 6, `registry.rs 应包含 6 个源，实际 ${rsIds.join(",")}`);
    assert.deepEqual(jsIds, rsIds, `前后端 Provider ID 顺序或集合不一致: rs=${rsIds.join(",")} js=${jsIds.join(",")}`);
  });

  it("insights.html 按正确顺序加载拆分后的 slice-adapters.js 与 pricing-modal.js", () => {
    const html = readText("ui/insights.html");
    const order = [
      'src="scripts/insights/core.js"',
      'src="scripts/insights/slice-adapters.js"',
      'src="scripts/insights/pricing-modal.js"',
      'src="scripts/insights/tab-overview.js"',
    ];
    let prev = -1;
    for (const marker of order) {
      const idx = html.indexOf(marker);
      assert.ok(idx > prev, `insights.html 脚本加载顺序异常或缺失: ${marker}`);
      prev = idx;
    }
    const adapters = readText("ui/scripts/insights/slice-adapters.js");
    assert.match(adapters, /function buildUnifiedInsights\s*\(/);
    assert.match(adapters, /function mergeUsageSlices\s*\(/);
    const pricingModal = readText("ui/scripts/insights/pricing-modal.js");
    assert.match(pricingModal, /function renderPricingModal\s*\(/);
    assert.match(pricingModal, /function updateRatesAttentionBadge\s*\(/);
  });

  it("providers/cli.rs 生产代码保持纯通用底座，禁止引用具体平台业务模块或缓存", () => {
    const raw = readText("src-tauri/src/providers/cli.rs");
    const prod = raw.split("#[cfg(test)]")[0];
    // 剔除字符串字面量，仅检查代码/导入/类型引用（允许路径常量如 ".antigravity/bin"）
    const codeOnly = prod.replace(/"(?:\\.|[^"\\])*"/g, '""');
    const hit = codeOnly.match(/\b(AgyCache|CodexCache|google_web|workbuddy|antigravity)\b/);
    assert.equal(hit, null, `providers/cli.rs 生产代码不应耦合具体平台符号: ${hit && hit[0]}`);
  });

  it("docs/源码结构导航.md 与 src-tauri/src/、ui/ 实际源码文件双向一致（无遗漏、无死路径）", () => {
    const mapText = readText("docs/源码结构导航.md");
    const walk = (relDir, exts) => {
      const out = [];
      const absDir = path.join(ROOT, relDir);
      for (const entry of fs.readdirSync(absDir, { withFileTypes: true })) {
        const rel = `${relDir}/${entry.name}`;
        if (entry.isDirectory()) out.push(...walk(rel, exts));
        else if (exts.some((ext) => entry.name.endsWith(ext))) out.push(rel);
      }
      return out;
    };
    const actualFiles = [
      ...walk("src-tauri/src", [".rs"]),
      ...walk("ui", [".html", ".js", ".css"]),
    ].sort();
    const docPaths = new Set();
    for (const m of mapText.matchAll(/`((?:src-tauri\/src|ui)\/[^`\s*{}]+\.(?:rs|html|js|css))`/g)) {
      docPaths.add(m[1]);
    }
    const missingInDoc = actualFiles.filter((f) => !docPaths.has(f));
    const staleInDoc = [...docPaths].filter((f) => !fs.existsSync(path.join(ROOT, f))).sort();
    assert.deepEqual(
      missingInDoc,
      [],
      `以下源码文件未登记在 docs/源码结构导航.md:\n  ${missingInDoc.join("\n  ")}`,
    );
    assert.deepEqual(
      staleInDoc,
      [],
      `docs/源码结构导航.md 存在已删除或拼写错误的死路径:\n  ${staleInDoc.join("\n  ")}`,
    );
  });

  it("Cargo.toml、tauri.conf.json 与 Cargo.lock 三处版本号完全一致", () => {
    const cargoToml = readText("src-tauri/Cargo.toml");
    const tomlMatch = cargoToml.match(/\[package\][\s\S]*?\bversion\s*=\s*"([^"]+)"/);
    assert.ok(tomlMatch, "未在 src-tauri/Cargo.toml 中找到 package.version");
    const tomlVer = tomlMatch[1];

    const tauriConf = JSON.parse(readText("src-tauri/tauri.conf.json"));
    assert.equal(
      tauriConf.version,
      tomlVer,
      `tauri.conf.json (${tauriConf.version}) 与 Cargo.toml (${tomlVer}) 版本号不一致`,
    );

    const cargoLock = readText("src-tauri/Cargo.lock");
    const lockMatch = cargoLock.match(/\[\[package\]\]\s*\r?\nname\s*=\s*"liquid_quota"\s*\r?\nversion\s*=\s*"([^"]+)"/);
    assert.ok(lockMatch, "未在 src-tauri/Cargo.lock 中找到 liquid_quota 版本号");
    assert.equal(
      lockMatch[1],
      tomlVer,
      `Cargo.lock (${lockMatch[1]}) 与 Cargo.toml (${tomlVer}) 版本号不一致`,
    );
  });
});
