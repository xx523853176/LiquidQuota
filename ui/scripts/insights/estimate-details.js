// One expandable, keyboard-accessible explanation for all providers.
(() => {
  const host=document.getElementById("bottomBody");
  let selected=null;
  function rowKey(button) {
    const tr=button.closest("tr");
    return JSON.stringify([activePool, tr.cells[0].textContent.trim(),
      tr.closest("table").tHead?.textContent.trim(),tr.closest(".est-sec")?.querySelector(".active")?.textContent]);
  }
  function collapse(focus=false) {
    if (!selected) return;
    const {button,row}=selected;
    selected=null;
    row.remove();
    button.setAttribute("aria-expanded","false");
    button.removeAttribute("aria-controls");
    if(focus && button.isConnected) button.focus({preventScroll:true});
  }
  function expand(button,scroll=true) {
    const {mode,samples,pct,r2,error,errorDisplay,note}=JSON.parse(button.dataset.fit);
    const tr=button.closest("tr");
    const row=document.createElement("tr");
    row.className="fit-detail";
    row.id="fitDetail";
    const cell=row.insertCell();
    cell.colSpan=Array.from(tr.cells).reduce((n,c)=>n+c.colSpan,0);
    const metrics=[["估算方法",mode],["有效样本",samples+" 组"],["吻合度",pct],["统计拟合度 R²",r2],["回测误差",errorDisplay ?? error]];
    cell.innerHTML='<div class="fit-inspect"><dl>'+metrics.filter(([,v])=>v!=null).map(([k,v])=>
        '<div><dt>'+k+'</dt><dd>'+esc(v)+'</dd></div>').join("")+'</dl><p>'+esc(note)+
        (error?" 回测只检验综合消耗。":"")+'</p></div>';
    selected={key:rowKey(button),button,row};
    button.setAttribute("aria-expanded","true");
    button.setAttribute("aria-controls",row.id);
    tr.after(row);
    if(scroll) row.scrollIntoView({block:"nearest",inline:"nearest"});
  }
  document.addEventListener("click",e=>{
    const button=e.target.closest(".fit-toggle");
    if (selected?.row.contains(e.target)) return;
    const same=selected?.button===button;
    collapse();
    if(button && !same) expand(button);
  });
  window.addEventListener("keydown",e=>{
    if(e.key!=="Escape" || !selected || document.querySelector("dialog[open],.modal-mask.open")) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    collapse(true);
  },true);
  // The quota refresh replaces the table. Keep the same model open if present.
  new MutationObserver(()=>{
    if(target && !target.isConnected)hide();
    if(!selected || selected.button.isConnected) return;
    const key=selected.key;
    collapse();
    const button=Array.from(host.querySelectorAll(".fit-toggle")).find(b=>rowKey(b)===key);
    if(button) expand(button,false);
  }).observe(host,{childList:true,subtree:true});

  // Other estimate hints stay within the window, above the field whenever possible.
  const hint=document.createElement("div");
  hint.className="estimate-note";
  hint.setAttribute("role","tooltip");
  hint.id="estimateNote";
  hint.hidden=true;
  document.body.append(hint);
  let target=null, timer;
  function hide(){
    clearTimeout(timer);
    target=null;
    hint.hidden=true;
  }
  function show(e){
    const el=e.target.closest(".est-wrap [title],.est-wrap [data-estimate-note]");
    if(!el || el.closest(".fit-td")) {hide();return;}
    if(el===target)return;
    hide();
    if(el.hasAttribute("title")){
      el.dataset.estimateNote=el.title;
      el.removeAttribute("title");
      if(!el.hasAttribute("aria-description"))el.setAttribute("aria-description",el.dataset.estimateNote);
    }
    if(!el.dataset.estimateNote)return;
    target=el;
    timer=setTimeout(()=>{
      if(!el.isConnected || target!==el || document.querySelector("dialog[open],.modal-mask.open"))return hide();
      hint.textContent=el.dataset.estimateNote;
      hint.hidden=false;
      const box=el.getBoundingClientRect();
      const {width,height}=hint.getBoundingClientRect();
      const top=box.top-height-14;
      const y=top>=8 ? top : box.bottom+38;
      hint.style.left=Math.max(8,Math.min(innerWidth-width-8,box.left+(box.width-width)/2))+"px";
      hint.style.top=Math.max(8,Math.min(innerHeight-height-8,y))+"px";
    },e.type==="focusin"?0:250);
  }
  host.addEventListener("pointerover",show,true);
  host.addEventListener("focusin",show);
  host.addEventListener("pointerout",e=>{if(target&&!target.contains(e.relatedTarget))hide()});
  for(const type of ["scroll","resize","blur","pointerdown","focusout","keydown"])window.addEventListener(type,hide,true);

})();
