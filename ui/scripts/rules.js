// The manual is bundled locally, independent from pricing or account access.
(() => {
  const rules = window.LQ_RULES;
  const dialog = document.createElement("dialog");
  dialog.id="ruleDialog";
  dialog.setAttribute("aria-labelledby","ruleTitle");
  dialog.innerHTML='<header><strong id="ruleTitle">计算说明</strong><small id="ruleVer">LiquidQuota</small><button type="button" aria-label="关闭计算说明" autofocus>关闭</button></header>'+
    '<div class="rule-layout"><nav aria-label="说明章节">'+rules.labels.map((label,i)=>'<button type="button" data-chapter="'+i+'">'+label+'</button>').join("")+
    '</nav><div class="rule-content" tabindex="0">'+rules.html+'</div></div>';
  document.body.append(dialog);
  window.__TAURI__?.app?.getVersion?.().then((v)=>{
    const el=dialog.querySelector("#ruleVer");
    if(el && v) el.textContent="LiquidQuota v"+String(v).replace(/^v/i,"");
  }).catch(()=>{});
  const sections=Array.from(dialog.querySelectorAll("article"));
  // Keep the maintenance index in the Markdown source, away from the user guide.
  const examples=[
    ["回落会算两次吗？","已用从 10% 升到 13%，回到 12%，再升到 15%，只计 3 + 2 = 5 个百分点。余额始终按最新读数显示。"],
    ["预计还能用多久？","剩余 30%，每小时用 5 个百分点，约能用 6 小时。若 2 小时后就重置，界面会提示先重置。"],
    ["调用和轮次为什么不同？","一次提问可能触发多次模型调用。推理已包含在输出里。缺价的调用计入用量，金额只合计有价格的部分。"],
    ["满池金额怎么算？","假设消耗 2 个百分点的调用按 API 单价折算为 1 美元，按相同比例推算，满池约值 50 美元。实际估算还会降低旧样本的权重。"],
    ["95% 吻合度代表什么？","它衡量模型对已知样本的解释程度。要判断下一次估算可能差多少，点表格中的拟合度，查看回测误差。"],
    ["预计剩余怎么算？","按最近的模型和缓存习惯估出满池能用 100 万 Token，若已用 34%，预计还可用 66 万。两道额度限制同时存在时，取较少的剩余量。"],
    ["为何有读数却还在采集？","一次刷新未必产生一次校准。先找到同一窗口的有效变化，再配对这段时间里的调用。只上报周额度时只估 7d。"],
    ["同步费率会改写历史吗？","价格变化后分开计算。旧日金额沿用已保存的价格版本。切换显示币种只改变换算结果。"],
    ["重新打开会丢记录吗？","已保存的校准记录和日容量快照保留在本机。当天的数字随新样本更新，旧日优先读取已归档的快照。"]
  ];
  sections.forEach((section,i)=>{
    const [title,example]=examples[i];
    section.querySelector(":scope > p")?.remove();
    if(i===8) {
      section.querySelector("h2").textContent="记录与留存";
      section.querySelectorAll("details")[1]?.remove();
    }
    section.querySelector("h2").insertAdjacentHTML("afterend",'<div class="rule-example"><strong>'+title+'</strong><p>'+example+'</p></div>');
  });
  const nav=Array.from(dialog.querySelectorAll("nav button"));
  nav[8].textContent="记录与留存";
  const content=dialog.querySelector(".rule-content");
  const show=(index,topic)=>{
    sections.forEach((el,i)=>{el.hidden=i!==index;nav[i].setAttribute("aria-pressed",String(index===i))});
    nav[index].scrollIntoView({block:"nearest",inline:"nearest"});
    const article=sections[index];
    const chosen=Array.from(article.querySelectorAll("details")).find(d=>d.querySelector("summary").textContent.includes(topic));
    article.querySelectorAll("details").forEach(d=>d.open=d===chosen);
    content.scrollTop=0;
    if (chosen) {
      const first=article.querySelector("details");
      if(first!==chosen) article.insertBefore(chosen,first);
    }
  };
  nav.forEach((b,i)=>b.onclick=()=>show(i));
  dialog.querySelector("header button").onclick=()=>dialog.close();
  dialog.onclick=e=>{
    if(e.target!==dialog)return;
    const r=dialog.getBoundingClientRect();
    if(e.clientX<r.left||e.clientX>r.right||e.clientY<r.top||e.clientY>r.bottom)dialog.close();
  };
  window.addEventListener("keydown",e=>{
    if(dialog.open && e.key==="Escape"){e.preventDefault();e.stopImmediatePropagation();dialog.close()}
  },true);
  document.addEventListener("click",e=>{
    const source=e.target.closest("[data-rules]");
    if(!source)return;
    let index=Number(source.dataset.rules), topic;
    if(source.dataset.rules==="auto"){
      if(activeTab==="models" || activeTab==="flow") index=2;
      else if(activePool==="wb" || activePool==="gem") index=7;
      else index=activePool==="codex"?6:3;
      if(index===7 && activePool==="wb")topic="WorkBuddy";
      else if(index===7 && activePool==="gem")topic="Gemini Web";
      else if(activeTab==="history" && index===3)topic="联动与历史";
    }
    if(!dialog.open)dialog.showModal();
    show(index,topic);
  });
})();
