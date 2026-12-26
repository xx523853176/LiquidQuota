// Run cargo test before this check. The application never exposes this bridge.
const {execFileSync}=require("node:child_process");
const fs=require("node:fs"), path=require("node:path");
const root=path.resolve(__dirname,"../src-tauri");
const exe=fs.globSync("target/debug/build/liquid_quota/*/out/LiquidQuota-*.exe",{cwd:root})
  .map(p=>path.join(root,p)).sort((a,b)=>fs.statSync(b).mtimeMs-fs.statSync(a).mtimeMs)[0];
function bridge(name,input){
  if(!exe)throw Error("Run cargo test first.");
  return execFileSync(exe,["--ignored","--nocapture","engine::tests::"+name],{cwd:root,
    env:{...process.env,Path:["target/debug","target/debug/deps","target/tools/mingw64/bin"].map(d=>path.join(root,d)).concat(process.env.Path).join(path.delimiter)},
    input:JSON.stringify(input),encoding:"utf8",maxBuffer:64*1024*1024,windowsHide:true}).split(/\r?\n/);
}
module.exports=data=>{
  const line=bridge("forecast_fixture",data).find(s=>s.startsWith("REPORT="));
  if(!line)throw Error("Rust fixture bridge missing. Rebuild the test target.");
  return JSON.parse(line.slice(7));
};
if(require.main===module && process.argv.includes("--local")){
 const F=require("./legacy-forecast.cjs");
 const replay=bridge("local_replay",{});
 for(const row of replay)if(/^(LOCAL_CAP|COVERAGE|MIXED) /.test(row))console.log(row);
 const lines=replay.filter(x=>x.startsWith("REPLAY="));
 if(!lines.length)throw Error("No replayable data");
 for(const l of lines){
   const {legacy,report,micros}=JSON.parse(l.slice(7));
   const prev=F.analyze(legacy);
   const summarize=r=>r.windows.map(w=>[w.index,w.count,w.reason,w.check?.error,w.remaining]);
   console.log(legacy.pool,legacy.source.length,"calls",legacy.samples.points.length,"points",micros,"us","old",summarize(prev),"new",summarize(report));
 }
}
