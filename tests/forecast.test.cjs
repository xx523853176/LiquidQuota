const test=require("node:test");
const assert=require("node:assert/strict");
const F=require("./legacy-forecast.cjs");
const now=1800000000;
const day=86400;
const reset=now+3600;
const close=(a,b)=>assert.ok(Math.abs(a-b)<1e-6, String(a)+" != "+b);
const point=(ts,pct,end=reset)=>[ts,ts,[{minutes:300,reset_ts:end,used_pct:pct},null]];
function fixture(pool="codex") {
  const points=[],source=[];
  for(let i=0;i<=12;i++) {
    const ts=now-3600+i*300;
    points.push(point(ts,10+i));
    if(i) source.push({ts:ts-20,model:"demo",speed:"standard",prompt_tokens:8000,cache_hit_tokens:4000,
      completion_tokens:2000,reasoning_tokens:1800,effort:i%2?"high":"low"});
  }
  return {pool,now, samples:{epoch:now-4000,points,verified:true},source,
    current:{ts:now,windows:[{used:22,reset,minutes:300,label:"5h"}]}};
}
test("actual tokens count cache and reasoning once, independent of effort",()=>{
  const r=F.analyze(fixture()),w=r.windows[0];
  assert.equal(r.personal.tokens,120000);
  close(w.personal,1e6);
  close(w.remaining,780000);
  close(w.standard,12400*100/0.18355);
  assert.equal(w.canLock,true);
  assert.equal(w.eta.state,"reset");
  assert.equal(w.check.tested,3);
});
test("old unmatched intervals gate trends without suppressing a well-paired recent estimate",()=>{
  const f=fixture(), past=now-21*day;
  f.samples.epoch=past-4000;
  f.samples.points.unshift(...Array.from({length:9},(_,i)=>point(past-2400+i*300,i,past+3600)));
  const w=F.analyze(f).windows[0];
  assert.equal(w.unmatched,0);
  assert.equal(w.increases,12);
  close(w.remaining,780000);
  assert.equal(F.intervals(f.samples.points,0,F.callsFor(f.pool,f.source),false,now).trendReliable,false);
});
test("5h and weekly fit independently and weekly alone never creates 5h",()=>{
  const f=fixture();
  f.current.windows.push({used:16,reset:now+day,minutes:10080,label:"7d"});
  for(const [,,w] of f.samples.points) w[1]={used_pct:10+(w[0].used_pct-10)/2,minutes:10080,reset_ts:now+day};
  const r=F.analyze(f);
  close(r.windows[1].personal,2e6);
  assert.equal(r.limiting.index,0);
  f.current.windows[0]=null;
  assert.deepEqual(F.analyze(f).windows.map(w=>w.index),[1]);
});
test("freshness messages distinguish old snapshots, cached data and crossed resets",()=>{
  const f=fixture(), reason=()=>F.analyze(f).windows[0].reason;
  f.stale=true;
  assert.match(reason(),/缓存/);
  f.current.windows[0].reset=now-5;
  assert.match(reason(),/重置/);
  f.stale=false;
  f.current.windows[0].reset=reset;
  f.current.ts=now-7201;
  assert.match(reason(),/2 小时/);
});
test("unexpected account, stale readings, missing reset and unmatched devices abstain",()=>{
  for (const opt of [{stale:true},{samples:{...fixture().samples,verified:false}}]) {
    const r=F.analyze({...fixture(),...opt});assert.equal(r.limiting,undefined);
  }
  let f=fixture();f.current.windows[0].reset=null;
  assert.equal(F.analyze(f).windows[0].reason,"周期不明");
  f=fixture();f.source.splice(0,4);
  assert.equal(F.analyze(f).windows[0].unmatched,4);
  assert.equal(F.analyze(f).limiting,undefined);
});
test("a decrease, missing window or reset breaks the interval and pace",()=>{
  const pts=[point(now-600,30),point(now-500,33),point(now-400,24),point(now-300,25,reset+1),
    [now-200,now-200,[null,null]],point(now-100,50)];
  const r=F.intervals(pts,0,[],false,now);
  assert.equal(r.increases,1);
  assert.equal(r.pace.length,0);
});
test("Gemini only uses synced visible text and waits for complete sync",()=>{
  let f=fixture("gem");f.source=f.source.map(t=>({ts:t.ts,model_id:"web",input_tokens:8000,output_tokens:2000}));
  assert.equal(F.analyze({...f,webReady:false}).windows[0].reason,"等待对话同步");
  close(F.analyze(f).windows[0].personal,1e6);
  close(F.analyze(f).windows[0].standard,1e6);
});
test("pool models with varied shares recover individual rates and fixed mix",()=>{
  const f=fixture("ag_cg");
  let used=10;
  f.source=f.source.flatMap((t,i)=>{
    const a=i%2?2000:8000;
    used+=a/5000+(10000-a)/10000;
    f.samples.points[i+1][2][0].used_pct=used;
    return [[t.ts,"a",a,0,0],[t.ts,"b",10000-a,0,0]];
  });
  f.current.windows[0].used=used;
  f.references=[{parts:[{id:"a",share:1}]}];
  const w=F.analyze(f).windows[0];
  close(w.personal,1e6/1.5);close(w.standard,500000/0.18355);
});
test("collinear mix only supports comparable combinations",()=>{
  const f=fixture("ag_gem");
  f.source=f.source.flatMap(t=>[[t.ts,"a",6000,0,0],[t.ts,"b",4000,0,0]]);
  f.references=[{parts:[{id:"a",share:1}]}];
  const w=F.analyze(f).windows[0];assert.equal(w.pooled,true);close(w.personal,1e6);assert.equal(w.standard,null);
});
test("recent unknown speed cannot inherit standard model costs",()=>{
  const f=fixture();f.source.at(-1).speed=null;
  assert.equal(F.analyze(f).windows[0].personal,undefined);
});
test("WB reconciles reported credit spend and suppresses inconsistent balances",()=>{
  const f=fixture("wb");
  f.current.total=200;
  for(const t of f.source) t.credits=2;
  let w=F.analyze(f).windows[0];close(w.personal,1e6);assert.equal(w.reconciled.mismatch,false);
  for(const t of f.source) t.credits=1;
  w=F.analyze(f).windows[0];assert.equal(w.reconciled.mismatch,true);assert.equal(w.remaining,undefined);
});
test("drift needs comparable days and persistent change, habit shifts are flagged separately",()=>{
  const rows=[];
  const ref=[{id:"a",share:1}];
  for(let d=20;d>=1;d--) rows.push({ts:now-d*day,delta:d>7?1:1.5,
    mix:F.profile([{id:"a",i:1e4,c:0,o:0,w:1e4}])});
  assert.equal(F.change(rows,ref,now,false).signal,true);
  for(const r of rows.slice(-7)) r.mix.hit=0.8;
  assert.equal(F.change(rows,ref,now,false).signal,false);
  assert.equal(F.change(rows.slice(-9),ref,now,false),null);
});
test("active pace, idle expiry and exhausted quota",()=>{
  const steps=[{start:now-500,end:now-240,delta:3},{start:now-240,end:now,delta:3}];
  assert.equal(F.eta(steps,95,reset,now,false).state,"estimate");
  assert.equal(F.eta(steps,95,reset,now+1800,false).state,"idle");
  assert.equal(F.eta([],100,reset,now,false).state,"empty");
});
