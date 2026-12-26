use crate::config::{atomic_write_json, AgyCache, StudioCache};
use crate::providers::google_web::{
    extract_with_fingerprint, format_agy_diag_line, now_unix_secs, parse_agy_available_models,
    parse_agy_profile, parse_agy_quota_summary, parse_any_ts, parse_studio_rate_limits,
    unwrap_google_response, GeminiExtract,
};
use chrono::{Duration as ChronoDur, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const GEMINI_URL: &str = "https://gemini.google.com/app";
const AGY_URL: &str = "https://antigravity.google.com/remote";
const STUDIO_URL: &str = "https://aistudio.google.com/rate-limit?timeRange=last-1-day";

const LOGIN_READY_JS: &str = r#"
(() => {
  const host = location.hostname || '';
  const href = location.href || '';
  if (host.includes('accounts.google.com') || !href.includes('gemini.google.com/app')) {
    return false;
  }
  if (document.readyState !== 'interactive' && document.readyState !== 'complete') {
    return false;
  }
  const textLen = document.body ? (document.body.innerText || '').trim().length : 0;
  if (textLen <= 80) return false;
  if (document.querySelector('a[href*="ServiceLogin"], a[href*="accounts.google.com/ServiceLogin"]')) {
    return false;
  }
  const btns = [...document.querySelectorAll('button, a, [role="button"]')];
  const hasSignInBtn = btns.some(el => {
    const hrefAttr = el.getAttribute('href') || '';
    if (hrefAttr.includes('ServiceLogin')) return true;
    const t = (el.innerText || el.getAttribute('aria-label') || '').trim();
    return /^(Sign in|登录)$/i.test(t);
  });
  if (hasSignInBtn) return false;
  const hasInput = Boolean(document.querySelector('rich-textarea, [contenteditable="true"][role="textbox"], textarea'));
  const hasLoggedBtn = btns.some(el => {
    const t = (el.innerText || el.getAttribute('aria-label') || el.getAttribute('mattooltip') || '').replace(/\s+/g, ' ').trim();
    return /设置和帮助|^设置$|Settings\s*(&|and)\s*help|^Settings$|主菜单|Main menu|Open menu/i.test(t);
  });
  return hasInput || hasLoggedBtn;
})()
"#;

const READY_CHECK_JS: &str = r#"
(() => ({
  ready: document.readyState,
  url: location.href,
  stale: Boolean(window.__gqc_stale),
  len: document.body ? (document.body.innerText || '').trim().length : 0
}))()
"#;

const SCRAPE_JS: &str = r#"
(async () => {
  const sleep = (ms) => new Promise(r => setTimeout(r, ms));
  const SEL = 'button, a, [role="menuitem"], [role="button"], [role="tab"], [mat-menu-item], mat-list-item';

  const getLabel = (el) => {
    return (el.innerText || el.getAttribute('aria-label') || el.getAttribute('mattooltip') || '').replace(/\s+/g, ' ').trim();
  };

  const findBtn = (patterns) => {
    const nodes = document.querySelectorAll(SEL);
    for (const el of nodes) {
      const txt = getLabel(el);
      if (txt && patterns.some(p => p.test(txt))) return el;
    }
    return null;
  };

  // 账号旁的套餐徽标。不要把模型菜单中的 Pro 或「升级到 Ultra」当成当前订阅。
  const readGeminiPlan = () => {
    const labels = document.querySelectorAll(
      '.mavatar-tier-label, .mavatar-user-info [data-test-id="tier-label"], [data-test-id="account-plan-badge"]'
    );
    for (const el of labels) {
      const text = getLabel(el);
      const tier = text.match(/^(?:Google AI\s+)?(Plus|Pro|Ultra|Free|免费版|Advanced)(?:\s*(?:plan|方案|套餐))?$/i);
      if (tier) return tier[1].toUpperCase();
    }
    return '';
  };

  const parseQuota = () => {
    const text = document.body ? document.body.innerText : '';
    const hasCn = text.includes('当前用量') && text.includes('每周限额');
    const hasEn = /Current usage/i.test(text) && /Weekly limit/i.test(text);
    if (!hasCn && !hasEn) return null;

    const curIdx = text.search(hasCn ? /当前用量/ : /Current usage/i);
    const wkIdx = text.search(hasCn ? /每周限额/ : /Weekly limit/i);
    const curBlock = text.slice(curIdx, wkIdx > curIdx ? wkIdx : curIdx + 180);
    const wkBlock = text.slice(wkIdx, wkIdx + 180);

    const pctRe = /(\d+(?:\.\d+)?)\s*%/;
    const resetRe = /(?:重置时间[：:]\s*|Resets?\s*(?:at|on)?[：:\s]*)([^\n]+)/i;
    const cPct = curBlock.match(pctRe);
    const wPct = wkBlock.match(pctRe);
    if (!cPct && !wPct) return null;

    return {
      ok: true,
      plan: readGeminiPlan() || accountPlan,
      currentPct: cPct ? Number(cPct[1]) : null,
      currentReset: (curBlock.match(resetRe) || [])[1]?.trim() || '',
      weeklyPct: wPct ? Number(wPct[1]) : null,
      weeklyReset: (wkBlock.match(resetRe) || [])[1]?.trim() || ''
    };
  };

  const ICON_SEL = 'mat-icon, .material-icons, .material-symbols-outlined, .material-symbols-rounded, .material-symbols-sharp, [fonticon], [data-mat-icon-name], svg, img';
  const cleanText = (el) => {
    if (!el) return '';
    const c = el.cloneNode(true);
    c.querySelectorAll(ICON_SEL).forEach(ic => ic.remove());
    return (c.innerText || c.textContent || '').replace(/\s+/g, ' ').trim();
  };

  const findModeBtns = () => {
    const btns = [...document.querySelectorAll('button, [role="button"], [role="tab"]')];
    const chatBtn = btns.find(b => /^(对话|Chat)$/i.test(getLabel(b))) || null;
    const taskBtn = btns.find(b => /^(任务|Task)$/i.test(getLabel(b))) || null;
    return { chatBtn, taskBtn };
  };

  const findPicker = () => {
    const btns = [...document.querySelectorAll('button, [role="button"], [role="tab"]')];
    return btns.find(b => /^(自动|Auto|[\d.]+\s*(?:Hydrogen|Neon|Carbon|Argon)|Neon|Hydrogen|Carbon|快速|思考|Pro|Flash)$/i.test(cleanText(b))) || null;
  };

  const scanPickerMenu = async (pickerBtn) => {
    try {
      const ITEM_SEL = 'button, [role="menuitem"], [role="menuitemradio"], [role="option"], mat-option, li, [mat-menu-item], a, [aria-disabled="true"], div[class*="option"], div[class*="model"], div[class*="menu-item"]';
      const SUB_OPT_SEL = 'button, [role="menuitem"], [role="menuitemradio"], [role="option"], mat-option, [aria-disabled="true"]';
      const MODEL_LINE_RE = /^(自动|Auto|[\d.]+\s*(?:Hydrogen|Neon|Carbon|Argon|Pro|Flash|Ultra)|Gemini\b|Deep\s*Research|Orchestrator)/i;
      const DESC_RE = /根据需求调整回答|日常帮助|更深入的分析|代码和复杂工作|快速、高效|深度适中|超级详尽/g;
      const BADGE_LINE_RE = /^(升级|Upgrade|Ultra|New|新|Beta)$/i;
      const TRAILING_BADGE_RE = /\s+(?:升级|Upgrade|Ultra|New|新|Beta)$/i;

      const findTopPane = () => {
        const panes = [...document.querySelectorAll('.cdk-overlay-pane')];
        for (let i = panes.length - 1; i >= 0; i--) {
          const p = panes[i];
          const r = p.getBoundingClientRect();
          if (r.width <= 40 || r.height <= 40) continue;
          const st = getComputedStyle(p);
          if (st.display === 'none' || st.visibility === 'hidden' || parseFloat(st.opacity || '1') <= 0) continue;
          const items = p.querySelectorAll(ITEM_SEL);
          if (items.length > 0) return { pane: p, count: items.length };
        }
        return null;
      };

      const extractModelName = (el) => {
        const clone = el.cloneNode(true);
        clone.querySelectorAll(ICON_SEL).forEach(ic => ic.remove());
        clone.querySelectorAll('br').forEach(br => br.replaceWith('\n'));
        clone.querySelectorAll('div, p, li, h1, h2, h3, h4, h5, h6').forEach(blk => {
          if (blk !== clone && blk.parentNode) blk.append('\n');
        });
        const raw = clone.innerText || clone.textContent || '';
        const lines = raw
          .split(/\r?\n/)
          .map(s => s.replace(/\s+/g, ' ').trim())
          .filter(Boolean);

        const matched = lines.find(l => MODEL_LINE_RE.test(l));
        if (matched) {
          let name = matched.replace(DESC_RE, '').replace(TRAILING_BADGE_RE, '').trim();
          if (name && name.length <= 40) return name;
        }

        const candLines = raw
          .replace(DESC_RE, '')
          .split(/\r?\n/)
          .map(s => s.replace(/\s+/g, ' ').trim())
          .filter(s => s && !BADGE_LINE_RE.test(s) && !/^(思考等级|Thinking\s*level)$/i.test(s));
        let fallback = (candLines[0] || '').replace(TRAILING_BADGE_RE, '').trim();
        if (!fallback || fallback.length > 40) return '';
        return fallback;
      };

      pickerBtn.click();
      let pane = null;
      let lastCnt = -1;
      for (let k = 0; k < 10; k++) {
        await sleep(150);
        const hit = findTopPane();
        if (hit) {
          pane = hit.pane;
          if (hit.count === lastCnt) break;
          lastCnt = hit.count;
        }
      }

      const openList = [];
      const lockedList = [];
      const depths = [];

      if (pane) {
        await sleep(200);
        const latest = findTopPane();
        if (latest) pane = latest.pane;
        const nodes = [...pane.querySelectorAll(ITEM_SEL)];
        const modelMap = new Map();
        for (const n of nodes) {
          if (n.tagName !== 'BUTTON' && n.querySelectorAll(SUB_OPT_SEL).length > 1) {
            continue;
          }
          const t = (n.innerText || '').replace(/\s+/g, ' ').trim();
          if (!t || /^(思考等级|Thinking\s*level|快速、高效|深度适中|超级详尽)$/i.test(t)) continue;
          const mDepth = t.match(/^(低|中|高|Low|Medium|High)(?:\s|$)/i);
          if (mDepth) {
            if (!depths.includes(mDepth[1])) depths.push(mDepth[1]);
            continue;
          }
          const ariaLabel = n.getAttribute('aria-label') || '';
          const hasLockIcon = [...n.querySelectorAll('mat-icon, [fonticon], [data-mat-icon-name], svg, img')].some(el => {
            const cls = typeof el.className === 'string' ? el.className : (el.className?.baseVal || '');
            const sig = [
              el.innerText || '',
              el.getAttribute('fonticon') || '',
              el.getAttribute('data-mat-icon-name') || '',
              el.getAttribute('aria-label') || '',
              cls,
            ].join(' ');
            return /lock|upgrade|workspace_premium|diamond/i.test(sig);
          });
          const opacityStr = getComputedStyle(n).opacity || '1';
          const isLocked = Boolean(n.disabled)
            || n.getAttribute('aria-disabled') === 'true'
            || Boolean(n.closest('[aria-disabled="true"], [disabled]'))
            || /disabled|locked|upgrade|ultra/i.test(typeof n.className === 'string' ? n.className : '')
            || /升级|Upgrade|Ultra|仅限/i.test(t)
            || /锁|lock|升级|Upgrade|Ultra/i.test(ariaLabel)
            || hasLockIcon
            || parseFloat(opacityStr) < 0.78;
          const cleanName = extractModelName(n);
          if (!cleanName || cleanName.length > 40) continue;
          if (modelMap.has(cleanName)) {
            const prev = modelMap.get(cleanName);
            prev.locked = prev.locked || isLocked;
          } else {
            modelMap.set(cleanName, { name: cleanName, locked: isLocked });
          }
        }
        for (const entry of modelMap.values()) {
          if (entry.locked) lockedList.push(entry.name);
          else openList.push(entry.name);
        }
      }
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
      await sleep(180);
      return { open: openList, locked: lockedList, depths };
    } catch (e) {
      return { open: [], locked: [], depths: [] };
    }
  };

  let accountPlan = readGeminiPlan();
  let modelInfo = null;
  try {
    let chatPicker = findPicker();
    for (let w = 0; w < 6 && !chatPicker; w++) {
      await sleep(150);
      chatPicker = findPicker();
    }
    const { chatBtn, taskBtn } = findModeBtns();
    if (chatPicker) {
      const chatRes = await scanPickerMenu(chatPicker);
      let taskModels = [];
      let taskLocked = [];
      let taskDepths = [];
      if (taskBtn) {
        try {
          taskBtn.click();
          await sleep(450);
          const taskPicker = findPicker();
          if (taskPicker) {
            const taskRes = await scanPickerMenu(taskPicker);
            taskModels = taskRes.open;
            taskLocked = taskRes.locked;
            taskDepths = taskRes.depths;
          }
        } catch (e) {}
        if (chatBtn) {
          try {
            chatBtn.click();
            await sleep(250);
          } catch (e) {}
        }
      }
      const mergedLocked = [...new Set([...chatRes.locked, ...taskLocked])];
      if (chatRes.open.length > 0 || taskModels.length > 0 || mergedLocked.length > 0) {
        modelInfo = {
          chat: chatRes.open,
          task: taskModels,
          taskDepths,
          locked: mergedLocked,
          depths: chatRes.depths.length ? chatRes.depths : ['低', '中', '高'],
          hasTask: Boolean(taskBtn),
        };
      }
    }
  } catch (e) {}

  for (let i = 0; i < 15; i++) {
    if (!accountPlan) accountPlan = readGeminiPlan();
    if (location.hostname.includes('accounts.google.com')) {
      return { ok: false, error: '未登录，请先登录账号' };
    }
    const direct = parseQuota();
    if (direct) {
      if (modelInfo) direct.geminiModels = modelInfo;
      return direct;
    }

    const dismissBtn = findBtn([/^(知道了|暂不|跳过|以后再说|忽略|Got it|Not now|Skip|Dismiss)$/i]);
    if (dismissBtn) {
      dismissBtn.click();
      await sleep(160);
    }

    const settingsBtn = findBtn([/设置和帮助/, /^设置$/, /Settings\s*(&|and)\s*help/i, /^Settings$/i]);
    if (settingsBtn) break;

    if (i === 3 || i === 8) {
      const menuBtn = findBtn([/主菜单/, /展开/, /菜单/, /Main menu/i, /Open menu/i]);
      if (menuBtn) menuBtn.click();
    }
    await sleep(140);
  }

  let usageItem = findBtn([/用量限额|使用限额|Usage\s*limits?/i]);
  if (!usageItem) {
    const dismissBtn = findBtn([/^(知道了|暂不|跳过|以后再说|忽略|Got it|Not now|Skip|Dismiss)$/i]);
    if (dismissBtn) {
      dismissBtn.click();
      await sleep(160);
    }
    const settingsBtn = findBtn([/设置和帮助/, /^设置$/, /Settings\s*(&|and)\s*help/i, /^Settings$/i]);
    if (!settingsBtn) {
      return { ok: false, error: '未找到设置菜单（请确认已登录）' };
    }
    settingsBtn.click();
    for (let i = 0; i < 30; i++) {
      await sleep(150);
      usageItem = findBtn([/用量限额|使用限额|Usage\s*limits?/i]);
      if (usageItem) break;
      if (i === 10) {
        const retrySettings = findBtn([/设置和帮助/, /^设置$/, /Settings\s*(&|and)\s*help/i, /^Settings$/i]);
        if (retrySettings) retrySettings.click();
      }
    }
  }

  if (!usageItem) {
    return { ok: false, error: '未找到「用量限额」入口' };
  }

  usageItem.click();
  for (let i = 0; i < 35; i++) {
    await sleep(110);
    const res = parseQuota();
    if (res) {
      if (modelInfo) res.geminiModels = modelInfo;
      return res;
    }
  }
  return { ok: false, error: '打开了用量页但未读取到数值' };
})()
"#;

const AGY_NAV_MODELS_JS: &str = r#"
(async () => {
  const sleep = (ms) => new Promise(r => setTimeout(r, ms));
  const clickBtn = (re, allowDiv) => {
    const sel1 = 'button, a, [role="tab"], [role="menuitem"], [role="button"]';
    const els1 = [...document.querySelectorAll(sel1)];
    const hit1 = els1.find(e => re.test((e.innerText || '').trim()) && (e.innerText || '').trim().length < 24);
    if (hit1) { hit1.click(); return 'btn:' + hit1.tagName; }
    if (allowDiv) {
      const els2 = [...document.querySelectorAll('div, span')];
      const hit2 = els2.find(e => re.test((e.innerText || '').trim()) && e.children.length === 0);
      if (hit2) {
        const clickable = hit2.closest(sel1);
        if (clickable) {
          clickable.click();
          return 'parent:' + clickable.tagName;
        }
        hit2.click();
        return 'el:' + hit2.tagName;
      }
    }
    return '';
  };
  let sHit = '';
  let ssoClicked = false;
  for (let i = 0; i < 24; i++) {
    sHit = clickBtn(/^Settings$|^设置$/i, true);
    if (sHit) break;
    if (!ssoClicked && (i === 0 || i === 4)) {
      const ssoHit = clickBtn(/^(Sign in|Sign in with Google|Continue|Continue with Google|登录|使用\s*Google\s*账号登录|继续)$/i, false);
      if (ssoHit) {
        ssoClicked = true;
        await sleep(1200);
        continue;
      }
    }
    await sleep(300);
  }
  await sleep(900);
  let uHit = '';
  for (let i = 0; i < 20; i++) {
    uHit = clickBtn(/^(Usage|用量|使用方法|Models(\s*&\s*Usage|\s+and\s+Usage)|模型与用量)$/i, true);
    if (uHit) break;
    await sleep(300);
  }
  let mHit = '';
  if (uHit) {
    await sleep(1000);
    mHit = clickBtn(/^(Models|模型)$/i, true);
    await sleep(600);
  } else {
    mHit = clickBtn(/^(Models|模型)$/i, true);
    await sleep(1600);
  }
  return { ok: Boolean(uHit || mHit), sHit, mHit: uHit ? (mHit ? uHit + '+' + mHit : uHit) : mHit };
})()
"#;

const STUDIO_SCRAPE_PEAKS_JS: &str = r#"
(() => {
  try {
    const ICON_SEL = 'mat-icon, .material-icons, .material-symbols-outlined, .material-symbols-rounded, .material-symbols-sharp, [fonticon], [data-mat-icon-name], svg';
    const cleanCellText = (el) => {
      if (!el) return '';
      const clone = el.cloneNode(true);
      clone.querySelectorAll(ICON_SEL).forEach(ic => ic.remove());
      return (clone.innerText || clone.textContent || '').replace(/\s+/g, ' ').trim();
    };
    const isInvalidModel = (s) => !s || /^(warning|check|check_circle|error|info|模型|Model)$/i.test(s);
    const rows = [...document.querySelectorAll('table tr, [role="row"]')];
    let modelIdx = -1, rpmIdx = -1, tpmIdx = -1, rpdIdx = -1;
    for (const r of rows) {
      const hdrs = [...r.querySelectorAll('th, [role="columnheader"]')];
      if (!hdrs.length) continue;
      hdrs.forEach((h, idx) => {
        const ht = cleanCellText(h);
        if (modelIdx < 0 && /模型|Model/i.test(ht)) modelIdx = idx;
        else if (rpmIdx < 0 && /\bRPM\b/i.test(ht)) rpmIdx = idx;
        else if (tpmIdx < 0 && /\bTPM\b/i.test(ht)) tpmIdx = idx;
        else if (rpdIdx < 0 && /\bRPD\b/i.test(ht)) rpdIdx = idx;
      });
      if (rpmIdx >= 0 || tpmIdx >= 0 || rpdIdx >= 0) break;
    }

    const peaks = [];
    let ready = false;
    const parseFrac = (s) => {
      const m = (s || '').match(/([\d.,]+)\s*([KMB]?)\s*\/\s*([\d.,]+)\s*([KMB]?)/i);
      if (!m) return null;
      const mul = (u) => ({'':1,'K':1e3,'M':1e6,'B':1e9}[(u||'').toUpperCase()] || 1);
      const cur = parseFloat(m[1].replace(/,/g, '')) * mul(m[2]);
      const lim = parseFloat(m[3].replace(/,/g, '')) * mul(m[4]);
      if (!lim || lim <= 0) return null;
      const raw = `${m[1]}${(m[2] || '').toUpperCase()}/${m[3]}${(m[4] || '').toUpperCase()}`;
      return { cur, lim, pct: Math.min(100, Math.round((cur / lim) * 1000) / 10), raw };
    };
    const hasHeaderCols = rpmIdx >= 0 || tpmIdx >= 0 || rpdIdx >= 0;
    for (const r of rows) {
      const cellEls = [...r.querySelectorAll('td, [role="cell"]')];
      if (cellEls.length < 4) continue;
      const cells = cellEls.map(c => cleanCellText(c));
      let model = '';
      if (modelIdx >= 0 && modelIdx < cells.length) {
        model = cells[modelIdx];
      } else {
        model = cells.find(c => !isInvalidModel(c) && !/\d\s*\/\s*[\d.]/.test(c) && !/^[-–—\s\d.,%KMB]+$/i.test(c)) || '';
      }
      if (isInvalidModel(model)) continue;

      let rpm = null, tpm = null, rpd = null;
      if (hasHeaderCols) {
        rpm = (rpmIdx >= 0 && rpmIdx < cells.length) ? parseFrac(cells[rpmIdx]) : null;
        tpm = (tpmIdx >= 0 && tpmIdx < cells.length) ? parseFrac(cells[tpmIdx]) : null;
        rpd = (rpdIdx >= 0 && rpdIdx < cells.length) ? parseFrac(cells[rpdIdx]) : null;
        const idxList = [rpmIdx, tpmIdx, rpdIdx].filter(i => i >= 0 && i < cells.length);
        if (rpm || tpm || rpd || idxList.some(i => /\d\s*\/\s*[\d.]/.test(cells[i]))) {
          ready = true;
        }
      } else {
        const fracCells = [];
        for (const c of cells) {
          if (/\d\s*\/\s*[\d.]/.test(c)) ready = true;
          const f = parseFrac(c);
          if (f) fracCells.push(f);
        }
        if (fracCells.length >= 1) rpm = fracCells[0];
        if (fracCells.length >= 2) tpm = fracCells[1];
        if (fracCells.length >= 3) rpd = fracCells[2];
      }
      const hasCall = (rpd && rpd.cur > 0) || (rpm && rpm.cur > 0) || (tpm && tpm.cur > 0);
      if (hasCall) {
        let primary = null;
        if (rpd) {
          primary = { k: 'RPD', pct: rpd.pct, raw: rpd.raw };
        } else {
          const alts = [
            tpm && { k: 'TPM', pct: tpm.pct, raw: tpm.raw },
            rpm && { k: 'RPM', pct: rpm.pct, raw: rpm.raw },
          ].filter(Boolean);
          alts.sort((a, b) => b.pct - a.pct);
          primary = alts[0];
        }
        if (primary) {
          peaks.push({
            name: model,
            rpdPct: rpd ? rpd.pct : null,
            rpdRaw: rpd ? rpd.raw : '',
            rpmPct: rpm ? rpm.pct : null,
            rpmRaw: rpm ? rpm.raw : '',
            tpmPct: tpm ? tpm.pct : null,
            tpmRaw: tpm ? tpm.raw : '',
            pct: primary.pct,
            primaryMetric: primary.k,
            qty: `${primary.k} ${primary.raw}`,
            reset: '太平洋时间 00:00 重置',
          });
        }
      }
    }
    peaks.sort((a, b) => {
      const ar = a.primaryMetric === 'RPD' ? 0 : 1;
      const br = b.primaryMetric === 'RPD' ? 0 : 1;
      if (ar !== br) return ar - br;
      return b.pct - a.pct;
    });
    return { ready, peaks: peaks.slice(0, 6) };
  } catch (e) {
    return { ready: false, peaks: [] };
  }
})()
"#;

pub fn find_browser_exe() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let push_env = |list: &mut Vec<PathBuf>, var: &str, rel: &str| {
        if let Ok(base) = std::env::var(var) {
            if !base.is_empty() {
                list.push(PathBuf::from(base).join(rel));
            }
        }
    };
    push_env(
        &mut candidates,
        "PROGRAMFILES(X86)",
        r"Microsoft\Edge\Application\msedge.exe",
    );
    push_env(
        &mut candidates,
        "PROGRAMFILES",
        r"Microsoft\Edge\Application\msedge.exe",
    );
    push_env(
        &mut candidates,
        "PROGRAMFILES",
        r"Google\Chrome\Application\chrome.exe",
    );
    push_env(
        &mut candidates,
        "PROGRAMFILES(X86)",
        r"Google\Chrome\Application\chrome.exe",
    );
    push_env(
        &mut candidates,
        "LOCALAPPDATA",
        r"Google\Chrome\Application\chrome.exe",
    );

    // 常见默认路径兜底
    candidates.push(PathBuf::from(
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    ));
    candidates.push(PathBuf::from(
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ));
    candidates.push(PathBuf::from(
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    ));
    candidates.push(PathBuf::from(
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ));

    candidates.into_iter().find(|p| p.is_file())
}

pub fn cleanup_profile_browsers(profile_dir: &Path) {
    #[cfg(target_os = "windows")]
    {
        let needle = profile_dir.to_string_lossy().replace('\'', "''");
        if needle.trim().is_empty() {
            return;
        }
        let ps_script = format!(
            "Get-CimInstance Win32_Process -Filter \"Name='msedge.exe' OR Name='chrome.exe'\" | Where-Object {{ $_.CommandLine -like '*{needle}*' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}"
        );
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(mut child) = cmd.spawn() {
            let _ = child.wait();
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = profile_dir;
}

pub fn cleanup_orphan_headless(data_dir: &Path) {
    #[cfg(target_os = "windows")]
    {
        let profile_dir = data_dir.join("browser_profile");
        let needle = profile_dir.to_string_lossy().replace('\'', "''");
        let ps_script = format!(
            "Get-CimInstance Win32_Process -Filter \"Name='msedge.exe' OR Name='chrome.exe'\" | Where-Object {{ $_.CommandLine -like '*{needle}*' -and $_.CommandLine -like '*--headless*' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}"
        );
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(mut child) = cmd.spawn() {
            let _ = child.wait();
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = data_dir;
}

// The profile directory survives clearing logins. Only try silent recovery
// when the dedicated browser still has a cookie database.
pub fn has_login_cookies(data_dir: &Path) -> bool {
    let profile = data_dir.join("browser_profile/Default");
    profile.join("Network/Cookies").is_file() || profile.join("Cookies").is_file()
}

pub fn has_profile_browser_running(data_dir: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        let profile_dir = data_dir.join("browser_profile");
        let needle = profile_dir.to_string_lossy().replace('\'', "''");
        let ps_script = format!(
            "$p = Get-CimInstance Win32_Process -Filter \"Name='msedge.exe' OR Name='chrome.exe'\" | Where-Object {{ $_.CommandLine -like '*{needle}*' }} | Select-Object -First 1; if ($p) {{ Write-Output 'RUNNING' }}"
        );
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        if let Ok(out) = cmd.output() {
            return String::from_utf8_lossy(&out.stdout).contains("RUNNING");
        }
        false
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = data_dir;
        false
    }
}

pub fn prune_browser_profile(data_dir: &Path) {
    let profile_dir = data_dir.join("browser_profile");
    if !profile_dir.is_dir() || has_profile_browser_running(data_dir) {
        return;
    }

    const TOP_DIRS: &[&str] = &[
        "component_crx_cache",
        "Edge Entity Extraction",
        "EdgeLanguageDetectionModel",
        "Safe Browsing",
        "Typosquatting",
        "ZxcvbnData",
        "ProvenanceDataTensors",
        "Edge Sidebar",
        "Edge Signal Triggers",
        "SmartScreen",
        "GrShaderCache",
        "ShaderCache",
        "GraphiteDawnCache",
        "Crashpad",
        "BrowserMetrics",
    ];
    for name in TOP_DIRS {
        let p = profile_dir.join(name);
        if p.is_dir() {
            let _ = fs::remove_dir_all(&p);
        }
    }

    const TOP_FILES: &[&str] = &["BrowserMetrics-spare.pma"];
    for name in TOP_FILES {
        let p = profile_dir.join(name);
        if p.is_file() {
            let _ = fs::remove_file(&p);
        }
    }

    let default_dir = profile_dir.join("Default");
    if default_dir.is_dir() {
        const DEFAULT_SUBDIRS: &[&str] = &[
            "Cache",
            "Code Cache",
            "GPUCache",
            "DawnGraphiteCache",
            "DawnWebGPUCache",
            "Service Worker",
            "EdgeCoupons",
            "OptimizationGuidePredictionModels",
        ];
        for name in DEFAULT_SUBDIRS {
            let p = default_dir.join(name);
            if p.is_dir() {
                let _ = fs::remove_dir_all(&p);
            }
        }
    }
}

pub fn open_login_browser(data_dir: &Path) -> Result<(Child, u16), String> {
    let browser_exe = find_browser_exe()
        .ok_or_else(|| "未检测到 Edge 或 Chrome 浏览器，请先安装其中之一".to_string())?;
    cleanup_orphan_headless(data_dir);

    for name in ["api_session.json", "agy_session.json", "aistudio_session.json"] {
        let p = data_dir.join(name);
        if p.exists() {
            let _ = fs::remove_file(&p);
        }
    }

    let port = free_local_port()?;
    let profile_dir = data_dir.join("browser_profile");
    fs::create_dir_all(&profile_dir)
        .map_err(|e| format!("创建 browser_profile 失败: {e}"))?;

    let mut cmd = Command::new(&browser_exe);
    cmd.arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg(format!("--remote-debugging-port={port}"))
        .arg("--remote-allow-origins=*")
        .arg("--disable-component-update")
        .arg("--disable-background-networking")
        .arg("--disable-sync")
        .arg("--disable-extensions")
        .arg("--disk-cache-size=4194304")
        .arg("--media-cache-size=1048576")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg(GEMINI_URL)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let child = cmd
        .spawn()
        .map_err(|e| format!("启动登录浏览器失败: {e}"))?;
    Ok((child, port))
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn shutdown(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn is_exited(&mut self) -> bool {
        if let Some(child) = self.0.as_mut() {
            matches!(child.try_wait(), Ok(Some(_)))
        } else {
            true
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(crate) fn free_local_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("分配本地调试端口失败: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取本地端口失败: {e}"))?
        .port();
    Ok(port)
}

fn start_headless_browser(
    browser_exe: &Path,
    profile_dir: &Path,
    initial_url: &str,
) -> Result<(ChildGuard, u16), String> {
    let port = free_local_port()?;
    let _ = fs::create_dir_all(profile_dir);

    let mut cmd = Command::new(browser_exe);
    cmd.arg("--headless=new")
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg(format!("--remote-debugging-port={port}"))
        .arg("--remote-allow-origins=*")
        .arg("--window-size=1440,900")
        .arg("--disable-gpu")
        .arg("--disable-gpu-shader-disk-cache")
        .arg("--disable-extensions")
        .arg("--disable-background-mode")
        .arg("--disable-component-update")
        .arg("--disable-background-networking")
        .arg("--disk-cache-size=4194304")
        .arg("--media-cache-size=1048576")
        .arg("--disable-default-apps")
        .arg("--disable-sync")
        .arg("--disable-breakpad")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg(initial_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = cmd
        .spawn()
        .map_err(|e| format!("启动无头浏览器失败: {e}"))?;
    Ok((ChildGuard(Some(child)), port))
}

pub(crate) async fn fetch_page_targets(port: u16) -> Option<Vec<(String, String)>> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(1200))
        .build()
        .ok()?;
    let endpoint = format!("http://127.0.0.1:{port}/json/list");
    let resp = client.get(&endpoint).send().await.ok()?;
    let targets = resp.json::<Vec<Value>>().await.ok()?;
    let pages = targets
        .into_iter()
        .filter_map(|t| {
            if t.get("type").and_then(|v| v.as_str()) != Some("page") {
                return None;
            }
            let ws = t
                .get("webSocketDebuggerUrl")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())?
                .to_string();
            let url = t
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some((url, ws))
        })
        .collect();
    Some(pages)
}

pub(crate) async fn find_page_ws_on_port(port: u16, prefer_hosts: &[&str]) -> Result<String, String> {
    let pages = fetch_page_targets(port)
        .await
        .ok_or_else(|| format!("无法连接浏览器调试端口 {port}"))?;
    let chosen = pages
        .iter()
        .find(|(u, _)| prefer_hosts.iter().any(|h| u.contains(h)))
        .or_else(|| pages.first())
        .map(|(_, ws)| ws.clone());
    chosen.ok_or_else(|| format!("端口 {port} 未找到可用页面 target"))
}

pub async fn check_login_ready_on_port(port: u16) -> bool {
    let Some(pages) = fetch_page_targets(port).await else {
        return false;
    };
    let candidates: Vec<String> = pages
        .into_iter()
        .filter(|(u, _)| u.contains("gemini.google.com/app") && !u.contains("accounts.google.com"))
        .map(|(_, ws)| ws)
        .collect();
    for ws in candidates {
        let Ok(mut cdp) = MiniCdpClient::connect(&ws).await else {
            continue;
        };
        let ready = match cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": LOGIN_READY_JS, "returnByValue": true }),
                Duration::from_secs(2),
            )
            .await
        {
            Ok(res) => res
                .get("result")
                .and_then(|r| r.get("result"))
                .and_then(|r| r.get("value"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            Err(_) => false,
        };
        cdp.close().await;
        if ready {
            return true;
        }
    }
    false
}

pub async fn close_browser_on_port(port: u16) {
    if let Ok(ws) = find_page_ws_on_port(port, &[]).await {
        if let Ok(mut cdp) = MiniCdpClient::connect(&ws).await {
            let _ = cdp
                .call("Browser.close", json!({}), Duration::from_secs(1))
                .await;
            cdp.close().await;
        }
    }
}

async fn wait_for_page_ws(
    port: u16,
    guard: &mut ChildGuard,
    prefer_hosts: &[&str],
    timeout_dur: Duration,
) -> Result<String, String> {
    let deadline = Instant::now() + timeout_dur;

    while Instant::now() < deadline {
        if guard.is_exited() {
            return Err("浏览器进程已退出（若登录窗口未关闭请先关闭后再刷新）".to_string());
        }
        if let Some(pages) = fetch_page_targets(port).await {
            let chosen = pages
                .iter()
                .find(|(u, _)| prefer_hosts.iter().any(|h| u.contains(h)))
                .or_else(|| pages.first())
                .map(|(_, ws)| ws.clone());
            if let Some(ws) = chosen {
                return Ok(ws);
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    Err("无头浏览器调试接口连接超时".to_string())
}

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub struct MiniCdpClient {
    write: SplitSink<WsStream, Message>,
    read: SplitStream<WsStream>,
    next_id: i64,
    pub events: Vec<Value>,
}

impl MiniCdpClient {
    pub async fn connect(ws_url: &str) -> Result<Self, String> {
        let (ws, _) = tokio_tungstenite::connect_async(ws_url)
            .await
            .map_err(|e| format!("CDP WebSocket 连接失败: {e}"))?;
        let (write, read) = ws.split();
        Ok(Self {
            write,
            read,
            next_id: 1,
            events: Vec::new(),
        })
    }

    pub async fn call(
        &mut self,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        })
        .to_string();

        self.write
            .send(Message::Text(payload))
            .await
            .map_err(|e| format!("CDP 发送失败({method}): {e}"))?;

        let end = tokio::time::Instant::now() + deadline;
        loop {
            let next_msg = tokio::time::timeout_at(end, self.read.next())
                .await
                .map_err(|_| format!("CDP 调用超时({method})"))?;
            let Some(item) = next_msg else {
                return Err(format!("CDP WebSocket 已关闭({method})"));
            };
            let msg = item.map_err(|e| format!("CDP 读取失败({method}): {e}"))?;
            match msg {
                Message::Text(txt) => {
                    let Ok(val) = serde_json::from_str::<Value>(&txt) else {
                        continue;
                    };
                    if val.get("id").and_then(|v| v.as_i64()) == Some(id) {
                        if let Some(err) = val.get("error") {
                            return Err(format!("CDP 错误({method}): {err}"));
                        }
                        return Ok(val);
                    }
                    if val.get("method").is_some() {
                        self.events.push(val);
                    }
                }
                Message::Close(_) => return Err(format!("CDP 连接关闭({method})")),
                _ => {}
            }
        }
    }

    /// 在最多 `wait` 时间内拉取 CDP 事件到 `self.events`；连接关闭时返回 Err。
    pub(crate) async fn pump_events(&mut self, wait: Duration) -> Result<usize, String> {
        let mut count = 0usize;
        let end = tokio::time::Instant::now() + wait;
        loop {
            let now = tokio::time::Instant::now();
            if now >= end {
                return Ok(count);
            }
            let remaining = end - now;
            match tokio::time::timeout(remaining, self.read.next()).await {
                Err(_) => return Ok(count),
                Ok(None) => return Err("CDP WebSocket 已关闭".to_string()),
                Ok(Some(Err(e))) => return Err(format!("CDP 读取失败: {e}")),
                Ok(Some(Ok(Message::Text(txt)))) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                        if val.get("method").is_some() {
                            self.events.push(val);
                            count += 1;
                        }
                    }
                }
                Ok(Some(Ok(Message::Close(_)))) => {
                    return Err("CDP 连接关闭".to_string());
                }
                Ok(Some(Ok(_))) => {}
            }
        }
    }

    pub async fn close(mut self) {
        let _ = self.write.send(Message::Close(None)).await;
    }
}

fn decode_base64_utf8(input: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

// ================= v3 防乱序指纹生成器（1:1 移植自 v1.0.4） =================

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum PathKey {
    Idx(usize),
    Key(String),
}

impl PathKey {
    fn to_value(&self) -> Value {
        match self {
            PathKey::Idx(i) => Value::from(*i),
            PathKey::Key(s) => Value::String(s.clone()),
        }
    }

    fn key_hint_str(&self) -> String {
        match self {
            PathKey::Idx(i) => i.to_string(),
            PathKey::Key(s) => s.to_ascii_lowercase(),
        }
    }
}

fn path_to_json(path: &[PathKey]) -> Value {
    Value::Array(path.iter().map(PathKey::to_value).collect())
}

fn get_by_pk<'a>(root: &'a Value, path: &[PathKey]) -> Option<&'a Value> {
    let mut cur = root;
    for step in path {
        match step {
            PathKey::Idx(i) => cur = cur.as_array()?.get(*i)?,
            PathKey::Key(k) => cur = cur.as_object()?.get(k)?,
        }
    }
    Some(cur)
}

fn walk_leaves<'a>(node: &'a Value, path: &mut Vec<PathKey>, out: &mut Vec<(Vec<PathKey>, &'a Value)>) {
    match node {
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                path.push(PathKey::Idx(i));
                walk_leaves(item, path, out);
                path.pop();
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                path.push(PathKey::Key(k.clone()));
                walk_leaves(v, path, out);
                path.pop();
            }
        }
        other => out.push((path.clone(), other)),
    }
}

fn walk_ts_nodes(node: &Value, path: &mut Vec<PathKey>, out: &mut Vec<(Vec<PathKey>, f64)>) {
    if let Some(ts) = parse_any_ts(node) {
        out.push((path.clone(), ts));
        return;
    }
    match node {
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                path.push(PathKey::Idx(i));
                walk_ts_nodes(item, path, out);
                path.pop();
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                path.push(PathKey::Key(k.clone()));
                walk_ts_nodes(v, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

fn match_pct_modes(val: f64, target_pct: f64) -> Vec<(f64, bool, f64)> {
    let mut hits = Vec::new();
    if (0.0..=100.0).contains(&val) && (val - target_pct).abs() <= 0.6 {
        hits.push((1.0, false, (val - target_pct).abs()));
    }
    if (0.0..=1.0).contains(&val) && (val * 100.0 - target_pct).abs() <= 0.6 {
        hits.push((100.0, false, (val * 100.0 - target_pct).abs()));
    }
    let rem = 100.0 - target_pct;
    if (0.0..=100.0).contains(&val) && (val - rem).abs() <= 0.6 {
        hits.push((1.0, true, (val - rem).abs()));
    }
    if (0.0..=1.0).contains(&val) && ((1.0 - val) * 100.0 - target_pct).abs() <= 0.6 {
        hits.push((100.0, true, ((1.0 - val) * 100.0 - target_pct).abs()));
    }
    hits
}

fn parse_reset_datetime(reset_str: &str) -> Option<f64> {
    let s = reset_str.trim();
    if s.is_empty() {
        return None;
    }
    let now = Local::now();

    // 1) "M月D日 H:MM" / "4月15日17:30"
    if let Some(m_pos) = s.find('月') {
        if let Some(d_rel) = s[m_pos + '月'.len_utf8()..].find('日') {
            let d_pos = m_pos + '月'.len_utf8() + d_rel;
            let m_part: String = s[..m_pos]
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let d_part: String = s[m_pos + '月'.len_utf8()..d_pos]
                .trim()
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect();
            let rest = s[d_pos + '日'.len_utf8()..].trim();
            if let (Ok(month), Ok(day)) = (m_part.parse::<u32>(), d_part.parse::<u32>()) {
                if let Some((hour, minute)) = parse_hh_mm(rest).map(|(h, m, _)| (h, m)) {
                    let cur_year = chrono::Datelike::year(&now);
                    if let (Some(date), Some(time)) = (
                        NaiveDate::from_ymd_opt(cur_year, month, day),
                        NaiveTime::from_hms_opt(hour, minute, 0),
                    ) {
                        let ndt = NaiveDateTime::new(date, time);
                        if let Some(mut dt) = Local.from_local_datetime(&ndt).earliest() {
                            if dt < now - ChronoDur::hours(12) {
                                if let Some(date_next) =
                                    NaiveDate::from_ymd_opt(cur_year + 1, month, day)
                                {
                                    let ndt_next = NaiveDateTime::new(date_next, time);
                                    if let Some(dt_next) =
                                        Local.from_local_datetime(&ndt_next).earliest()
                                    {
                                        dt = dt_next;
                                    }
                                }
                            }
                            return Some(dt.timestamp() as f64);
                        }
                    }
                }
            }
        }
    }

    // 2) "HH:MM (AM|PM)?"
    if let Some((mut hour, minute, ampm)) = parse_hh_mm(s) {
        if ampm == "PM" && hour < 12 {
            hour += 12;
        } else if ampm == "AM" && hour == 12 {
            hour = 0;
        }
        if let Some(time) = NaiveTime::from_hms_opt(hour, minute, 0) {
            let ndt = NaiveDateTime::new(now.date_naive(), time);
            if let Some(mut dt) = Local.from_local_datetime(&ndt).earliest() {
                if dt <= now {
                    dt += ChronoDur::days(1);
                }
                return Some(dt.timestamp() as f64);
            }
        }
    }

    None
}

fn parse_hh_mm(s: &str) -> Option<(u32, u32, String)> {
    let chars: Vec<char> = s.chars().collect();
    for i in 0..chars.len() {
        if chars[i] == ':' || chars[i] == '：' {
            let mut h_str = String::new();
            let mut j = i;
            while j > 0 && chars[j - 1].is_ascii_digit() && h_str.len() < 2 {
                j -= 1;
                h_str.insert(0, chars[j]);
            }
            let mut m_str = String::new();
            let mut k = i + 1;
            while k < chars.len() && chars[k].is_ascii_digit() && m_str.len() < 2 {
                m_str.push(chars[k]);
                k += 1;
            }
            if !h_str.is_empty() && m_str.len() == 2 {
                if let (Ok(h), Ok(m)) = (h_str.parse::<u32>(), m_str.parse::<u32>()) {
                    if h <= 23 && m <= 59 {
                        let tail: String = chars[k..].iter().collect();
                        let up = tail.trim().to_ascii_uppercase();
                        let ampm = if up.starts_with("AM") {
                            "AM"
                        } else if up.starts_with("PM") {
                            "PM"
                        } else {
                            ""
                        };
                        return Some((h, m, ampm.to_string()));
                    }
                }
            }
        }
    }
    None
}

fn detect_pool_discriminator(
    item_cur: &Value,
    item_wk: &Value,
    val_rel_path: &[PathKey],
) -> (Option<Vec<PathKey>>, Value, Value) {
    let mut cur_raw = Vec::new();
    let mut wk_raw = Vec::new();
    let mut buf = Vec::new();
    walk_leaves(item_cur, &mut buf, &mut cur_raw);
    buf.clear();
    walk_leaves(item_wk, &mut buf, &mut wk_raw);

    let cur_leaves: HashMap<Vec<PathKey>, &Value> = cur_raw.into_iter().collect();
    let wk_leaves: HashMap<Vec<PathKey>, &Value> = wk_raw.into_iter().collect();

    let mut ts_cur = Vec::new();
    let mut ts_wk = Vec::new();
    buf.clear();
    walk_ts_nodes(item_cur, &mut buf, &mut ts_cur);
    buf.clear();
    walk_ts_nodes(item_wk, &mut buf, &mut ts_wk);
    let ts_prefixes: HashSet<Vec<PathKey>> = ts_cur
        .into_iter()
        .chain(ts_wk)
        .map(|(p, _)| p)
        .collect();

    let is_under_ts = |path: &[PathKey]| -> bool {
        ts_prefixes
            .iter()
            .any(|tp| !tp.is_empty() && path.len() >= tp.len() && &path[..tp.len()] == tp.as_slice())
    };

    let mut all_paths: HashSet<Vec<PathKey>> = HashSet::new();
    for p in cur_leaves.keys() {
        all_paths.insert(p.clone());
    }
    for p in wk_leaves.keys() {
        all_paths.insert(p.clone());
    }

    let mut candidates: Vec<(i32, usize, Vec<PathKey>, Value, Value)> = Vec::new();
    for p in all_paths {
        if p.is_empty() || p.as_slice() == val_rel_path || is_under_ts(&p) {
            continue;
        }
        let vc = cur_leaves.get(&p).copied().unwrap_or(&Value::Null);
        let vw = wk_leaves.get(&p).copied().unwrap_or(&Value::Null);
        if vc == vw {
            continue;
        }
        if parse_any_ts(vc).is_some() || parse_any_ts(vw).is_some() {
            continue;
        }

        let key_hint = p
            .iter()
            .map(PathKey::key_hint_str)
            .collect::<Vec<_>>()
            .join(" ");
        let has_str_kw = ["type", "id", "kind", "window", "period", "name", "tier", "scope", "pool"]
            .iter()
            .any(|k| key_hint.contains(k));
        let has_int_kw = [
            "type", "id", "kind", "window", "period", "duration", "sec", "hour", "day",
        ]
        .iter()
        .any(|k| key_hint.contains(k));

        let priority = match (vc, vw) {
            (Value::String(sc), Value::String(sw)) if sc.len() <= 64 && sw.len() <= 64 => {
                if sc.bytes().all(|b| b.is_ascii_digit()) && !sc.is_empty()
                    || sw.bytes().all(|b| b.is_ascii_digit()) && !sw.is_empty()
                {
                    60
                } else if has_str_kw {
                    1
                } else {
                    10
                }
            }
            (Value::Number(nc), Value::Number(nw)) if nc.is_i64() && nw.is_i64() => {
                let ic = nc.as_i64().unwrap_or(0);
                let iw = nw.as_i64().unwrap_or(0);
                if ic.abs() > 100_000 || iw.abs() > 100_000 {
                    55
                } else if has_int_kw {
                    5
                } else {
                    25
                }
            }
            (Value::Null, other) | (other, Value::Null) => match other {
                Value::String(s) if !s.is_empty() && s.len() <= 64 => {
                    if s.bytes().all(|b| b.is_ascii_digit()) {
                        70
                    } else if has_str_kw {
                        3
                    } else {
                        18
                    }
                }
                Value::Number(n) if n.is_i64() => {
                    if n.as_i64().unwrap_or(0).abs() > 100_000 {
                        65
                    } else if has_int_kw {
                        8
                    } else {
                        35
                    }
                }
                _ => continue,
            },
            _ => continue,
        };

        candidates.push((priority, p.len(), p, vc.clone(), vw.clone()));
    }

    if candidates.is_empty() {
        return (None, Value::Null, Value::Null);
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let (_, _, id_rel, cur_id, wk_id) = candidates.into_iter().next().unwrap();
    (Some(id_rel), cur_id, wk_id)
}

fn detect_pool_ts_rel_path(
    item_cur: &Value,
    item_wk: &Value,
    target_cur_ts: Option<f64>,
    target_wk_ts: Option<f64>,
) -> Option<Vec<PathKey>> {
    let now = now_unix_secs();
    let mut buf = Vec::new();
    let mut cur_raw = Vec::new();
    let mut wk_raw = Vec::new();
    walk_ts_nodes(item_cur, &mut buf, &mut cur_raw);
    buf.clear();
    walk_ts_nodes(item_wk, &mut buf, &mut wk_raw);

    let mut cur_ts_map: HashMap<Vec<PathKey>, f64> = HashMap::new();
    for (p, ts) in cur_raw {
        if !p.is_empty() && ts >= now - 1800.0 && ts <= now + 16.0 * 86400.0 {
            cur_ts_map.insert(p, ts);
        }
    }
    let mut wk_ts_map: HashMap<Vec<PathKey>, f64> = HashMap::new();
    for (p, ts) in wk_raw {
        if !p.is_empty() && ts >= now - 1800.0 && ts <= now + 16.0 * 86400.0 {
            wk_ts_map.insert(p, ts);
        }
    }

    let mut best: Option<(f64, Vec<PathKey>)> = None;
    for (p, cur_ts) in &cur_ts_map {
        let Some(wk_ts) = wk_ts_map.get(p) else {
            continue;
        };
        let mut err = 0.0;
        if let Some(tc) = target_cur_ts {
            err += (cur_ts - tc).abs();
        }
        if let Some(tw) = target_wk_ts {
            err += (wk_ts - tw).abs();
        }
        if (target_cur_ts.is_some() || target_wk_ts.is_some()) && err > 12.0 * 3600.0 {
            continue;
        }
        let key_hint = p
            .iter()
            .map(PathKey::key_hint_str)
            .collect::<Vec<_>>()
            .join(" ");
        let bonus = if ["reset", "refresh", "expire", "end", "next"]
            .iter()
            .any(|k| key_hint.contains(k))
        {
            -500.0
        } else {
            0.0
        };
        let score = err + bonus;
        if best.as_ref().map(|b| score < b.0).unwrap_or(true) {
            best = Some((score, p.clone()));
        }
    }
    best.map(|(_, p)| p)
}

fn fingerprint_api_response(
    body: &str,
    dom_cur: Option<f64>,
    dom_wk: Option<f64>,
    dom_cur_rst: &str,
    dom_wk_rst: &str,
) -> Option<(f64, Value)> {
    let dom_cur = dom_cur?;
    let dom_wk = dom_wk?;
    let trees = unwrap_google_response(body);
    if trees.is_empty() {
        return None;
    }
    let root = Value::Array(trees);
    let now = now_unix_secs();
    let target_cur_ts = parse_reset_datetime(dom_cur_rst);
    let target_wk_ts = parse_reset_datetime(dom_wk_rst);

    let mut leaves = Vec::new();
    let mut path_buf = Vec::new();
    walk_leaves(&root, &mut path_buf, &mut leaves);

    let mut cur_cands: Vec<(Vec<PathKey>, f64, bool, f64)> = Vec::new();
    let mut wk_cands: Vec<(Vec<PathKey>, f64, bool, f64)> = Vec::new();
    let mut has_ts_cand = false;
    let mut has_matching_ts = false;
    const TS_MATCH_TOL: f64 = 12.0 * 3600.0;

    for (path, val) in leaves {
        if let Value::Number(n) = val {
            if let Some(v) = n.as_f64() {
                for (sc, inv, err) in match_pct_modes(v, dom_cur) {
                    cur_cands.push((path.clone(), sc, inv, err));
                }
                for (sc, inv, err) in match_pct_modes(v, dom_wk) {
                    wk_cands.push((path.clone(), sc, inv, err));
                }
            }
        }
        if let Some(ts_sec) = parse_any_ts(val) {
            if ts_sec >= now - 1800.0 && ts_sec <= now + 16.0 * 86400.0 {
                has_ts_cand = true;
                if target_cur_ts
                    .map(|t| (ts_sec - t).abs() <= TS_MATCH_TOL)
                    .unwrap_or(false)
                    || target_wk_ts
                        .map(|t| (ts_sec - t).abs() <= TS_MATCH_TOL)
                        .unwrap_or(false)
                {
                    has_matching_ts = true;
                }
            }
        }
    }

    if cur_cands.is_empty() || wk_cands.is_empty() {
        return None;
    }

    struct PairHit {
        score: f64,
        cp: Vec<PathKey>,
        cs: f64,
        cinv: bool,
        wp: Vec<PathKey>,
        ws: f64,
        winv: bool,
        is_sibling: bool,
        common_prefix: usize,
    }
    let mut best: Option<PairHit> = None;

    for (cp, cs, cinv, cerr) in &cur_cands {
        for (wp, ws, winv, werr) in &wk_cands {
            if cp == wp {
                continue;
            }
            let mode_penalty = if (cs - ws).abs() < 1e-6 && cinv == winv {
                0.0
            } else {
                6.0
            };
            let common_prefix = cp.iter().zip(wp.iter()).take_while(|(a, b)| a == b).count();
            let is_sibling = cp.len() == wp.len()
                && common_prefix < cp.len()
                && matches!(cp[common_prefix], PathKey::Idx(_))
                && matches!(wp[common_prefix], PathKey::Idx(_))
                && cp[common_prefix + 1..] == wp[common_prefix + 1..];
            let sibling_bonus = if is_sibling { -5.0 } else { 0.0 };
            let named_keys = cp.iter().filter(|x| matches!(x, PathKey::Key(_))).count();
            let named_bonus = if named_keys > 0 {
                -(3.0 + (named_keys.min(6) as f64) * 0.5)
            } else {
                0.0
            };
            let key_bonus = if cp.iter().any(|x| {
                let s = x.key_hint_str();
                ["usage", "percent", "pool", "quota", "limit"]
                    .iter()
                    .any(|k| s.contains(k))
            }) {
                -4.0
            } else {
                0.0
            };
            let score = cerr
                + werr
                + mode_penalty
                - (common_prefix as f64) * 0.25
                + sibling_bonus
                + named_bonus
                + key_bonus;
            if best.as_ref().map(|b| score < b.score).unwrap_or(true) {
                best = Some(PairHit {
                    score,
                    cp: cp.clone(),
                    cs: *cs,
                    cinv: *cinv,
                    wp: wp.clone(),
                    ws: *ws,
                    winv: *winv,
                    is_sibling,
                    common_prefix,
                });
            }
        }
    }

    let hit = best?;
    if hit.is_sibling {
        let list_path = &hit.cp[..hit.common_prefix];
        let cur_idx = match hit.cp[hit.common_prefix] {
            PathKey::Idx(i) => i,
            _ => return None,
        };
        let wk_idx = match hit.wp[hit.common_prefix] {
            PathKey::Idx(i) => i,
            _ => return None,
        };
        let val_rel_path = &hit.cp[hit.common_prefix + 1..];
        if let Some(Value::Array(pool_list)) = get_by_pk(&root, list_path) {
            if cur_idx < pool_list.len() && wk_idx < pool_list.len() {
                let item_cur = &pool_list[cur_idx];
                let item_wk = &pool_list[wk_idx];
                let (id_rel_path, cur_id, wk_id) =
                    detect_pool_discriminator(item_cur, item_wk, val_rel_path);
                let ts_rel_path =
                    detect_pool_ts_rel_path(item_cur, item_wk, target_cur_ts, target_wk_ts);
                // v3 同构池必须能锁定未来重置时间戳，否则拒绝（低用量下静态配置 JSON 易被 ±0.6 容差误命中）
                if let Some(ts_rel) = ts_rel_path {
                    let lock_bonus = (if id_rel_path.is_some() { 4.0 } else { 0.0 }) + 2.0;
                    let fp = json!({
                        "version": 3,
                        "list_path": path_to_json(list_path),
                        "val_rel_path": path_to_json(val_rel_path),
                        "scale": hit.cs,
                        "inv": hit.cinv,
                        "id_rel_path": id_rel_path.as_ref().map(|p| path_to_json(p)).unwrap_or(Value::Null),
                        "cur_id": cur_id,
                        "wk_id": wk_id,
                        "ts_rel_path": path_to_json(&ts_rel),
                        "cur_idx": cur_idx,
                        "wk_idx": wk_idx,
                    });
                    return Some((hit.score - lock_bonus, fp));
                }
            }
        }
    }

    // v1 兜底同样要求：响应中有未来重置时间戳；已知重置时间时必须有匹配时间戳；路径需有额度语义
    if !has_ts_cand {
        return None;
    }
    let targets_unknown = target_cur_ts.is_none() && target_wk_ts.is_none();
    if !targets_unknown && !has_matching_ts {
        return None;
    }
    let path_hint = hit
        .cp
        .iter()
        .chain(hit.wp.iter())
        .map(|k| k.key_hint_str())
        .collect::<Vec<_>>()
        .join(" ");
    let quota_path = ["usage", "percent", "pool", "quota", "limit", "remaining", "credit"]
        .iter()
        .any(|k| path_hint.contains(k));
    if targets_unknown && !quota_path {
        return None;
    }
    let fp = json!({
        "version": 1,
        "cur_path": path_to_json(&hit.cp),
        "cur_scale": hit.cs,
        "cur_inv": hit.cinv,
        "wk_path": path_to_json(&hit.wp),
        "wk_scale": hit.ws,
        "wk_inv": hit.winv,
    });
    Some((hit.score, fp))
}

/// 读取浏览器上下文中的全部 Cookie（含不同 Path/Domain，例如登录态 Path=/billing），
/// 返回 CDP 原始 cookie 对象数组；仅当调用方明确按域过滤后才会使用。
pub(crate) async fn get_all_cookie_objects(cdp: &mut MiniCdpClient) -> Vec<Value> {
    for method in ["Network.getAllCookies", "Storage.getCookies"] {
        if let Ok(res) = cdp
            .call(method, json!({}), Duration::from_secs(4))
            .await
        {
            if let Some(arr) = res
                .get("result")
                .and_then(|r| r.get("cookies"))
                .and_then(|c| c.as_array())
            {
                if !arr.is_empty() {
                    return arr.clone();
                }
            }
        }
    }
    Vec::new()
}

pub(crate) async fn get_cookies_map(cdp: &mut MiniCdpClient, urls: &[&str]) -> Map<String, Value> {
    let mut map = Map::new();
    if let Ok(res) = cdp
        .call(
            "Network.getCookies",
            json!({ "urls": urls }),
            Duration::from_secs(3),
        )
        .await
    {
        if let Some(arr) = res
            .get("result")
            .and_then(|r| r.get("cookies"))
            .and_then(|c| c.as_array())
        {
            for ck in arr {
                if let (Some(name), Some(val)) = (
                    ck.get("name").and_then(|v| v.as_str()),
                    ck.get("value").and_then(|v| v.as_str()),
                ) {
                    map.insert(name.to_string(), Value::String(val.to_string()));
                }
            }
        }
    }
    map
}

fn origin_from_url(raw: &str) -> String {
    if let Ok(u) = reqwest::Url::parse(raw) {
        if let Some(host) = u.host_str() {
            return match u.port() {
                Some(port) => format!("{}://{}:{}", u.scheme(), host, port),
                None => format!("{}://{}", u.scheme(), host),
            };
        }
    }
    "https://gemini.google.com".to_string()
}

pub struct CdpBatchResult {
    pub gemini: Option<Result<GeminiExtract, String>>,
    pub agy: Option<Result<AgyCache, String>>,
    pub studio: Option<Result<StudioCache, String>>,
}

fn sanitize_url_for_log(raw: &str) -> String {
    let base = raw.split(['?', '#']).next().unwrap_or(raw).trim();
    if base.is_empty() {
        "(empty)".to_string()
    } else {
        base.to_string()
    }
}

fn write_cdp_last_log(data_dir: &Path, logs: &[String]) {
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
    let mut content = format!("[{ts}] cdp batch calibration\n");
    for line in logs {
        content.push_str(line);
        content.push('\n');
    }
    let _ = fs::write(data_dir.join("cdp_last.log"), content.as_bytes());
}

pub(crate) fn extract_cdp_body(br: &Value) -> String {
    let Some(res_obj) = br.get("result") else {
        return String::new();
    };
    let raw_body = res_obj.get("body").and_then(|v| v.as_str()).unwrap_or("");
    if res_obj
        .get("base64Encoded")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        decode_base64_utf8(raw_body).unwrap_or_default()
    } else {
        raw_body.to_string()
    }
}

/// 将 `Network.requestWillBeSentExtraInfo` 中的请求头按大小写不敏感合并进 `base_headers`。
/// 跳过 `:` 开头的 HTTP/2 伪头；若存在非空 `cookie` / `Cookie`，返回 `Some(cookie_str)`。
pub(crate) fn merge_cdp_extra_headers(base_headers: &mut Value, extra_headers: &Value) -> Option<String> {
    let extra_obj = extra_headers.as_object()?;
    if !base_headers.is_object() {
        *base_headers = Value::Object(Map::new());
    }
    let base_obj = base_headers.as_object_mut()?;
    let mut cookie_out: Option<String> = None;

    for (k, v) in extra_obj {
        if k.starts_with(':') {
            continue;
        }
        let stale_keys: Vec<String> = base_obj
            .keys()
            .filter(|existing| existing.eq_ignore_ascii_case(k))
            .cloned()
            .collect();
        for old_k in stale_keys {
            base_obj.remove(&old_k);
        }
        base_obj.insert(k.clone(), v.clone());
        if k.eq_ignore_ascii_case("cookie") {
            if let Some(s) = v.as_str() {
                if !s.trim().is_empty() {
                    cookie_out = Some(s.to_string());
                }
            }
        }
    }
    cookie_out
}

const EXPIRED_LOGIN_MSG: &str = "NEED_LOGIN: 浏览器登录态已过期，请点击「登录 / 切换账号」重新登录";

pub fn is_google_login_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if !lower.contains("accounts.google.com/") {
        return false;
    }
    lower.contains("/v3/signin")
        || lower.contains("/signin")
        || lower.contains("/servicelogin")
        || lower.contains("/interactivelogin")
        || lower.contains("/accountchooser")
        || lower.contains("/addsession")
}

fn update_auth_timer(
    auth_seen_since: &mut Option<Instant>,
    url: &str,
    err_msg: &str,
    channel: &str,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    if is_google_login_url(url) {
        logs.push(format!(
            "[{channel}] NEED_LOGIN immediate url={}",
            sanitize_url_for_log(url)
        ));
        return Err(EXPIRED_LOGIN_MSG.to_string());
    }
    if url.contains("accounts.google.com") {
        let since = auth_seen_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= Duration::from_secs(5) {
            logs.push(format!(
                "[{channel}] NEED_LOGIN url={} auth_stay={:.1}s",
                sanitize_url_for_log(url),
                since.elapsed().as_secs_f64()
            ));
            return Err(err_msg.to_string());
        }
    } else {
        *auth_seen_since = None;
    }
    Ok(())
}

async fn calibrate_gemini_on_cdp(
    cdp: &mut MiniCdpClient,
    data_dir: &Path,
    logs: &mut Vec<String>,
) -> Result<GeminiExtract, String> {
    let t0 = Instant::now();
    cdp.events.clear();
    let _ = cdp
        .call("Network.enable", json!({}), Duration::from_secs(3))
        .await;
    let _ = cdp
        .call(
            "Network.setBlockedURLs",
            json!({
                "urls": ["*.png", "*.jpg", "*.jpeg", "*.webp", "*.gif", "*.mp4", "*.woff2", "*.woff"]
            }),
            Duration::from_secs(3),
        )
        .await;
    let _ = cdp
        .call(
            "Page.navigate",
            json!({ "url": GEMINI_URL }),
            Duration::from_secs(5),
        )
        .await;

    // 等待页面加载完成，宽容 Google 静默 SSO 跳转（连续停留 accounts.google.com 超过 5 秒才判未登录）
    let wait_start = Instant::now();
    let mut auth_seen_since: Option<Instant> = None;
    let mut last_url = String::new();
    loop {
        if let Ok(chk) = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": READY_CHECK_JS, "returnByValue": true }),
                Duration::from_secs(4),
            )
            .await
        {
            if let Some(info) = chk
                .get("result")
                .and_then(|r| r.get("result"))
                .and_then(|r| r.get("value"))
            {
                let url = info.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let ready = info.get("ready").and_then(|v| v.as_str()).unwrap_or("");
                let len = info.get("len").and_then(|v| v.as_u64()).unwrap_or(0);
                if !url.is_empty() {
                    last_url = url.to_string();
                }
                update_auth_timer(
                    &mut auth_seen_since,
                    url,
                    "NEED_LOGIN: Gemini 未登录，请先登录账号",
                    "gemini",
                    logs,
                )?;
                if auth_seen_since.is_none()
                    && url.contains("gemini.google.com")
                    && ready == "complete"
                    && len > 20
                {
                    break;
                }
            }
        }
        if wait_start.elapsed() >= Duration::from_secs(12) && auth_seen_since.is_none() {
            break;
        }
        if wait_start.elapsed() >= Duration::from_secs(17) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(180)).await;
    }

    // 刮取 DOM 用量数值
    let mut dom_val: Option<Value> = None;
    for _ in 0..3 {
        if let Ok(res) = cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": SCRAPE_JS,
                    "awaitPromise": true,
                    "returnByValue": true
                }),
                Duration::from_secs(26),
            )
            .await
        {
            if let Some(v) = res
                .get("result")
                .and_then(|r| r.get("result"))
                .and_then(|r| r.get("value"))
            {
                if v.is_object() {
                    dom_val = Some(v.clone());
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    let Some(dom) = dom_val else {
        logs.push(format!(
            "[gemini] url={} dom_scrape=failed",
            sanitize_url_for_log(&last_url)
        ));
        return Err("Gemini 页面抓取失败，请重试".to_string());
    };
    if !dom.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        let err = dom
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("Gemini 读取失败")
            .to_string();
        logs.push(format!(
            "[gemini] url={} dom_err={}",
            sanitize_url_for_log(&last_url),
            if err.contains("未登录") {
                "NEED_LOGIN"
            } else {
                "scrape_error"
            }
        ));
        if err.contains("未登录") {
            return Err(format!("NEED_LOGIN: {err}"));
        }
        return Err(err);
    }

    let mut cur_pct = dom.get("currentPct").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let mut wk_pct = dom.get("weeklyPct").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let mut cur_rst = dom
        .get("currentReset")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut wk_rst = dom
        .get("weeklyReset")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut cur_ts = parse_reset_datetime(&cur_rst);
    let mut wk_ts = parse_reset_datetime(&wk_rst);
    let mut cur_rem = String::new();
    let mut wk_rem = String::new();
    let plan = dom.get("plan").and_then(Value::as_str).unwrap_or_default().to_owned();
    let gemini_models = dom
        .get("geminiModels")
        .filter(|v| v.is_object())
        .cloned();

    // 从 CDP 网络事件反向匹配生成 v3 防乱序指纹
    let skip_kw = [
        "play.google.com/log",
        "gen_204",
        "cspreport",
        "ogads-pa",
        "jserror",
        "client_204",
    ];
    let mut req_map: HashMap<String, Value> = HashMap::new();
    let mut finished_ids: Vec<String> = Vec::new();
    for ev in &cdp.events {
        let m = ev.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let Some(p) = ev.get("params") else {
            continue;
        };
        let Some(rid) = p.get("requestId").and_then(|v| v.as_str()) else {
            continue;
        };
        if m == "Network.requestWillBeSent" {
            let Some(req) = p.get("request") else {
                continue;
            };
            let url = req.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let rtype = p
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !(url.contains("google.com") || url.contains("googleapis.com")) {
                continue;
            }
            if skip_kw.iter().any(|k| url.contains(k)) {
                continue;
            }
            if matches!(rtype.as_str(), "xhr" | "fetch" | "other") || url.contains("batchexecute") {
                req_map.insert(
                    rid.to_string(),
                    json!({
                        "url": url,
                        "method": req.get("method").and_then(|v| v.as_str()).unwrap_or("POST"),
                        "headers": req.get("headers").cloned().unwrap_or_else(|| json!({})),
                        "post_data": req.get("postData").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
        } else if m == "Network.loadingFinished" && req_map.contains_key(rid) {
            finished_ids.push(rid.to_string());
        }
    }

    let cand_count = finished_ids.len();
    let mut best_match: Option<(f64, String, Value, GeminiExtract)> = None;
    for rid in finished_ids.iter().rev() {
        let Ok(body_res) = cdp
            .call(
                "Network.getResponseBody",
                json!({ "requestId": rid }),
                Duration::from_secs(3),
            )
            .await
        else {
            continue;
        };
        let body = extract_cdp_body(&body_res);
        if body.is_empty() || body.len() > 2_000_000 {
            continue;
        }
        if let Some((score, fp)) = fingerprint_api_response(
            &body,
            dom.get("currentPct").and_then(|v| v.as_f64()),
            dom.get("weeklyPct").and_then(|v| v.as_f64()),
            &cur_rst,
            &wk_rst,
        ) {
            if let Some(verify) = extract_with_fingerprint(&body, &fp) {
                if (verify.current_pct - cur_pct).abs() <= 0.6
                    && (verify.weekly_pct - wk_pct).abs() <= 0.6
                {
                    if best_match.as_ref().map(|b| score < b.0).unwrap_or(true) {
                        best_match = Some((score, rid.clone(), fp, verify));
                    }
                }
            }
        }
    }

    let fp_hit = best_match.is_some();
    let mut cur_raw_pct = cur_pct;
    let mut wk_raw_pct = wk_pct;
    let mut cur_exh = cur_pct >= 100.0;
    let mut wk_exh = wk_pct >= 100.0;
    if let Some((_, rid, fp, verify)) = best_match {
        cur_pct = verify.current_pct;
        cur_raw_pct = verify.current_raw_pct;
        wk_pct = verify.weekly_pct;
        wk_raw_pct = verify.weekly_raw_pct;
        cur_exh = verify.current_exhausted;
        wk_exh = verify.weekly_exhausted;
        if !verify.current_reset.is_empty() {
            cur_rst = verify.current_reset;
        }
        if !verify.weekly_reset.is_empty() {
            wk_rst = verify.weekly_reset;
        }
        if verify.current_reset_ts.is_some() {
            cur_ts = verify.current_reset_ts;
        }
        if verify.weekly_reset_ts.is_some() {
            wk_ts = verify.weekly_reset_ts;
        }
        cur_rem = verify.current_remaining;
        wk_rem = verify.weekly_remaining;

        if let Some(mut sess) = req_map.get(&rid).cloned() {
            let sess_url = sess
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or(GEMINI_URL);
            let cookie_origin = origin_from_url(sess_url);
            let cookies =
                get_cookies_map(cdp, &["https://gemini.google.com", &cookie_origin]).await;
            if let Some(obj) = sess.as_object_mut() {
                obj.insert("cookies".to_string(), Value::Object(cookies));
                obj.insert("fingerprint".to_string(), fp);
                obj.insert("plan".to_string(), Value::String(plan.clone()));
                obj.insert("captured_at".to_string(), Value::from(now_unix_secs()));
            }
            let _ = atomic_write_json(&data_dir.join("api_session.json"), &sess);
        }
    }

    let elapsed = (t0.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    logs.push(format!(
        "[gemini] url={} dom_cur={:.1}% dom_wk={:.1}% candidates={} fp_hit={} elapsed={:.2}s",
        sanitize_url_for_log(&last_url),
        dom.get("currentPct").and_then(|v| v.as_f64()).unwrap_or(-1.0),
        dom.get("weeklyPct").and_then(|v| v.as_f64()).unwrap_or(-1.0),
        cand_count,
        fp_hit,
        elapsed
    ));
    Ok(GeminiExtract {
        current_pct: cur_pct,
        current_raw_pct: cur_raw_pct,
        current_exhausted: cur_exh,
        current_reset: cur_rst,
        current_reset_ts: cur_ts,
        current_remaining: cur_rem,
        weekly_pct: wk_pct,
        weekly_raw_pct: wk_raw_pct,
        weekly_exhausted: wk_exh,
        weekly_reset: wk_rst,
        weekly_reset_ts: wk_ts,
        weekly_remaining: wk_rem,
        elapsed,
        plan: Some(plan),
        gemini_models,
    })
}

async fn eval_agy_nav_models(cdp: &mut MiniCdpClient) -> (String, String) {
    let nav_res = cdp
        .call(
            "Runtime.evaluate",
            json!({
                "expression": AGY_NAV_MODELS_JS,
                "awaitPromise": true,
                "returnByValue": true
            }),
            Duration::from_secs(16),
        )
        .await;
    nav_res
        .ok()
        .and_then(|v| v.get("result")?.get("result")?.get("value").cloned())
        .map(|v| {
            let s = v
                .get("sHit")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let m = v
                .get("mHit")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            (s, m)
        })
        .unwrap_or_default()
}

fn has_agy_quota_summary_finished(cdp: &MiniCdpClient) -> bool {
    let q_rids: HashSet<&str> = cdp
        .events
        .iter()
        .filter(|ev| ev.get("method").and_then(|v| v.as_str()) == Some("Network.requestWillBeSent"))
        .filter_map(|ev| {
            let p = ev.get("params")?;
            let u = p.get("request")?.get("url")?.as_str()?;
            if u.contains("GetUserQuotaSummary") {
                p.get("requestId")?.as_str()
            } else {
                None
            }
        })
        .collect();
    cdp.events.iter().any(|ev| {
        ev.get("method").and_then(|v| v.as_str()) == Some("Network.loadingFinished")
            && ev
                .get("params")
                .and_then(|p| p.get("requestId"))
                .and_then(|v| v.as_str())
                .map(|rid| q_rids.contains(rid))
                .unwrap_or(false)
    })
}

async fn poll_agy_quota_summary(cdp: &mut MiniCdpClient, rounds: usize) -> bool {
    if has_agy_quota_summary_finished(cdp) {
        return true;
    }
    for _ in 0..rounds {
        tokio::time::sleep(Duration::from_millis(350)).await;
        let _ = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": "1", "returnByValue": true }),
                Duration::from_secs(3),
            )
            .await;
        if has_agy_quota_summary_finished(cdp) {
            return true;
        }
    }
    false
}

async fn is_agy_on_login_page(cdp: &mut MiniCdpClient) -> bool {
    let Ok(chk) = cdp
        .call(
            "Runtime.evaluate",
            json!({ "expression": READY_CHECK_JS, "returnByValue": true }),
            Duration::from_secs(2),
        )
        .await
    else {
        return false;
    };
    let url = chk
        .get("result")
        .and_then(|r| r.get("result"))
        .and_then(|r| r.get("value"))
        .and_then(|v| v.get("url"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    is_google_login_url(url)
}

async fn calibrate_agy_on_cdp(
    cdp: &mut MiniCdpClient,
    data_dir: &Path,
    logs: &mut Vec<String>,
) -> Result<AgyCache, String> {
    let t0 = Instant::now();
    cdp.events.clear();
    let _ = cdp
        .call("Network.enable", json!({}), Duration::from_secs(3))
        .await;
    let _ = cdp
        .call(
            "Network.setBlockedURLs",
            json!({ "urls": [] }),
            Duration::from_secs(3),
        )
        .await;
    let _ = cdp
        .call(
            "Page.navigate",
            json!({ "url": AGY_URL }),
            Duration::from_secs(5),
        )
        .await;

    let wait_start = Instant::now();
    let mut auth_seen_since: Option<Instant> = None;
    let mut last_url = String::new();
    loop {
        tokio::time::sleep(Duration::from_millis(350)).await;
        if let Ok(chk) = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": READY_CHECK_JS, "returnByValue": true }),
                Duration::from_secs(3),
            )
            .await
        {
            if let Some(info) = chk
                .get("result")
                .and_then(|r| r.get("result"))
                .and_then(|r| r.get("value"))
            {
                let url = info.get("url").and_then(|v| v.as_str()).unwrap_or("");
                let len = info.get("len").and_then(|v| v.as_u64()).unwrap_or(0);
                if !url.is_empty() {
                    last_url = url.to_string();
                }
                update_auth_timer(
                    &mut auth_seen_since,
                    url,
                    "NEED_LOGIN: Antigravity 未登录",
                    "agy",
                    logs,
                )?;
                if auth_seen_since.is_none() && url.contains("antigravity.google.com") && len > 80 {
                    break;
                }
            }
        }
        if wait_start.elapsed() >= Duration::from_secs(12) && auth_seen_since.is_none() {
            break;
        }
        if wait_start.elapsed() >= Duration::from_secs(17) {
            break;
        }
    }

    let (mut s_hit, mut m_hit) = eval_agy_nav_models(cdp).await;
    let brief_rounds = if m_hit.is_empty() { 6 } else { 12 };
    if !poll_agy_quota_summary(cdp, brief_rounds).await {
        if is_agy_on_login_page(cdp).await {
            logs.push("[agy] NEED_LOGIN after_nav_models".to_string());
            return Err(EXPIRED_LOGIN_MSG.to_string());
        }
        let s_dbg = if s_hit.is_empty() { "none" } else { s_hit.as_str() };
        let m_dbg = if m_hit.is_empty() { "none" } else { m_hit.as_str() };
        logs.push(format!(
            "[agy] retry_nav_models=1 prev_sHit={s_dbg} prev_mHit={m_dbg}"
        ));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (s_retry, m_retry) = eval_agy_nav_models(cdp).await;
        if !s_retry.is_empty() {
            s_hit = s_retry;
        }
        if !m_retry.is_empty() {
            m_hit = m_retry;
        }
        let _ = poll_agy_quota_summary(cdp, 24).await;
    }

    let mut req_map: HashMap<String, Value> = HashMap::new();
    let mut finished: Vec<String> = Vec::new();
    for ev in &cdp.events {
        let m = ev.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let Some(p) = ev.get("params") else {
            continue;
        };
        let Some(rid) = p.get("requestId").and_then(|v| v.as_str()) else {
            continue;
        };
        if m == "Network.requestWillBeSent" {
            let Some(req) = p.get("request") else {
                continue;
            };
            let u = req.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if u.contains("GetUserQuotaSummary")
                || u.contains("ListAvailableModels")
                || u.contains("GetUserProfile")
            {
                req_map.insert(
                    rid.to_string(),
                    json!({
                        "url": u,
                        "method": req.get("method").and_then(|v| v.as_str()).unwrap_or("POST"),
                        "headers": req.get("headers").cloned().unwrap_or_else(|| json!({})),
                        "post_data": req.get("postData").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
        } else if m == "Network.loadingFinished" && req_map.contains_key(rid) {
            finished.push(rid.to_string());
        }
    }

    let mut quota_body = String::new();
    let mut models_body = String::new();
    let mut profile_body = String::new();
    let mut quota_req: Option<Value> = None;
    let mut models_req: Option<Value> = None;
    let mut profile_req: Option<Value> = None;

    for rid in finished.iter().rev() {
        let u = req_map[rid]
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let Ok(br) = cdp
            .call(
                "Network.getResponseBody",
                json!({ "requestId": rid }),
                Duration::from_secs(3),
            )
            .await
        else {
            continue;
        };
        let body = extract_cdp_body(&br);
        if body.is_empty() {
            continue;
        }
        if u.contains("GetUserQuotaSummary") && quota_body.is_empty() {
            quota_body = body;
            quota_req = Some(req_map[rid].clone());
        } else if u.contains("ListAvailableModels") && models_body.is_empty() {
            models_body = body;
            models_req = Some(req_map[rid].clone());
        } else if u.contains("GetUserProfile") && profile_body.is_empty() {
            profile_body = body;
            profile_req = Some(req_map[rid].clone());
        }
    }

    let cap_count = finished.len();
    let Some(mut parsed) = parse_agy_quota_summary(&quota_body) else {
        let s_dbg = if s_hit.is_empty() { "none" } else { s_hit.as_str() };
        let m_dbg = if m_hit.is_empty() { "none" } else { m_hit.as_str() };
        logs.push(format!(
            "[agy] url={} captured={} sHit={} mHit={} parsed=false elapsed={:.2}s",
            sanitize_url_for_log(&last_url),
            cap_count,
            s_dbg,
            m_dbg,
            t0.elapsed().as_secs_f64()
        ));
        return Err(format!(
            "Antigravity 未获取到 GetUserQuotaSummary (sHit={s_dbg}, mHit={m_dbg})"
        ));
    };

    let (gem_models, cg_models) = parse_agy_available_models(&models_body);
    let plan = parse_agy_profile(&profile_body);

    if let Some(q_req) = quota_req {
        let cookies = get_cookies_map(
            cdp,
            &[
                "https://antigravity.google.com",
                "https://aicode.clients6.google.com",
            ],
        )
        .await;
        let sess = json!({
            "quota_req": q_req,
            "models_req": models_req.unwrap_or(Value::Null),
            "profile_req": profile_req.unwrap_or(Value::Null),
            "cookies": cookies,
            "plan": plan,
            "captured_at": now_unix_secs(),
        });
        let _ = atomic_write_json(&data_dir.join("agy_session.json"), &sess);
    }

    let elapsed = (t0.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    logs.push(format!(
        "[agy] url={} captured={} parsed=true elapsed={:.2}s",
        sanitize_url_for_log(&last_url),
        cap_count,
        elapsed
    ));
    if let Some(diag) = format_agy_diag_line(&quota_body) {
        logs.push(diag);
    }
    parsed.elapsed = elapsed;
    parsed.mode = "cdp+api".to_string();
    parsed.updated_at = now_unix_secs();
    parsed.plan = plan;
    parsed.gem_models = gem_models;
    parsed.cg_models = cg_models;
    Ok(parsed)
}

async fn calibrate_studio_on_cdp(
    cdp: &mut MiniCdpClient,
    data_dir: &Path,
    logs: &mut Vec<String>,
) -> Result<StudioCache, String> {
    let t0 = Instant::now();
    cdp.events.clear();
    let _ = cdp
        .call("Network.enable", json!({}), Duration::from_secs(3))
        .await;
    let _ = cdp
        .call(
            "Network.setBlockedURLs",
            json!({ "urls": [] }),
            Duration::from_secs(3),
        )
        .await;
    let _ = cdp
        .call(
            "Page.navigate",
            json!({ "url": STUDIO_URL }),
            Duration::from_secs(5),
        )
        .await;

    let wait_start = Instant::now();
    let mut auth_seen_since: Option<Instant> = None;
    let mut last_url = String::new();
    loop {
        tokio::time::sleep(Duration::from_millis(450)).await;
        if let Ok(chk) = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": READY_CHECK_JS, "returnByValue": true }),
                Duration::from_secs(2),
            )
            .await
        {
            let url = chk
                .get("result")
                .and_then(|r| r.get("result"))
                .and_then(|r| r.get("value"))
                .and_then(|v| v.get("url"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !url.is_empty() {
                last_url = url.to_string();
            }
            update_auth_timer(
                &mut auth_seen_since,
                url,
                "NEED_LOGIN: AI Studio 未登录",
                "studio",
                logs,
            )?;
        }

        let rate_rids: HashSet<&str> = cdp
            .events
            .iter()
            .filter(|ev| ev.get("method").and_then(|v| v.as_str()) == Some("Network.requestWillBeSent"))
            .filter_map(|ev| {
                let p = ev.get("params")?;
                let u = p.get("request")?.get("url")?.as_str()?;
                if u.contains("ListModelRateLimits") {
                    p.get("requestId")?.as_str()
                } else {
                    None
                }
            })
            .collect();
        let has_fin = !rate_rids.is_empty()
            && auth_seen_since.is_none()
            && (wait_start.elapsed() >= Duration::from_secs(4)
                || cdp.events.iter().any(|ev| {
                    ev.get("method").and_then(|v| v.as_str()) == Some("Network.loadingFinished")
                        && ev
                            .get("params")
                            .and_then(|p| p.get("requestId"))
                            .and_then(|v| v.as_str())
                            .map(|rid| rate_rids.contains(rid))
                            .unwrap_or(false)
                }));
        if has_fin {
            break;
        }
        if wait_start.elapsed() >= Duration::from_secs(12) && auth_seen_since.is_none() {
            break;
        }
        if wait_start.elapsed() >= Duration::from_secs(17) {
            break;
        }
    }

    let mut peaks: Vec<Value> = Vec::new();
    let mut ready_empty_rounds = 0u32;
    let mut prev_sig = String::new();
    let mut stable_rounds = 0u32;

    for _ in 0..12 {
        tokio::time::sleep(Duration::from_millis(450)).await;
        if let Ok(pk_res) = cdp
            .call(
                "Runtime.evaluate",
                json!({ "expression": STUDIO_SCRAPE_PEAKS_JS, "returnByValue": true }),
                Duration::from_secs(4),
            )
            .await
        {
            if let Some(v) = pk_res
                .get("result")
                .and_then(|r| r.get("result"))
                .and_then(|r| r.get("value"))
            {
                if v.is_object() {
                    let cur_peaks = v
                        .get("peaks")
                        .and_then(|p| p.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let is_ready = v.get("ready").and_then(|r| r.as_bool()).unwrap_or(false);
                    if !cur_peaks.is_empty() {
                        peaks = cur_peaks.clone();
                        ready_empty_rounds = 0;
                        let all_three = cur_peaks.iter().all(|x| {
                            x.get("rpdRaw").and_then(|s| s.as_str()).map(|s| !s.is_empty()).unwrap_or(false)
                                && x.get("rpmRaw").and_then(|s| s.as_str()).map(|s| !s.is_empty()).unwrap_or(false)
                                && x.get("tpmRaw").and_then(|s| s.as_str()).map(|s| !s.is_empty()).unwrap_or(false)
                        });
                        let sig = serde_json::to_string(&cur_peaks).unwrap_or_default();
                        if sig == prev_sig {
                            stable_rounds += 1;
                        } else {
                            prev_sig = sig;
                            stable_rounds = 0;
                        }
                        if all_three || stable_rounds >= 2 {
                            break;
                        }
                    } else if is_ready {
                        ready_empty_rounds += 1;
                        if ready_empty_rounds >= 3 {
                            break;
                        }
                    }
                } else if let Some(arr) = v.as_array() {
                    if !arr.is_empty() {
                        peaks = arr.clone();
                        break;
                    }
                }
            }
        }
    }

    let mut req_map: HashMap<String, Value> = HashMap::new();
    let mut finished: Vec<String> = Vec::new();
    for ev in &cdp.events {
        let m = ev.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let Some(p) = ev.get("params") else {
            continue;
        };
        let Some(rid) = p.get("requestId").and_then(|v| v.as_str()) else {
            continue;
        };
        if m == "Network.requestWillBeSent" {
            let Some(req) = p.get("request") else {
                continue;
            };
            let u = req.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if u.contains("ListModelRateLimits") || u.contains("GetAiStudioBenefitTier") {
                req_map.insert(
                    rid.to_string(),
                    json!({
                        "url": u,
                        "method": req.get("method").and_then(|v| v.as_str()).unwrap_or("POST"),
                        "headers": req.get("headers").cloned().unwrap_or_else(|| json!({})),
                        "post_data": req.get("postData").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
        } else if m == "Network.loadingFinished" && req_map.contains_key(rid) {
            finished.push(rid.to_string());
        }
    }

    let mut rate_body = String::new();
    let mut tier_body = String::new();
    let mut rate_req: Option<Value> = None;
    let mut tier_req: Option<Value> = None;

    for rid in finished.iter().rev() {
        let u = req_map[rid]
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let Ok(br) = cdp
            .call(
                "Network.getResponseBody",
                json!({ "requestId": rid }),
                Duration::from_secs(3),
            )
            .await
        else {
            continue;
        };
        let body = extract_cdp_body(&br);
        if body.is_empty() {
            continue;
        }
        if u.contains("ListModelRateLimits") && rate_body.is_empty() {
            rate_body = body;
            rate_req = Some(req_map[rid].clone());
        } else if u.contains("GetAiStudioBenefitTier") && tier_body.is_empty() {
            tier_body = body;
            tier_req = Some(req_map[rid].clone());
        }
    }

    let cap_count = finished.len();
    let Some(mut parsed) = parse_studio_rate_limits(&rate_body, &tier_body, Some(&peaks)) else {
        logs.push(format!(
            "[studio] url={} captured={} peaks={} parsed=false elapsed={:.2}s",
            sanitize_url_for_log(&last_url),
            cap_count,
            peaks.len(),
            t0.elapsed().as_secs_f64()
        ));
        return Err("AI Studio 未获取到 ListModelRateLimits".to_string());
    };

    if let Some(r_req) = rate_req {
        let cookies = get_cookies_map(
            cdp,
            &[
                "https://aistudio.google.com",
                "https://alkalimakersuite-pa.clients6.google.com",
            ],
        )
        .await;
        let now_ts = now_unix_secs();
        let sess = json!({
            "rate_req": r_req,
            "tier_req": tier_req.unwrap_or(Value::Null),
            "cookies": cookies,
            "last_peaks": peaks,
            "captured_at": now_ts,
            "peaks_updated_at": now_ts,
        });
        let _ = atomic_write_json(&data_dir.join("aistudio_session.json"), &sess);
    }

    let elapsed = (t0.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    logs.push(format!(
        "[studio] url={} captured={} peaks={} parsed=true elapsed={:.2}s",
        sanitize_url_for_log(&last_url),
        cap_count,
        peaks.len(),
        elapsed
    ));
    parsed.elapsed = elapsed;
    parsed.mode = "cdp+api".to_string();
    parsed.updated_at = now_unix_secs();
    Ok(parsed)
}

fn is_need_login_err<T>(res: &Option<Result<T, String>>) -> Option<String> {
    match res {
        Some(Err(e)) if e.starts_with("NEED_LOGIN") => Some(e.clone()),
        _ => None,
    }
}

async fn run_batch_on_cdp<F>(
    cdp: &mut MiniCdpClient,
    data_dir: &Path,
    want_gem: bool,
    want_agy: bool,
    want_studio: bool,
    logs: &mut Vec<String>,
    on_progress: &F,
) -> CdpBatchResult
where
    F: Fn(&'static str, &str) + Sync,
{
    let gemini = if want_gem {
        on_progress("gem", "校准网页");
        let result = calibrate_gemini_on_cdp(cdp, data_dir, logs).await;
        on_progress("gem", "等待本批完成");
        Some(result)
    } else {
        None
    };
    let mut short_circuit_err = is_need_login_err(&gemini);

    let agy = if want_agy {
        if let Some(err) = &short_circuit_err {
            on_progress("agy", "登录失效，跳过校准");
            logs.push("[agy] short_circuit=NEED_LOGIN".to_string());
            Some(Err(err.clone()))
        } else {
            on_progress("agy", "校准网页");
            let res = Some(calibrate_agy_on_cdp(cdp, data_dir, logs).await);
            on_progress("agy", "等待本批完成");
            if short_circuit_err.is_none() {
                short_circuit_err = is_need_login_err(&res);
            }
            res
        }
    } else {
        None
    };

    let studio = if want_studio {
        if let Some(err) = &short_circuit_err {
            on_progress("studio", "登录失效，跳过校准");
            logs.push("[studio] short_circuit=NEED_LOGIN".to_string());
            Some(Err(err.clone()))
        } else {
            on_progress("studio", "校准网页");
            let result = calibrate_studio_on_cdp(cdp, data_dir, logs).await;
            on_progress("studio", "等待本批完成");
            Some(result)
        }
    } else {
        None
    };

    CdpBatchResult {
        gemini,
        agy,
        studio,
    }
}

fn batch_error_result(
    want_gem: bool,
    want_agy: bool,
    want_studio: bool,
    err: &str,
) -> CdpBatchResult {
    CdpBatchResult {
        gemini: if want_gem {
            Some(Err(err.to_string()))
        } else {
            None
        },
        agy: if want_agy {
            Some(Err(err.to_string()))
        } else {
            None
        },
        studio: if want_studio {
            Some(Err(err.to_string()))
        } else {
            None
        },
    }
}

pub async fn calibrate_batch_cdp_with_progress<F>(
    data_dir: &Path,
    want_gem: bool,
    want_agy: bool,
    want_studio: bool,
    on_progress: &F,
) -> CdpBatchResult
where
    F: Fn(&'static str, &str) + Sync,
{
    let mut logs = vec![format!(
        "[batch] mode=headless want_gem={want_gem} want_agy={want_agy} want_studio={want_studio}"
    )];
    if !want_gem && !want_agy && !want_studio {
        write_cdp_last_log(data_dir, &logs);
        return CdpBatchResult {
            gemini: None,
            agy: None,
            studio: None,
        };
    }

    for (id, selected) in [("gem", want_gem), ("agy", want_agy), ("studio", want_studio)] {
        if selected { on_progress(id, "启动校准浏览器"); }
    }
    cleanup_orphan_headless(data_dir);
    tokio::time::sleep(Duration::from_millis(150)).await;

    let Some(browser_exe) = find_browser_exe() else {
        let msg = "未检测到 Edge 或 Chrome 浏览器";
        logs.push(format!("[batch] error={msg}"));
        write_cdp_last_log(data_dir, &logs);
        return batch_error_result(want_gem, want_agy, want_studio, msg);
    };

    let profile_dir = data_dir.join("browser_profile");
    let (mut guard, port) = match start_headless_browser(&browser_exe, &profile_dir, "about:blank") {
        Ok(v) => v,
        Err(e) => {
            logs.push(format!("[batch] start_headless_failed={e}"));
            write_cdp_last_log(data_dir, &logs);
            return batch_error_result(want_gem, want_agy, want_studio, &e);
        }
    };

    let ws_url = match wait_for_page_ws(port, &mut guard, &[], Duration::from_secs(10)).await {
        Ok(ws) => ws,
        Err(e) => {
            guard.shutdown();
            let d = data_dir.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || prune_browser_profile(&d)).await;
            logs.push(format!("[batch] wait_for_page_ws_failed={e}"));
            write_cdp_last_log(data_dir, &logs);
            return batch_error_result(want_gem, want_agy, want_studio, &e);
        }
    };

    let mut cdp = match MiniCdpClient::connect(&ws_url).await {
        Ok(c) => c,
        Err(e) => {
            guard.shutdown();
            let d = data_dir.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || prune_browser_profile(&d)).await;
            logs.push(format!("[batch] cdp_connect_failed={e}"));
            write_cdp_last_log(data_dir, &logs);
            return batch_error_result(want_gem, want_agy, want_studio, &e);
        }
    };

    for (id, selected) in [("gem", want_gem), ("agy", want_agy), ("studio", want_studio)] {
        if selected { on_progress(id, "等待网页校准"); }
    }
    let result = run_batch_on_cdp(
        &mut cdp,
        data_dir,
        want_gem,
        want_agy,
        want_studio,
        &mut logs,
        on_progress,
    )
    .await;
    cdp.close().await;
    guard.shutdown();
    let d = data_dir.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || prune_browser_profile(&d)).await;
    write_cdp_last_log(data_dir, &logs);
    result
}

#[allow(dead_code)]
pub async fn calibrate_on_existing_port(
    port: u16,
    data_dir: &Path,
    want_gem: bool,
    want_agy: bool,
    want_studio: bool,
) -> Result<CdpBatchResult, String> {
    let mut logs = vec![format!(
        "[batch] mode=existing_port port={port} want_gem={want_gem} want_agy={want_agy} want_studio={want_studio}"
    )];
    if !want_gem && !want_agy && !want_studio {
        write_cdp_last_log(data_dir, &logs);
        return Ok(CdpBatchResult {
            gemini: None,
            agy: None,
            studio: None,
        });
    }

    let ws_url = find_page_ws_on_port(
        port,
        &[
            "gemini.google.com",
            "antigravity.google.com",
            "aistudio.google.com",
        ],
    )
    .await
    .map_err(|e| {
        logs.push(format!("[batch] find_page_ws_failed={e}"));
        write_cdp_last_log(data_dir, &logs);
        e
    })?;

    let mut cdp = MiniCdpClient::connect(&ws_url).await.map_err(|e| {
        logs.push(format!("[batch] cdp_connect_failed={e}"));
        write_cdp_last_log(data_dir, &logs);
        e
    })?;

    let result = run_batch_on_cdp(
        &mut cdp,
        data_dir,
        want_gem,
        want_agy,
        want_studio,
        &mut logs,
        &|_, _| {},
    )
    .await;
    cdp.close().await;
    write_cdp_last_log(data_dir, &logs);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{fingerprint_api_response, is_google_login_url, now_unix_secs};
    use serde_json::json;

    #[test]
    fn fingerprint_rejects_low_usage_static_config() {
        // 低用量 4% / 7%：静态配置 JSON 恰好含 4 和 7 常量，旧逻辑会被 ±0.6 容差误命中
        let body = r#"{"config":{"min":4,"max":7,"enabled":true}}"#;
        let fp = fingerprint_api_response(body, Some(4.0), Some(7.0), "", "");
        assert!(fp.is_none());
    }

    #[test]
    fn fingerprint_requires_reset_timestamp_for_sibling_pools() {
        let now_ms = ((now_unix_secs() + 3600.0) as i64) * 1000;
        let wk_ms = ((now_unix_secs() + 86_400.0) as i64) * 1000;
        let body = json!({
            "quota": {
                "pools": [
                    { "pct": 4, "remainingCredits": "100", "resetAt": now_ms },
                    { "pct": 7, "remainingCredits": "200", "resetAt": wk_ms }
                ]
            }
        })
        .to_string();
        let (_, fp) = fingerprint_api_response(&body, Some(4.0), Some(7.0), "", "")
            .expect("带未来重置时间戳的真实额度结构应命中");
        assert_eq!(fp.get("version").and_then(|v| v.as_i64()), Some(3));
        assert!(fp
            .get("ts_rel_path")
            .and_then(|v| v.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false));
    }

    #[test]
    fn test_is_google_login_url() {
        assert!(is_google_login_url(
            "https://accounts.google.com/v3/signin/identifier?continue=https%3A%2F%2Fgemini.google.com"
        ));
        assert!(is_google_login_url(
            "https://accounts.google.com/ServiceLogin?hl=zh-CN&continue=https://aistudio.google.com"
        ));
        assert!(is_google_login_url(
            "https://accounts.google.com/InteractiveLogin?ifkv=123"
        ));
        assert!(is_google_login_url(
            "https://accounts.google.com/AccountChooser?continue=https://antigravity.google.com"
        ));
        assert!(is_google_login_url(
            "https://accounts.google.com/signin/v2/identifier"
        ));

        assert!(!is_google_login_url("https://gemini.google.com/app"));
        assert!(!is_google_login_url("https://antigravity.google.com/remote"));
        assert!(!is_google_login_url("https://antigravity.google/"));
        assert!(!is_google_login_url(
            "https://aistudio.google.com/rate-limit?timeRange=last-1-day"
        ));
        assert!(!is_google_login_url(
            "https://accounts.google.com/ListAccounts?json=standard"
        ));
    }
}
