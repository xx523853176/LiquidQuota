// Node VM unit & smoke tests for live reset countdowns and soonest-reset selection.
const { describe, it } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");

function loadCommon() {
  const src = fs.readFileSync(path.join(ROOT, "ui/scripts/common.js"), "utf8");
  const win = {
    addEventListener() {},
    removeEventListener() {},
    matchMedia: () => ({ matches: true, addEventListener() {} }),
  };
  const ctx = {
    window: win,
    document: { documentElement: { style: {} }, body: { classList: { toggle() {}, add() {}, remove() {} } } },
    console,
    Math,
    Number,
    String,
    Array,
    Object,
    Date,
  };
  vm.runInNewContext(src, ctx);
  return win.LQCommon;
}

describe("1. formatResetCountdown（与后端 format_reset_countdown 向下取整对齐）", () => {
  const { formatResetCountdown } = loadCommon();
  const baseNowMs = 1_750_000_000_000;
  const baseNowSec = baseNowMs / 1000;

  it("小于 60 秒及已过期均返回 <1m", () => {
    assert.equal(formatResetCountdown(baseNowSec + 59.9, "2m", baseNowMs), "<1m");
    assert.equal(formatResetCountdown(baseNowSec + 1, "2m", baseNowMs), "<1m");
    assert.equal(formatResetCountdown(baseNowSec, "2m", baseNowMs), "<1m");
    assert.equal(formatResetCountdown(baseNowSec - 30, "2m", baseNowMs), "<1m");
  });

  it("分钟 / 小时 / 天区间严格向下取整并与后端格式一致", () => {
    assert.equal(formatResetCountdown(baseNowSec + 60, "", baseNowMs), "1m");
    assert.equal(formatResetCountdown(baseNowSec + 20 * 60 + 59, "", baseNowMs), "20m");
    assert.equal(formatResetCountdown(baseNowSec + 59 * 60 + 59, "", baseNowMs), "59m");
    assert.equal(formatResetCountdown(baseNowSec + 3600, "", baseNowMs), "1h 00m");
    assert.equal(formatResetCountdown(baseNowSec + (2 * 60 + 27) * 60 + 40, "", baseNowMs), "2h 27m");
    assert.equal(formatResetCountdown(baseNowSec + 24 * 3600 - 1, "", baseNowMs), "23h 59m");
    assert.equal(formatResetCountdown(baseNowSec + 24 * 3600, "", baseNowMs), "1d 0h");
    assert.equal(formatResetCountdown(baseNowSec + 4.5 * 86400, "", baseNowMs), "4d 12h");
  });

  it("时间推进时基于绝对时间戳实时递减，消除刷新间隙滞后", () => {
    const targetTs = baseNowSec + 21 * 60 + 10;
    assert.equal(formatResetCountdown(targetTs, "22m", baseNowMs), "21m");
    assert.equal(formatResetCountdown(targetTs, "22m", baseNowMs + 60_000), "20m");
    assert.equal(formatResetCountdown(targetTs, "22m", baseNowMs + 21 * 60_000), "<1m");
  });

  it("无有效时间戳时安全回退到 fallback 或破折号", () => {
    assert.equal(formatResetCountdown(null, "RPD", baseNowMs), "RPD");
    assert.equal(formatResetCountdown(undefined, "  4h 10m  ", baseNowMs), "4h 10m");
    assert.equal(formatResetCountdown(0, "", baseNowMs), "—");
    assert.equal(formatResetCountdown(NaN, null, baseNowMs), "—");
  });
});

describe("2. pickSoonestResetWindow（任务流向工作池卡片优先显示更早重置）", () => {
  const { pickSoonestResetWindow } = loadCommon();
  const baseNowMs = 1_750_000_000_000;
  const nowSec = baseNowMs / 1000;

  it("7d 比 5h 更早重置时优先展示 7d 实时倒计时", () => {
    const res = pickSoonestResetWindow(
      {
        cur: 68.1,
        curReset: "2h 28m",
        curResetTs: nowSec + (2 * 60 + 27) * 60 + 15,
        wk: 77.6,
        wkReset: "21m",
        wkResetTs: nowSec + 20 * 60 + 15,
      },
      "ag_gem",
      baseNowMs,
    );
    assert.equal(res.kind, "wk");
    assert.equal(res.text, "7d 20m");
  });

  it("5h 更早（或相等）重置时优先展示 5h 实时倒计时", () => {
    const res = pickSoonestResetWindow(
      {
        cur: 40,
        curReset: "1h 15m",
        curResetTs: nowSec + 75 * 60,
        wk: 55,
        wkReset: "3d 2h",
        wkResetTs: nowSec + (3 * 24 + 2) * 3600,
      },
      "ag_cg",
      baseNowMs,
    );
    assert.equal(res.kind, "cur");
    assert.equal(res.text, "5h 1h 15m");
  });

  it("仅其一有效时自动展示有效窗口，完整兼容 Codex 单窗口与本机记录", () => {
    const codexWkOnly = pickSoonestResetWindow(
      { cur: null, curReset: "—", curResetTs: null, wk: 32, wkReset: "4d 1h", wkResetTs: nowSec + 97 * 3600 },
      "codex",
      baseNowMs,
    );
    assert.equal(codexWkOnly.kind, "wk");
    assert.equal(codexWkOnly.text, "7d 4d 1h");

    const codexCurOnly = pickSoonestResetWindow(
      { cur: 25, curReset: "45m", curResetTs: nowSec + 45 * 60, wk: null, wkReset: "—", wkResetTs: null },
      "codex",
      baseNowMs,
    );
    assert.equal(codexCurOnly.kind, "cur");
    assert.equal(codexCurOnly.text, "5h 45m");

    const codexLocal = pickSoonestResetWindow(
      { cur: null, curReset: "—", curResetTs: null, wk: null, wkReset: "—", wkResetTs: null },
      "codex",
      baseNowMs,
    );
    assert.equal(codexLocal.text, "本机记录");

    const expiredWkFallsBackToCur = pickSoonestResetWindow(
      { cur: 50, curReset: "3h 00m", curResetTs: nowSec + 3 * 3600, wk: 90, wkReset: "<1m", wkResetTs: nowSec - 10 },
      "ag_gem",
      baseNowMs,
    );
    assert.equal(expiredWkFallsBackToCur.kind, "cur");
    assert.equal(expiredWkFallsBackToCur.text, "5h 3h 00m");
  });
});

describe("3. 前端接入点与双悬停提示静态冒烟验证", () => {
  it("index.js 使用实时倒计时并挂载定时本地刷新", () => {
    const js = fs.readFileSync(path.join(ROOT, "ui/scripts/index.js"), "utf8");
    assert.match(js, /formatResetCountdown\(s\.cur_reset_ts,\s*s\.cur_reset/);
    assert.match(js, /formatResetCountdown\(s\.wk_reset_ts,\s*s\.wk_reset/);
    assert.match(js, /function refreshMainLiveCountdowns/);
  });

  it("insights/core.js 透传 curResetTs/wkResetTs 并定时刷新带标 DOM", () => {
    const js = fs.readFileSync(path.join(ROOT, "ui/scripts/insights/core.js"), "utf8");
    assert.match(js, /curResetTs,/);
    assert.match(js, /wkResetTs,/);
    assert.match(js, /function refreshInsightsLiveCountdowns/);
  });

  it("tab-sessions.js 使用 pickSoonestResetWindow 且保留 5h / 7d 两个悬停提示", () => {
    const js = fs.readFileSync(path.join(ROOT, "ui/scripts/insights/tab-sessions.js"), "utf8");
    assert.match(js, /pickSoonestResetWindow\(qm,\s*p\.id\)/);
    assert.match(js, /data-live-reset-title="cur"[^>]*title="5h 重置/);
    assert.match(js, /data-live-reset-title="wk"[^>]*title="7d 重置/);
    assert.match(js, /data-live-reset-soonest="1"/);
  });
});
