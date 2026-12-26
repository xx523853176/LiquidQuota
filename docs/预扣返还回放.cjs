// Run from project root after cargo test. Offline, simulated readings only.
// No assertion pins today's estimation error as intended behavior.
const report = require("../tests/rust-forecast.cjs");
// Same 12 calls and final balances. Include an extra high reading one minute
// before settlement in just the last interval or in every interval.
const now = 1800000000, day = 86400, reset = now + day;
for (const pool of ["ag_cg", "codex"]) {
  for (const mode of ['direct', 'temporaryOnce', 'temporaryEveryTime']) {
    const points = [], calls = [];
    const point = (t, pct) => points.push([t,t,[null,{minutes:10080, reset_ts:reset, used_pct:pct}]]);
    for (let i=0; i<12; i++) {
      const t = now - (11-i)*18000;
      const used = 10 + 2*i;
      if (!i) point(t - 300, used);
      calls.push({ts:t-180, model:pool === "codex" ? "gpt-6.3-astra" : "claude-demo", speed:pool === "codex" ? "standard" : null, input:20000, cache:0, output:0});
      if (mode === 'temporaryEveryTime' || (mode === 'temporaryOnce' && i === 11)) point(t - 60, used+3);
      point(t,used+2);
    }
    const samples = {epoch:points[0][0], verified:true, points};
    const request = {webReady:true,current:{ts:now, windows:[null,{label:"7d",minutes:10080,used:34,reset}]}};
    const r=report({pool,samples,request,now,calls});
    const w=r.windows[0];
    console.log(JSON.stringify({pool,mode,used:w.used,rows:w.count,
        dailyPct:w.daily?.perHour*24,personal:w.personal,left:w.remaining,
        fee:r.capacities?.[0].latest.usd,backtest:w.check?.error,reason:w.reason}));
  }
}
