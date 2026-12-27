// No browser or native IPC needed. Run the main window's gesture handlers
// against delayed detail IPC and a stand-in for native window movement.
const {test}=require("node:test");
const assert=require("node:assert/strict");
const fs=require("node:fs");
const path=require("node:path");
const vm=require("node:vm");
const root=path.join(__dirname,"..");
const src=fs.readFileSync(path.join(root,"ui/scripts/index.js"),"utf8");
const gestures=src.slice(src.indexOf("const DRAG_DISTANCE"),src.indexOf("function sourceLayoutKey"));
class Surface extends EventTarget {
  closest(){return null}
  setPointerCapture(id){this.captured=id}
  hasPointerCapture(id){return this.captured===id}
  releasePointerCapture(){this.captured=null}
  fire(type,detail=1,delta=0){
    const event=Object.assign(new Event(type,{cancelable:true}),{
      detail,screenX:20+delta,screenY:40,button:0,buttons:type==="mouseup"?0:1,pointerId:1,isPrimary:true
    });
    this.dispatchEvent(event);
  }
}
function harness(){
  const shellEl=new Surface(), window=new Surface(), document=new Surface();
  const row=new Surface(),calls=[];
  window.__TAURI__={};
  const context={window,document,shellEl,console,row,previewMode:false,currentViewMode:"dock-left",
    glass:{resetDragState(){},beginDrag(){calls.push(row.hasPointerCapture(1)||shellEl.hasPointerCapture(1)?"captured":"drag")}},
    invoke:async (name,{sourceId}={})=>{calls.push(sourceId??name)}};
  vm.runInNewContext("let activePointerOp=null;\n"+gestures+
    "\nbindDetail(row,'A');this.toggle=toggleDetail;this.flush=()=>detailQueue;this.pending=()=>pendingDetails.length",context);
  return {...context,calls};
}
test("blank sidebar double-clicks expand once and a held drag survives the mode change",()=>{
  const {window,shellEl,calls,keepHeldDrag}=harness();
  const press=n=>{window.fire("pointerdown",n);shellEl.fire("mousedown",n)};
  for(let i=0;i<20;i++){
    for(let n of [1,2]){press(n);window.fire("mouseup",n)}
  }
  assert.deepEqual(calls,["set_view_mode"]);
  press(2);
  keepHeldDrag();
  window.fire("mousemove",2,10);
  window.fire("mouseup",2,10);
  assert.deepEqual(calls,["set_view_mode","drag"]);
  assert.equal(shellEl.hasPointerCapture(1),false);
});
test("a drag or abandoned second background press cannot expand",()=>{
  const {window,shellEl,calls,keepHeldDrag}=harness();
  for(const action of ["drag","pointercancel","mode-change","blur"]){
    window.fire("pointerdown",2);shellEl.fire("mousedown",2);
    if(action==="drag")window.fire("mousemove",2,15);
    else if(action==="mode-change")keepHeldDrag();
    else window.fire(action);
    window.fire("mouseup",2);
  }
  assert.deepEqual(calls,["drag"]);
});
test("rapid sidebar taps, immediate drag and cancellation",async()=>{
  const {window,row,calls,flush,pending}=harness();
  const press=n=>{window.fire("pointerdown",n);row.fire("mousedown",n)};
  for(let n=1;n<=100;n++){press(n);window.fire("mouseup",n)}
  assert.ok(pending()<=3);
  press(101);
  window.fire("mousemove",101,8);
  window.fire("mouseup",101,8);
  for(const event of ["blur","pointercancel"]){
    press(102);window.fire(event);window.fire("mouseup",102);
  }
  await flush();
  assert.equal(calls.filter(x=>x==="drag").length,1);
  assert.ok(!calls.includes("captured"));
  assert.equal(calls.filter(x=>x==="A").length,2);
});
test("coalesced toggles preserve every final source across 32805 cases",async()=>{
  const {calls,toggle,flush,pending}=harness();
  const next=(from,to)=>from===to?null:to;
  for(let i=0;i<3**8;i++){
    const ids=Array.from(i.toString(3).padStart(8,"0"));
    calls.length=0;
    for(const id of ids)toggle(id);
    assert.ok(pending()<=3);
    await flush();
    for(const from of [null,"0","1","2","other"]){
      assert.equal(calls.reduce(next,from),ids.reduce(next,from));
    }
  }
});
test("detail reveal leaves the initiating window focused",()=>{
  const ui=fs.readFileSync(path.join(root,"ui/scripts/detail.js"),"utf8");
  const rust=fs.readFileSync(path.join(root,"src-tauri/src/detail.rs"),"utf8");
  assert.match(ui,/invoke\("reveal_detail_window",\s*\{[^}]*focus:\s*false/);
  assert.match(rust,/\.focused\(false\)/);
  assert.match(rust,/focus\.unwrap_or\(false\)/);
});
