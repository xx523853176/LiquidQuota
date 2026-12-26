// 项目根目录运行 node docs/结算判断边界回放.cjs 。只用模拟数据。
// 向现有 Rust 公共预测传入三种处理后的观察序列，未实现自动判别器。
const report = require("../tests/rust-forecast.cjs");
const now = 1800000000, reset = now + 86400;
for (const pool of ["ag_cg","codex"]) {
  for (const mode of ["原始峰值", "确认同笔净扣", "隔离末段", "末段无调用"]) {
    const points=[], calls=[];
    function point(t,used_pct){
      points.push([t,t,[null,used_pct==null?null:{minutes:10080,used_pct,reset_ts:reset}]]);
    }
    point(now-1500,10);
    for(let i=0;i<5;i++){
      const end=now-300*(4-i);
      if(i!==4 || mode!=="末段无调用"){
        calls.push({ts:end-180,model:pool==="codex"?"gpt-6.3-astra":"claude-demo",
          speed:pool==="codex"?"standard":null,input:20000,cache:0,output:0});
      }
      if(mode==="原始峰值") point(end-60,13+i*2);
      // 缺窗只模拟切断这段配对，生产中不能修改原始值。
      if(mode==="隔离末段" && i===4) point(end-60,null);
      point(end,12+i*2);
    }
    const samples={epoch:points[0][0],points,verified:true};
    const request={webReady:true,current:{ts:now,windows:[null,{label:"7d",used:20,minutes:10080,reset}]}};
    const result=report({pool,now,samples,request,calls});
    const w=result.windows[0];
    console.log({pool,mode,used:w.used,rows:w.count,unmatched:w.unmatched,
      capacity:Math.round(w.personal||0)||null,remaining:Math.round(w.remaining||0)||null,
      reason:w.reason,fee:result.capacities?.[0].latest.usd,provisional:result.capacities?.[0].latest.provisional});
  }
}
