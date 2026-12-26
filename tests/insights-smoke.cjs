// From the repo root run node tests/insights-smoke.cjs with Playwright and Edge installed.
// All platform records are synthetic. Tauri IPC is stubbed and networking is disabled.
require('node:fs').mkdirSync('src-tauri/target',{recursive:true});
const {chromium}=require('playwright'), {pathToFileURL}=require('node:url'), assert=require('node:assert/strict');
(async()=>{
const browser=await chromium.launch({channel:"msedge",headless:true,timeout:15000,args:['--disable-background-networking','--disable-sync','--disable-gpu']});
try {
const p=await browser.newPage({offline:true,viewport:{width:1130,height:760}});
let errors=[];p.on('pageerror',e=>{errors.push(e.message);console.log('page error',e.stack?.slice(0,320))});p.setDefaultTimeout(3200);
await p.exposeFunction("nativeForecast",require("./rust-forecast.cjs"));
await p.addInitScript(()=>{
const t=Date.now()/1000, handlers={};window.sent=[];window.__LQ_INITIAL_POOL__="codex";
window.simulate=(event,payload)=>Promise.all((handlers[event]||[]).map(f=>f({payload})));
const listen=(ev,f)=>{(handlers[ev]??=[]).push(f);return Promise.resolve(()=>{})};
window.nativeDragCount=0;const win={listen,startDragging:async()=>{window.nativeDragCount++},show:async()=>{},hide:async()=>{},setFocus:async()=>{},onResized:async()=>{},scaleFactor:async()=>1};
window.source={id:'codex',updated_at:t,cur:null,cur_label:'主周期',wk:41,wk_label:'Weekly',wk_reset_ts:t+530000,has_data:true,stale:false,status_hint:'PRO'};
const req=(age)=>({session_id:'test',model:'demo',turn:'A',ts:t-age,prompt_tokens:100,cache_hit_tokens:60,completion_tokens:20});
Object.assign(source,{short:'Codex',name:'Codex',has_weekly:true,history:[],css_var:'--c-codex',status_hint:'PROLITE'});
const s1={...source,id:'studio',name:'AI Studio',css_var:'--c-studio',cur:99,cur_label:'Today',wk:null,has_weekly:false,status_hint:'Tier 1'};
const g1={...source,id:'gem',name:'Gemini Web',css_var:'--c-gem',cur:2,cur_label:'5h',status_hint:'PRO'};
window.cfg={show_codex:true,show_workbuddy:true,gemini_sync_enabled:true,show_studio:false,show_gemini:true,show_ag_gemini:true,show_ag_cg:true,window_material:'mica',color_scheme:'light',last_mode:'full'};
window.snap={sources:[g1,s1,source],channels:{codex:'已直连',agy:'已直连',gemini:'已直连',studio:'已直连'},plan_badge:'ULTRA',peak:99,peak_source_id:'studio',flash_ids:['studio'],peak_history:[[t,99]]};
window.actions=[];
const replies={get_config:cfg,get_quota_snapshot:snap,get_wb_billing:{logged_in:true,plan_name:"Pro",remaining:42,total:50,packages:[]},get_codex_local_summary:{requests:[req(5),req(7200),req(100000)],session_meta_map:{}},get_codex_history:{updated_at:t,labels:[null,"Weekly"],tracks:[[],[[t-20,41]]],changes:[0,3]},get_gemini_sync_summary:{turns:[]},get_workbuddy_summary:{requests:[]},get_live_work_summary:{},get_insights_data:null};
window.replies=replies;
const points=[],requests=[];
for(let j=0;j<=12;j++){
  const ts=t-3600+j*300;
  points.push([ts,ts,[null,{minutes:10080,reset_ts:t+530000,used_pct:29+j}]]);
  if(j)requests.push({...req(t-ts+10),turn:'turn'+Math.floor((j-1)/4),model:'gpt-6.3-astra',api_equiv_usd:0.1136,prompt_tokens:8000,cache_hit_tokens:4000,completion_tokens:2000,reasoning_tokens:500,effort:j%2?'max':'medium',speed:'standard'});
}
replies.get_codex_local_summary.requests=requests;
replies.get_forecast_samples={points,verified:true,epoch:t-3600};
replies.get_gemini_sync_summary={total_turns:requests.length,enabled:true,sync_clean:true,turns:requests.map(v=>({ts:v.ts,model_id:'gemini-web',input_tokens:200,output_tokens:100,session_id:'test'}))};
const baseForecast=replies.get_forecast_samples;
const fixture=pool=>{
 if(pool==="codex" && window.testBoth)return {...baseForecast,points:points.map(([ts,t2,[,wk]])=>[ts,t2,[{minutes:300,reset_ts:t+8000,used_pct:15+(wk.used_pct-41)},wk]])};
 if(pool==="codex")return window.testFew?{...baseForecast,points:points.slice(-3)}:baseForecast;
 const wb=pool==="wb";
 const usage=requests.map(v=>[v.ts,pool+"-demo",4000,wb?4000:0,2000,wb?1:null]);
 const pts=points.map(([a,b,[,wk]])=>[a,b,[{used_pct:wk.used_pct,minutes:wb?null:300,reset_ts:wb?null:t+8000},null]]);
 return {points:pts,epoch:t-3600,usage};
};
Object.assign(g1,{cur:41,cur_reset_ts:t+8000,wk:null,has_weekly:false});
Object.assign(replies.get_wb_billing,{updated_at:t,total:100,used:41,remaining:59});
window.__TAURI__={app:{getVersion:async()=>"2.5.0"},core:{invoke:async(k,a)=>{sent.push(k);actions.push([k,a]);if(k==="start_main_drag")return win.startDragging();return k==='get_forecast_samples'?nativeForecast({...a,samples:fixture(a.pool),now:Date.now()/1000,
 calls:a.pool==="codex"?requests.map(x=>({ts:x.ts,model:x.model,review_parent:window.linkedReview && x.model==="codex-auto-review"?["gpt-6.3-astra","standard"]:null,input:x.prompt_tokens-x.cache_hit_tokens,cache:x.cache_hit_tokens,output:x.completion_tokens,speed:x.speed,effort:x.effort})):[]}):replies[k]??null}},event:{listen},window:{getCurrentWindow:()=>win}};
});
const open=async (name,w,h)=>{await p.setViewportSize({width:w,height:h});await p.goto(pathToFileURL(process.cwd()+'/ui/'+name+'.html').href);};
await open('insights',1150,750);await p.waitForFunction(()=>sent.includes('reveal_insights_window'));
assert(await p.evaluate(()=>document.querySelector('#btnRules').nextElementSibling.id==='btnClose'));
await p.click("#btnRules");
assert.equal(await p.locator("#ruleDialog article").count(),9);
await p.click("#ruleDialog [data-chapter='0']");
await p.click("#ruleDialog summary:visible:has-text('10%')");
await p.locator("#ruleDialog").screenshot({path:"src-tauri/target/ui-guide.png"});
await p.keyboard.press("Escape");
assert(await p.evaluate(()=>!document.querySelector("#ruleDialog").open && !sent.includes("hide_popup_window")));
await p.evaluate(()=>renderPricingModal({prices:[],official_sources:[]}));
assert.equal(await p.locator("#rateFootLinks [data-ext-url]").count(),7);
await p.click("#btnRates");
await p.evaluate(()=>renderPricingModal({prices:[],official_sources:[],tables:{openai:{rates:{"gpt-demo|fast|long":[10,1,50]}}}}));
assert.match(await p.locator("#rateTbody").innerText(),/FAST · 长上下文/);
await p.locator("#rateModal .modal-card").screenshot({path:'src-tauri/target/ui-rate-2.png'});
await p.click("#rateModal [data-rules]");
assert.equal(await p.locator("#ruleDialog article:visible h2").innerText(),"价格、积分与其他来源");
await p.keyboard.press("Escape");
await p.keyboard.press("Escape");
assert.equal(await p.locator('#poolTabs .source-logo svg').count(),5);assert.equal(await p.locator('#poolBtnCodex').innerText(),'Codex');
await p.evaluate(async()=>{await simulate('pool-toggle','codex');await simulate('pool-toggle','ag_gem');await simulate('pool-select','wb')});
assert(await p.evaluate(()=>activePool==='codex'&&!sent.includes('hide_popup_window')));
await p.evaluate(async()=>{
  const signal=async(state,running,done)=>{
    const meta={running,done_until:done?Date.now()/1000+60:null,model:"demo",last_ts:Date.now()/1000};
    replies.get_codex_local_summary={...replies.get_codex_local_summary,session_meta_map:{test:meta}};
    const live={top_state:state,running_count:+running,just_done_count:+done};
    await simulate('work-status-updated',{by_source:state==='idle'?{}:{codex:live}});
  };
  window.signal=signal;
  await signal('running',true,false);
});
await p.waitForSelector('.task-card[data-pool=codex] .status-led.run');
await p.evaluate(()=>signal('just_done',false,true));
await p.waitForSelector('.task-card[data-pool=codex] .status-led.done',{timeout:1800});
assert.match(await p.locator('#poolCard_codex .pc-live-row').innerText(),/已完成/);
assert.match(await p.locator('.inst-card[data-pool=codex]').first().innerText(),/已完成/);
assert.equal(await p.locator('.status-led.done').first().evaluate(x=>getComputedStyle(x).animationName),'none');
await p.evaluate(()=>{activePool='all';applyUnifiedRender()});
await p.waitForSelector('.task-card[data-pool=codex] .status-led.done');
await p.evaluate(()=>{activePool='codex';applyUnifiedRender();return signal('idle',false,false)});
await p.waitForSelector('.task-card[data-pool=codex] .status-led.idle',{timeout:1800});
assert.equal(await p.locator('#poolCard_codex .pc-live-row').count(),0);
assert(await p.evaluate(()=>stateLedClass('just_done')==='done' && stateLedClass('idle')==='idle'));
await p.click('[data-tab="models"]');
await p.waitForSelector('[data-model-toggle]');
await p.click('[data-model-toggle]');
await p.waitForSelector('[data-codex-mode]');
assert.match(await p.locator('.turn-summary-bar').innerText(),/gpt-6\.3-astra.*近 10 次调用明细.*12 次调用，涉及 3 轮.*平均命中率 50\.0%.*累计估算.*1\.36/);
assert.match(await p.locator('#bottomBody').innerText(),/估算费用/);assert.match(await p.locator('#bottomBody').innerText(),/推理 500/);
await p.selectOption('[data-codex-mode]','max/standard');
assert.match(await p.locator('.turn-summary-bar').innerText(),/近 6 次调用明细.*6 次调用，涉及 3 轮.*累计估算.*0\.68/);
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-codex-models.png'});
await p.click('#btnExportMenu');await p.click('[data-filtered][data-fmt=json]');
assert(await p.evaluate(()=>{const data=actions.find(a=>a[0]==="export_filtered_models")?.[1];return data?.rows[0].reasoning===6000 && data.rows[0].output===24000 && !JSON.stringify(data).includes('session_id')}));
await p.click('[data-tab=estimate]');await p.waitForSelector('#codexMetrics .cap-mini');assert.equal(await p.locator('#btnCodexQuota').count(),0);assert.match(await p.locator('#codexMetrics').innerText(),/11\.36/);assert.doesNotMatch(await p.locator("#codexMetrics").innerText(),/剩余|已用/);assert.match(await p.locator("#cxModels").innerText(),/1\.00×/);
await p.waitForSelector('#poolForecast:enabled');
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-shared.png'});
console.log('compact',await p.locator('#poolForecast').innerText());
await p.click('#poolForecast');
console.log('report',(await p.locator('#forecastDialog').innerText()).slice(0,380));
assert.match(await p.locator('#forecastDialog').innerText(),/590K/);
assert.match(await p.locator('#forecastDialog').textContent(),/标准满池/);
assert.match(await p.locator('#forecastDialog').textContent(),/每次调用均值/);
assert.match(await p.locator('#forecastDialog').textContent(),/9 次验证/);
await p.setViewportSize({width:900,height:680});
assert(await p.evaluate(()=>{const e=document.querySelector('#forecastDialog');return e.scrollWidth<=e.clientWidth+1 && e.getBoundingClientRect().bottom<=innerHeight}));
await p.setViewportSize({width:1150,height:750});
await p.click("#forecastDialog [data-rules]");
assert.equal(await p.locator("#ruleDialog article:visible h2").innerText(),"个人预算与用尽时间");
await p.keyboard.press("Escape");
assert(await p.evaluate(()=>document.querySelector("#forecastDialog").open));
await p.locator('#forecastDialog').screenshot({path:'src-tauri/target/ui-codex-forecast.png'});
await p.keyboard.press('Escape');
assert(await p.evaluate(()=>!document.querySelector('#forecastDialog').open&&!sent.includes("hide_popup_window")));
assert(await p.evaluate(()=>{
 const next=new Date().getFullYear()+1;
 return ForecastPanel.when(new Date(next,0,2,13,3).getTime()/1000)===next+'年1月2日 13:03';
}));
await p.evaluate(()=>{window.testFew=true;source.updated_at-=0.1;applyUnifiedRender()});
await p.waitForFunction(()=>document.querySelector('#poolForecast').textContent.includes('2/5'));
await p.click('#poolForecast');
const sampleText=await p.locator('#forecastDialog').innerText();
assert.match(sampleText,/至少还需 3 个/);assert.match(sampleText,/0.3 个百分点/);
await p.keyboard.press('Escape');
await p.evaluate(()=>{window.testFew=false;source.updated_at+=0.1});
await p.click('[data-tab=models]');
assert(await p.evaluate(()=>activeTab==='models'));
await p.click('#poolBtnGem');await p.waitForFunction(()=>activePool==='gem' && activeTab==='models');
await p.click('[data-tab="history"]');await p.click('#poolBtnCodex');
assert(await p.evaluate(()=>activeTab==='history'));
await p.click('#poolBtnGem');await p.click('[data-tab="estimate"]');await p.waitForSelector('#poolForecast:enabled');
await p.click('#poolForecast');
assert.match(await p.locator('#forecastDialog').innerText(),/约 59 轮/);
console.log('Gemini',await p.locator('#forecastDialog h2').textContent());
assert.match(await p.locator('#forecastDialog').innerText(),/354K/);await p.keyboard.press("Escape");
await p.click('#poolTabWb');await p.waitForFunction(()=>activePool==='wb'&&document.querySelector('#poolForecast:enabled')?.textContent.includes('WorkBuddy'));
await p.click('#poolForecast');assert.match(await p.locator('#forecastDialog').innerText(),/在容差内/);
console.log('wb matched');await p.keyboard.press('Escape');
await p.click('#poolBtnGem');await p.waitForFunction(()=>activePool==='gem');
await p.click('#poolBtnCodex');
assert(await p.evaluate(()=>activeTab==='estimate'&&activePool==='codex'));
await p.click('[data-tab=history]');await p.waitForSelector('#capLegBar [data-ismodel="0"]');
assert.equal(await p.locator('#capLegBar [data-ismodel="0"]').count(),1);
assert.equal(await p.locator('[data-cappreset=only5h]').count(),0);
assert.match(await p.locator('#codexNote').innerText(),/11\.36/);
await p.click('[data-capunit=tokens]');await p.waitForSelector('#capLegBar [data-ismodel="1"].on');
assert.match(await p.locator('#capLegBar').innerText(),/astra/);
assert.equal(await p.locator('#capLegBar [data-ismodel="0"]').count(),0);
await p.click('[data-capunit=fee]');await p.waitForSelector('#codexSvg text');
await p.evaluate(()=>document.body.style.setProperty('background','#f1f4fa','important'));
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-cx-history.png'});
await p.evaluate(()=>{
  const calls=replies.get_codex_local_summary.requests;
  window.demoLength=calls.length;
  for (const req of calls.slice()) calls.push({...req,model:"codex-auto-review",api_equiv_usd:null});
  source.updated_at+=0.2; activeTab='estimate'; applyUnifiedRender();
});
await p.waitForSelector('#codexMetrics .cap-mini');
assert.match(await p.locator('#codexMetrics').innerText(),/仅已定价部分/);
assert.match(await p.locator('#codexMetrics').innerText(),/自动审批/);
assert.doesNotMatch(await p.locator('#cxModels').innerText(),/codex-auto-review|自动审批/);
assert.match(await p.locator('#codexMetrics .cap-slot-val').innerText(),/仅已定价部分/);
assert.match(await p.locator('#codexMetrics .cap-slot-sub').innerText(),/组合/);
assert.match(await p.locator('#cxModels').innerText(),/单独使用 0 组/);
assert.doesNotMatch(await p.locator('.kpi-card').last().innerText(),/≥/);
assert.match(await p.locator('.kpi-card').last().innerText(),/缺价/);
assert.equal(await p.locator('#codexMetrics .cap-slot').count(),1);
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-cx-combo.png'});
await p.evaluate(()=>{activeTab="models";applyUnifiedRender()});
assert.match(await p.locator('#bottomBody').innerText(),/自动审批/);
assert.equal(await p.locator('#bottomBody .src-badge').count(),0);
await p.evaluate(()=>{activeTab='history';applyUnifiedRender()});
await p.waitForSelector('#codexEmpty'); assert.match(await p.locator('#codexEmpty').innerText(),/暂无通过回测/);
await p.click('[data-capunit=tokens]');
assert.match(await p.locator('#codexNote').innerText(),/已校准 12 组.*单独使用 0 组/);
await p.click('[data-capunit=fee]');
await p.waitForSelector('#codexEmpty');
assert.match(await p.locator('#codexNote').innerText(),/已校准 12 组.*完整计价 0 组.*自动审批缺价/);
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-cx-zero.png'});
await p.evaluate(()=>{window.linkedReview=true;source.updated_at+=0.1;activeTab="estimate";applyUnifiedRender()});
await p.waitForSelector('#cxBasis:not([hidden])');
assert.match(await p.locator('#cxBasis').innerText(),/并入当轮模型/);
assert.match(await p.locator('#codexMetrics').innerText(),/22\.72/);
assert.match(await p.locator('#cxModels').innerText(),/1\.00×/);
assert.doesNotMatch(await p.locator('#cxModels').innerText(),/codex-auto-review|自动审批/);
assert.equal(await p.locator('#cxModels .th-dual').count(),4);
assert.match(await p.locator('#cxModels .fit-td').innerText(),/100% · 12 组/);
assert.equal(await p.locator('#cxModels .fit-td[title],#cxModels .fit-td [title]').count(),0);
await p.click('#cxModels .fit-toggle');
assert.match(await p.locator('#fitDetail').innerText(),/价格比例辅助/);
assert.match(await p.locator('#fitDetail').innerText(),/回测误差/);
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-expanded.png'});
await p.keyboard.press('Escape');
assert.equal(await p.locator('#fitDetail').count(),0);
assert(await p.evaluate(()=>!sent.includes("hide_popup_window")));
await p.locator('#cxModels .mult-pill').hover();
await p.waitForSelector("#estimateNote:visible");
assert(await p.evaluate(()=>{const b=document.querySelector("#estimateNote").getBoundingClientRect(),a=document.querySelector("#cxModels .mult-pill").getBoundingClientRect();return b.right<=innerWidth && b.left>=0 && (b.bottom<a.top||b.top>a.bottom)}));
await p.mouse.move(6,6);
assert.match(await p.locator('#cxModels tbody').innerText(),/22\.72/);
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-cx-merged.png'});
await p.click('#poolForecast');
assert.match(await p.locator('#forecastDialog').innerText(),/含审批混算/);
await p.keyboard.press('Escape');
await p.evaluate(()=>{activeTab='history';applyUnifiedRender()});
await p.waitForSelector('#codexSvg text');
assert.match(await p.locator('#codexNote').innerText(),/并入当轮模型/);
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-cx-mixhistory.png'});
await p.evaluate(()=>{window.linkedReview=false;source.updated_at-=0.1;replies.get_codex_local_summary.requests.splice(window.demoLength);source.updated_at-=0.2;window.testBoth=true;source.cur=15;source.cur_label="5h";source.cur_reset_ts=source.updated_at+8000;applyUnifiedRender()});
await p.waitForSelector('[data-cappreset=only5h]');
for(const period of ['5h','7d']) {
  await p.click('[data-cappreset=only'+period+']');
  const lines=await p.locator('#capLegBar .on').allInnerTexts();
  assert.equal(lines.length,2);
  assert(lines.every(s=>s.includes(period)));
}
await p.click('[data-cappreset=pools]');
assert.equal(await p.locator('#capLegBar [data-ismodel="0"].on').count(),2);
await p.locator('#capLegBar [data-ismodel="1"]').first().click();
assert.equal(await p.locator('#capLegBar .on').count(),3);
await p.click('[data-span="90"]');
assert.equal(await p.locator('#capLegBar .on').count(),3);
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-cx-histpair.png'});
const ys=await p.locator('#codexSvg .cap-point-label').evaluateAll(nodes=>nodes.map(e=>e.getAttribute('y')));
assert.equal(new Set(ys).size,3);
await p.locator('#capLegBar [data-ismodel="0"]').first().dblclick();
assert.equal(await p.locator('#capLegBar .on').count(),1);
await p.click('[data-cappreset=pools]');
await p.click('[data-tab=estimate]');await p.waitForSelector('#cxModels [data-cxrate="1"]');
assert.equal(await p.locator('#codexMetrics .cap-mini').count(),1);
assert.equal(await p.locator('#codexMetrics .cap-slot').count(),2);
await p.click('[data-cxrate="1"]');
assert.match(await p.locator('#cxModels').innerText(),/5h 预估容量/);
assert.match(await p.locator('#cxModels').innerText(),/7d 预估容量/);
await p.evaluate(()=>document.body.style.setProperty('background','#f1f4fa','important'));
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-cx-pair.png'});
await p.setViewportSize({width:800,height:570});
await p.waitForSelector('#cxModels tbody tr');
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-cx-narrow.png'});
assert(await p.evaluate(()=>{const el=document.querySelector("#cxModels tbody tr");return el.getBoundingClientRect().bottom<=document.querySelector("#poolForecast").getBoundingClientRect().top&&document.querySelector("#btnClose").getBoundingClientRect().right<=innerWidth}));
await p.setViewportSize({width:1150,height:750});
await p.click('[data-tab=history]');
const jointCheck=await p.evaluate(()=>{
activePool='ag_gem';
snap.sources.push({...snap.sources[0],id:'ag_gem',name:'AGY·Gemini'});
syncCodexView();
renderEstimateTab({pool_caps:{ag_gem:{reference_options:['A','B'],reference_id:'A',plan_epoch:1}},models:[{pool:'ag_gem',model_id:'gemini-pro',display_name:'Gemini Pro',fit_mode:'joint',cap_7d_source:'joint',est_multiplier:.5,tokens_per_pct:50000,composite_per_m:3.65,fit_samples:10,cap_5h_tokens:10000000,cap_7d_tokens:30000000}]});
const row=[...document.querySelectorAll('tr')].find(x=>x.textContent.includes('Gemini Pro'));
return [row?.textContent?.trim().replace(/\s+/g,' '),row?.querySelector('td[title*="7d"]')?.title,row?.querySelectorAll('.source-logo svg').length];
});console.log('joint',jointCheck);assert.match(jointCheck[0],/0.50×.+联合推断/);assert.match(jointCheck[1],/混合/);assert.equal(jointCheck[2],1);
console.log('Codex tab stable, quota visible, legacy events ignored');
await p.waitForSelector('#poolForecast:enabled');
await p.click('#poolForecast');assert.equal(await p.locator('#refModel').inputValue(),'A');
await p.selectOption('#refModel','B');await p.click('[data-apply-model]');
assert(await p.evaluate(()=>actions.some(([k,a])=>k==='select_ag_baseline'&&a.model==='B'&&a.pool==='ag_gem')));
console.log("ag baseline selected");
await p.evaluate(()=>{
  const point={date_ymd:fmtLocalYmd(new Date()),est_capacity_usd:15,est_capacity_tokens:1000000,samples:7};
  const cap={...point,daily_series:[point]};
  activeTab="history";
  replies.get_insights_data=latestInsights={pool_caps:{ag_gem:cap},pool_caps_weekly:{ag_gem:cap},models:[{pool:"ag_gem",model_id:"gemini-pro",cap_5h_tokens:2500000,cap_7d_tokens:12000000,cap_5h_usd:18,cap_7d_usd:60,daily_series:[point]}]};
  applyUnifiedRender();
});
await p.waitForSelector('#capSvg .cap-point-label');
assert.equal(await p.locator('#capLegBar [data-ismodel="1"]').count(),2);
assert.equal(await p.locator('#capLegBar [data-ismodel="0"].on').count(),2);
await p.click('[data-cappreset=only7d]');
assert.equal(await p.locator('#capLegBar .on').count(),2,JSON.stringify(await p.evaluate(()=>[activePool,activeTab,document.querySelector('#capLegBar')?.innerText,capVisible])));
await p.click('[data-capunit=tokens]');
assert.equal(await p.locator('#capLegBar [data-ismodel="0"]').count(),0);
assert.equal(await p.locator('#capLegBar [data-ismodel="1"].on').count(),2);
await p.hover('#capHitOverlay');
assert.match(await p.locator('#capTooltip').textContent(),/随池换算/);
await p.click('[data-capunit=fee]');
await p.click('[data-cappreset=pools]');
await p.locator('#bottomBody').screenshot({path:'src-tauri/target/ui-ag-histpair.png'});
await p.evaluate(()=>{activeTab="estimate";replies.get_insights_data=latestInsights=null;});
assert.deepEqual(await p.evaluate(()=>{
 const orig=wbTabEnabled, counts=[];
 try{for(const enabled of [true,false]){
 wbTabEnabled=enabled;
 const all=buildUnifiedInsights({},latestWbSummary,'all','7d','day');
 counts.push(all.models.filter(m=>m.pool==='gem'||m.model_id==='gemini-web').length);
 }}finally{wbTabEnabled=orig;}
 return counts;
}),[1,1]);
console.log('Gemini once with WB on/off');
await p.evaluate(()=>{activePool="all";updateTab("models");lastAnalysisPool="";applyUnifiedRender()});
await p.waitForSelector('.src-badge');
assert(await p.evaluate(()=>['codex','gem','ag_gem','ag_cg','wb'].every(pool=>{
 const x =document.createElement('div'); x.innerHTML=sourceBadge({pool});document.body.append(x);
 const s=getComputedStyle(x.firstChild);
 const ok=s.borderTopStyle==='solid' && s.width==='39px' && s.height==='15px' && !s.backgroundColor.endsWith(', 0)');
 x.remove();return ok;
})));
assert(await p.evaluate(()=>[...document.querySelectorAll('.data-table .src-badge')].every(e=>getComputedStyle(e).marginRight==="5px")));
await p.click('[data-tab=estimate]');await p.waitForSelector('#analysisPicker [data-choice=codex]');
await p.keyboard.press('Escape');assert.equal(await p.locator('#analysisPicker').isVisible(),false);
await p.click('[data-tab=estimate]');await p.click('#analysisPicker [data-choice=codex]');
await p.waitForSelector('#codexMetrics .cap-slot');
await p.click('#poolTabs [data-pool=all]');await p.waitForFunction(()=>activePool==="all" && activeTab==="models");
await p.click('[data-tab=history]');await p.waitForFunction(()=>activePool==="codex" && activeTab==="history");
assert.equal(await p.locator('#analysisPicker').isVisible(),false);
assert(await p.evaluate(()=>codexLabel("demo · 速度未知")==="demo" && codexLabel("demo · 标准")==="demo" && codexLabel("demo · 快速")==="demo · FAST" && codexLabel("demo · 速度未知",["demo · 快速"])==="demo · 未记录"));
console.log('Analysis picker, badge sizing, tiers passed');
await open('settings',468,468);
await p.waitForFunction(()=>sent.includes('reveal_settings_window'));
assert.match(await p.locator("#appVersion").innerText(),/2\.5\.0/);
await p.evaluate(()=>{currentConfig={...currentConfig,...cfg,show_studio:true};lastSnap=snap;lastChannels=snap.channels;wbBillingCache={logged_in:true,plan_name:'PRO'};renderPlatforms()});
for(const light of [true,false]){
await p.evaluate(light=>{document.body.classList.toggle('native-backdrop',true);document.body.classList.toggle('native-light',light);document.body.classList.remove('lg-light');document.querySelector('#platformList').style.backgroundColor=light?'#f4f5f8':'#19212f';document.body.style.setProperty('background',light?'#f4f5f8':'#19212f','important')},light);
const sizes=await p.evaluate(()=>{
const font=e=>{let s=getComputedStyle(e);return [s.fontFamily,s.fontWeight,s.fontSize].join('|')};
const title=font([...document.querySelectorAll('.card-title')].find(e=>e.textContent.trim()==='外观与材质'));
return [...document.querySelectorAll('.platform-open')].map(e=>{
let r=e.querySelector('svg').getBoundingClientRect(); e.click();
let m=document.querySelector('#sourceMark svg'),a=m.getBoundingClientRect(),h=document.querySelector('#sourceHeading').offsetHeight;
let same=m.outerHTML===e.querySelector('svg').outerHTML;document.querySelector('#btnSourceBack').click();
return [font(e.querySelector('.src-name'))===title,r.width,r.height,a.width,a.height,e.offsetHeight,h,same]});
});assert(sizes.length===5&&sizes.every(([font,w,h,x,y,r,t,same])=>font&&w===12&&h===12&&x===12&&y===12&&r===48&&same));
const colors=await p.evaluate(()=>[...['codex','wb'].map(id=>getComputedStyle(document.querySelector('#open-'+id+' .source-logo')).color),LQCommon.getBrandColor('codex')]);
console.log('colors',colors);assert.equal(colors[0],'rgb(120, 132, 147)');assert.equal(colors[2],'#788493');assert.notEqual(colors[1],colors[0]);
const badge=await p.evaluate(()=>Array.from(document.querySelectorAll('.platform-plan'),b=>[b.textContent,getComputedStyle(b).color,b.scrollWidth<=b.clientWidth+1]));
assert.equal(new Set(badge.map(b=>b[1])).size,5);assert(badge.every(b=>b[2]));
await p.evaluate(()=>document.activeElement?.blur());await p.locator('#platformList').screenshot({path:'src-tauri/target/check-plans-'+light+'.png'});
}
assert.equal(await p.locator('#btnRefreshSource').textContent(),'刷新当前额度');
assert.equal(await p.locator('#btnCalibrateAll').textContent(),'从网页同步');
await p.evaluate(()=>{currentConfig.show_studio=false;renderPlatforms()});
assert(!(await p.locator('#plan-studio').isVisible()));
await open('index',316,550);await p.waitForFunction(()=>SOURCES.length>0);
await p.evaluate(()=>simulate('quota-updated',snap));
const check=async()=>p.evaluate(()=>({active:SOURCES.map(x=>x.id),hidden:document.querySelectorAll('[data-src-id="studio"]:not(.src-leaving)').length===0,peak:getOverallPeak()}));
console.log(await check());assert((await check()).hidden);assert.notEqual((await check()).peak,99);
await p.evaluate(async()=>{cfg.show_studio=true;await simulate('config-updated',{...cfg});await simulate('quota-updated',snap)});
await p.waitForFunction(()=>SOURCES.some(s=>s.id==='studio'));
await p.evaluate(async()=>{cfg.show_studio=false;await simulate('config-updated',{...cfg});await simulate('quota-updated',snap)});
await p.waitForFunction(()=>!document.querySelector('[data-src-id="studio"]'));
assert((await check()).hidden);console.log('late sync excluded',await check());
const lights=await p.evaluate(async()=>{
const output=[]; for(const st of ['running','just_done','idle']){
applyWorkSummary({by_source:{codex:{top_state:st,top_action:'处理中',active_model:'demo',running_count:1}}});
const els=['#work_codex .wp-dot','#dockList [data-src-id="codex"] .dock-work-gem','.notch-pill[data-src-id="codex"] .notch-dot'].map(q=>document.querySelector(q));
output.push(els.map(e=>e?getComputedStyle(e).animationName:null));}return output;});
console.log('lights',lights);assert(lights[0].every(x=>x&&x!=='none'));assert.deepEqual(lights[1],['none','none','none']);assert.equal(lights[2][0],null);
const cached=await p.evaluate(()=>{
 const src=SOURCES.find(s=>s.id==='codex'),original={stale:src.stale,status:src.status};
 const labels=['#dockList [data-src-id="codex"] .dock-work-gem','.notch-pill[data-src-id="codex"] .notch-dot'];
 const result=[];
 for(const status of ['cache','need_login']){
   Object.assign(src,{stale:true,status});
   for(const top_state of ['running','just_done','idle']){
     applyWorkSummary({by_source:{codex:{top_state}}});
     result.push(labels.map(q=>{
       const light=document.querySelector(q);
       return [getComputedStyle(light).animationName,getComputedStyle(light,'::before').content.includes('!'),
         light.closest('[data-src-id]').classList.contains('is-stale')];
     }));
   }
 }
 Object.assign(src,original);applyWorkSummary(null);
 return result;
});
for(const i of [0,3]){
 assert.deepEqual(cached[i],[['gemBreath',false,true],['notchLedBreath',false,true]]);
 assert.deepEqual(cached[i+1],[['none',false,true],['none',false,true]]);
 assert(cached[i+2].every(([,warn,stale])=>warn&&stale));
}
console.log('Cached quota and expired login no longer mask local task lights');
await p.evaluate(async()=>{
  await simulate('workbuddy-updated',{working_sessions:1,latest_model:"test"});
});
assert(await p.evaluate(()=>document.querySelector('#work_wb .wp-dot.run') && !!document.querySelector('#dockList [data-src-id="wb"].work-run')));
await p.evaluate(()=>simulate('workbuddy-updated',{working_sessions:0,done_until:Date.now()/1000+0.75}));
assert(await p.evaluate(()=>document.querySelector('#work_wb .wp-dot.done') && document.querySelector('#dockList [data-src-id="wb"].work-done') && !!document.querySelector('.notch-pill[data-src-id="wb"].work-done')));
await p.waitForFunction(()=>!document.querySelector('#work_wb .wp-dot')&&!document.querySelector('#dockList [data-src-id="wb"].work-done'));
await p.evaluate(()=>applyWorkSummary({by_source:{codex:{top_state:'just_done'},gem:{top_state:'just_done'}}}));
assert.equal(await p.locator('#work_codex').textContent(),'已完成');
assert.equal(await p.locator('#work_gem').textContent(),'活动结束');
await p.evaluate(()=>applyWorkSummary(null));
assert.equal(await p.evaluate(()=>{const s=SOURCES.find(s=>s.id==='codex');s.stale=true;renderStatusPill("live","API LIVE");const label=document.querySelector('#liveTxt').textContent;s.stale=false;return label}),"PARTIAL");
const tap=async sel=>p.evaluate(sel=>{let el=document.querySelector(sel);if(!el)throw Error(sel);for(let type of ['mousedown','mouseup'])el.dispatchEvent(new MouseEvent(type,{bubbles:true,button:0,detail:1}))},sel);
await tap('#src_codex');await p.waitForFunction(()=>sent.includes('toggle_source_detail'));
await tap('#dockList [data-src-id="codex"]');await tap('.notch-pill[data-src-id="codex"]');await tap('#wbMini');await tap('#dockList [data-src-id="wb"]');await tap('.notch-pill[data-src-id="wb"]');
const a=await p.evaluate(()=>actions.filter(x=>['toggle_source_detail','open_insights_window','hide_popup_window'].includes(x[0])));console.log(a);assert.equal(a.length,6);assert(a.every(x=>x[0]==='toggle_source_detail'));
await p.evaluate(async()=>{
 for(const sel of ['#dockList [data-src-id="codex"]','.notch-pill[data-src-id="codex"]']){
   const el=document.querySelector(sel);
   for(const detail of [1,2,3])for(const type of ['mousedown','mouseup'])el.dispatchEvent(new MouseEvent(type,{bubbles:true,button:0,detail}));
 }
 await detailQueue;
});
assert.equal(await p.evaluate(()=>sent.filter(k=>k==='toggle_source_detail').length),8);
const dragTest=await p.evaluate(async()=>{
  const fire=(el,type,detail=1,delta=0)=>el.dispatchEvent(new MouseEvent(type,{bubbles:true,button:0,buttons:type==="mouseup"?0:1,detail,screenX:110+delta,screenY:150}));
  const sources=["#dockList .dock-item",".notch-pill","#dockStar","#notchStar","#src_codex","#peakVal","#shell"];
  const tapTarget=document.querySelector(sources[0]);
  for(let n=1;n<=100;n++){fire(tapTarget,"mousedown",n);fire(tapTarget,"mouseup",n);}
  const bound=pendingDetails.length;
  await detailQueue;
  const before=sent.filter(k=>k==="toggle_source_detail").length;
  for(const sel of sources){
    const el=document.querySelector(sel);
    fire(el,"mousedown",40);
    fire(el,"mousemove",40,7);
    fire(el,"mouseup",40,7);
  }
  fire(tapTarget,"mousedown",101);
  window.dispatchEvent(new Event('blur'));
  fire(tapTarget,"mouseup",101);
  fire(tapTarget,"mousedown",102);
  window.dispatchEvent(new PointerEvent("pointercancel"));
  fire(tapTarget,"mouseup",102);
  await detailQueue;
  return {bound,before,after:sent.filter(k=>k==="toggle_source_detail").length,drags:nativeDragCount,clear:activePointerOp===null};
});
assert(dragTest.bound<=3);assert.equal(dragTest.before,dragTest.after);assert.equal(dragTest.drags,7);assert(dragTest.clear);
const pt=await p.locator('#src_codex').boundingBox();
await p.mouse.move(pt.x+20,pt.y+10);
await p.mouse.down();await p.mouse.move(pt.x+35,pt.y+10,{steps:4});await p.mouse.up();
assert.equal(await p.evaluate(()=>nativeDragCount),8);
console.log('rapid click and drag',dragTest);
await tap('#work_codex');assert(await p.evaluate(()=>sent.includes('open_insights_window')));assert.deepEqual(errors,[]);
const main=await p.evaluate(()=>['#dot_codex','#dot_gem','#wbMini .source-logo'].map(s=>{const e=document.querySelector(s);return [getComputedStyle(e).color,e.querySelector('svg').getBoundingClientRect().height]}));console.log('Main',main);assert.equal(main[0][0],'rgb(120, 132, 147)');
// Use real Chromium mouse routing. DOM-dispatched taps on a logo do not catch
// retargeting of background clicks to the pointer-capturing shell.
for(const [mode,hit] of [["dock-left","separator"],["dock-right","gap"],["dock-left","margin"],["notch","separator"]]){
  await p.setViewportSize(mode==="notch"?{width:530,height:52}:{width:52,height:400});
  await p.evaluate(async mode=>{
    await simulate("view-mode",mode);
    await simulate("view-mode-end",mode);
  },mode);
  const target=await p.evaluate(({mode,hit})=>{
    const sep=document.querySelector(mode==="notch"?".notch-sep":".dock-sep").getBoundingClientRect();
    let x=Math.floor(sep.x+sep.width/2),y=Math.floor(sep.y+sep.height/2);
    if(hit==="gap"){
      const [a,b]=[...document.querySelectorAll("#dockList .dock-item")].map(el=>el.getBoundingClientRect());
      y=Math.floor((a.bottom+b.top)/2);
    }
    if(hit==="margin"){x=3;y=Math.round(innerHeight/2)}
    const el=document.elementFromPoint(x,y);
    if(!el||el.closest("button,#dockStar,#notchStar,.dock-item,.notch-pill"))throw Error("not a blank hit "+hit);
    measureOffscreenFullHeight();
    return {x,y,initial:actions.length,drags:nativeDragCount};
  },{mode,hit});
  const {x,y,initial,drags}=target;
  for(let n=0;n<6;n++)await p.mouse.dblclick(x,y);
  await p.waitForFunction(i=>actions.slice(i).some(([k,a])=>k==="set_full_height"&&a?.cacheOnly),initial);
  await p.evaluate(()=>simulate("view-mode-start","full"));
  await p.mouse.move(x,y);await p.mouse.down();
  await p.evaluate(()=>simulate("view-mode","full"));
  await p.mouse.move(x+(mode==="dock-right"?-12:12),y+8,{steps:3});
  await p.mouse.up();
  await p.setViewportSize({width:316,height:550});
  await p.evaluate(()=>simulate("view-mode-end","full"));
  await p.waitForFunction(()=>!shellEl.classList.contains("morphing"));
  await p.mouse.move(7,36);await p.mouse.down();await p.mouse.move(32,55,{steps:3});await p.mouse.up();
  const res=await p.evaluate(initial=>({cmds:actions.slice(initial),drags:nativeDragCount,clear:!activePointerOp}),initial);
  assert.equal(res.cmds.filter(([k])=>k==="set_view_mode").length,1,mode+" "+hit);
  assert(!res.cmds.some(([k])=>k==="toggle_source_detail"));
  assert(res.cmds.some(([k,a])=>k==="set_full_height"&&a?.cacheOnly===true));
  assert.equal(res.drags,drags+2,hit);assert(res.clear);
  console.log(mode,hit,"one expansion, two drags");
}
const toggles=()=>p.evaluate(()=>sent.filter(k=>k==="toggle_source_detail").length);
const baseToggles=await toggles();
await p.locator("#src_codex").scrollIntoViewIfNeeded();
const pos=await p.locator("#src_codex").boundingBox();
await p.mouse.move(pos.x+20,pos.y+12);
for(let clickCount of [1,2]){
  await p.mouse.down({clickCount});
  await p.mouse.up({clickCount});
  await p.waitForFunction(n=>sent.filter(k=>k==="toggle_source_detail").length===n,baseToggles+clickCount);
}
assert.equal(await toggles(),baseToggles+2);
await open('detail',350,480);
assert.equal(await p.locator('#ruleDialog,[data-rules]').count(),0);
const details=await p.evaluate(()=>['gem','ag_gem','ag_cg','studio','codex','wb'].map(id=>{renderDetail({source_id:id,head:id,cards:[],usage_details:[],model_groups:[]});const e=document.querySelector('#srcDot');return [id,getComputedStyle(e).color,e.querySelector('svg').getBoundingClientRect().height,e.isEqualNode(Object.assign(e.cloneNode(false),{innerHTML:LQCommon.logoSvg(id)}))]}));
console.log('details',details);assert(details.every(x=>x[2]===11 && x[3]));assert.equal(details[4][1],'rgb(120, 132, 147)');assert.deepEqual(errors,[]);
await p.evaluate(async()=>{
  await Promise.all([simulate("detail-switch",{source_id:"codex",head:"Codex",cards:[],usage_details:[],model_groups:[]}),simulate("window-hidden",{})]);
});
assert(await p.evaluate(()=>isWindowHidden));
await p.evaluate(async()=>{
  const select=id=>simulate("detail-switch",{source_id:id,head:id,cards:[],usage_details:[],model_groups:[]});
  await Promise.all([select("gem"),select("codex")]);
});
assert.equal(await p.evaluate(()=>actions.filter(a=>a[0]==="reveal_detail_window").at(-1)[1].sourceId),"codex");
assert(await p.evaluate(()=>actions.filter(a=>a[0]==="reveal_detail_window").every(a=>a[1].focus===false)));
await p.waitForSelector("#codexMonitor svg"); await p.click("#codexMonitor [data-span=\"5\"]"); assert.match(await p.locator("#codexMonitor").innerText(),/7d/);
const nClose=await p.evaluate(()=>sent.filter(k=>k==="close_detail_window").length);
await p.evaluate(()=>{measureAndReveal();document.querySelector("#btnClose").click()});
await p.evaluate(()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r))));
assert(await p.evaluate(()=>isWindowHidden&&!revealed&&sent.lastIndexOf("reveal_detail_window")<sent.lastIndexOf("close_detail_window")));
await p.evaluate(()=>simulate("detail-switch",{source_id:"codex",head:"Codex",cards:[]}));
await p.click("#btnClose");
assert(await p.evaluate(()=>isWindowHidden));
await p.evaluate(()=>simulate("detail-switch",{source_id:"gem",head:"Gemini Web",cards:[]}));
await p.keyboard.press("Escape");
assert(await p.evaluate(()=>isWindowHidden));
assert.equal(await p.evaluate(()=>sent.filter(k=>k==="close_detail_window").length),nClose+3);
console.log("close, cancel queued reveal, reopen, Escape passed");
await p.goto(pathToFileURL(process.cwd()+'/docs/验收清单.html').href);
assert.equal(await p.locator('article').count(),29);
await p.selectOption("#filter","new");
assert.equal(await p.locator("article").count(),8);
await p.locator("#check-A22 select").selectOption("1");
await p.reload();
assert.equal(await p.locator("#check-A22 select").inputValue(),"1");
const download=p.waitForEvent("download");
await p.click("#export");assert.match((await download).suggestedFilename(),/验收-A/);
await p.click('#B');assert.equal(await p.locator('article').count(),25);
await p.selectOption("#filter","new");
assert.equal(await p.locator("article").count(),6);
await p.click('#A');assert.equal(await p.locator('#check-A06 h3').textContent(),'三种窗口的工作灯');
assert.deepEqual(errors,[]);
console.log('All passed');
}finally{await browser.close()}
})().catch(e=>{console.error(e.stack?.slice(0,650));process.exitCode=1});
