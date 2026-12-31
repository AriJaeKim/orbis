
(() => {
 const sel='button,a[href],input:not([type=hidden]),select,textarea,summary,[role=button],[role=switch],[role=tab],[role=checkbox],[role=radio],[tabindex="0"]';
 const tip=document.createElement("div");tip.id="fwControlTip";tip.setAttribute("popover","manual");tip.setAttribute("role","tooltip");document.body.append(tip);
 const actions={approve:"Approve this request.",deny:"Deny this request.",recommended:"Record the recommended decision for this request.","toggle-read":"Change whether this item is marked as read."};
 const ids={fwFullEdit:"Turn on or off dragging to reorder items inside dashboard cards.",orchExpand:"Expand Main Chat to fill the page, or dock it again.",
  orchBack:"Close Main Chat and return to the dashboard.",openSettingsBtn:"Open Fleet Watch settings.",
  orchSuggestBtn:"Show suggested prompts.",orchDelegate:"Choose how to delegate this task."};
 function labelText(lbl){
   if(!lbl)return "";
   if(!lbl.childNodes)return (lbl.textContent||"").trim().replace(/\s+/g," ");
   const parts=[];
   for(const n of lbl.childNodes){
     if(n.nodeType===3)parts.push(n.nodeValue);
     else if(n.nodeType===1&&!n.matches?.("select,option,optgroup,textarea,input,button,output"))parts.push(labelText(n));
   }
   return parts.join(" ").trim().replace(/\s+/g," ");
 }
 function describe(e){
   if(ids[e.id])return ids[e.id];
   if(e.dataset.inboxAction)return actions[e.dataset.inboxAction];
   const existing=e.getAttribute("title");if(existing)return existing;
   const lbl=labelText(e.labels?.[0]);
   const name=(e.getAttribute("aria-label")||lbl||e.getAttribute("placeholder")||e.textContent||e.name||e.id||"").trim().replace(/\s+/g," ").slice(0,140);
   if(e.matches("select"))return "Choose "+((e.getAttribute("aria-label")||lbl||"an option").trim().replace(/\s+/g," "))+".";
   if(e.matches("input[type=checkbox],[role=switch]"))return "Turn "+(name||"this setting")+" on or off.";
   if(e.matches("summary"))return "Show or hide "+(name||"details")+".";
   if(e.matches("[role=tab],a[href]"))return "Open "+(name||"this view")+".";
   return name || "Activate this control.";
 }
 const MUTATION_BATCH_MS=60;
 const add=e=>{if(e.matches(sel)){const t=describe(e);if(t && e.title!==t)e.title=t;}};
 function scan(root){if(!root||root.nodeType!==1||!root.isConnected)return;add(root);root.querySelectorAll(sel).forEach(add);}
 scan(document.body);
 const pendingScanRoots=new Set();
 let scanBatchTimer=0,scanBatchRaf=0;
 function flushPendingScans(){
  scanBatchRaf=0;
  if(!pendingScanRoots.size)return;
  const batch=Array.from(pendingScanRoots);
  pendingScanRoots.clear();
  for(let i=0;i<batch.length;i++)scan(batch[i]);
 }
 function scheduleScanFlush(){
  if(scanBatchTimer||scanBatchRaf)return;
  scanBatchTimer=setTimeout(()=>{
   scanBatchTimer=0;
   scanBatchRaf=requestAnimationFrame(flushPendingScans);
  },MUTATION_BATCH_MS);
 }
 new MutationObserver(ms=>{
  let added=false;
  for(let i=0;i<ms.length;i++){
   const nodes=ms[i].addedNodes;
   for(let j=0;j<nodes.length;j++){
    if(nodes[j].nodeType===1){pendingScanRoots.add(nodes[j]);added=true;}
   }
  }
  if(added)scheduleScanFlush();
 }).observe(document.body,{childList:true,subtree:true});
 let active,timer;
 const HOVER_TOOLTIP_DELAY_MS=600;
 function hide(){if (timer && typeof clearTimeout === "function") clearTimeout(timer);timer=0;if(!active)return;try{if(tip.matches(":popover-open"))tip.hidePopover();}catch(_){}active=null;}
 function show(e, immediate) {
  if (!e || active === e) return;
  hide();
  active = e;
  const renderTip = () => {
   if (!e.isConnected || active !== e) return hide();
   tip.textContent = describe(e);
   try { tip.showPopover(); } catch (_) {}
   const r = e.getBoundingClientRect(), b = tip.getBoundingClientRect();
   tip.style.left = Math.max(6, Math.min(innerWidth - b.width - 6, r.left + (r.width - b.width) / 2)) + "px";
   const pill = e.id === "orchDraft" && document.getElementById("orchPipelineTogglePill")?.getBoundingClientRect();
   const top = pill?.height ? Math.min(r.top, pill.top) : r.top;
   tip.style.top = Math.max(6, Math.min(innerHeight - b.height - 6,
    top > b.height + 10 ? top - b.height - 6 : r.bottom + 6)) + "px";
  };
  if (immediate) { renderTip(); } else { timer = setTimeout(renderTip, HOVER_TOOLTIP_DELAY_MS); }
 }
 document.addEventListener("pointerover",e=>{if(e.pointerType==="touch")return;const c=e.target.closest(sel);if(c)show(c,false);else hide();});
 document.addEventListener("pointerout", e => {
  if (e.pointerType === "touch" || !active) return;
  const rel = e.relatedTarget;
  if (!rel || !active.contains(rel)) {
   const nextCtrl = rel && rel.closest ? rel.closest(sel) : null;
   if (nextCtrl !== active) hide();
  }
 });
 document.addEventListener("mouseleave",hide);
 document.addEventListener("focusin",e=>{if(e.target.matches(sel)&&e.target.matches(":focus-visible"))show(e.target,true);});
 document.addEventListener("focusout", hide);
 document.addEventListener("pointerdown", hide, true);
 document.addEventListener("scroll", hide, {capture: true, passive: true});
 window.addEventListener("resize", hide, {passive: true});
})();
