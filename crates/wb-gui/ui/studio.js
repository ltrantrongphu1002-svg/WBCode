const $ = id => document.getElementById(id);
const invoke = window.__TAURI__ && window.__TAURI__.core ? window.__TAURI__.core.invoke : null;
const state = {project:null,files:[],opened:{},active:null,view:"explorer"};
function esc(v){return String(v).replace(/[&<>"']/g,c=>({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"}[c]));}
function toast(message,error){const el=$("toast");el.textContent=message;el.style.borderColor=error?"#96585d":"#4a566e";el.classList.add("visible");clearTimeout(toast.timer);toast.timer=setTimeout(()=>el.classList.remove("visible"),2800);}
function ready(){if(!invoke){toast("Mở WB Studio desktop để truy cập file hệ thống.",true);return false;}return true;}
function status(s){$("statusText").textContent=s;}
function openDialog(){$("openDialog").showModal();}
$("openProjectBtn").onclick=openDialog;$("sidebarOpenBtn").onclick=openDialog;$("heroOpenBtn").onclick=openDialog;
$("heroSkillsBtn").onclick=()=>setView("skills");
$("openForm").addEventListener("submit",async e=>{if(e.submitter&&e.submitter.value==="cancel")return;e.preventDefault();const path=$("projectPath").value.trim();if(path)await openProject(path);});
async function openProject(path){if(!ready())return;status("Opening project…");try{const info=await invoke("open_project",{path});state.project=info;state.files=info.files;state.opened={};state.active=null;$("projectLabel").textContent=info.name+" · "+info.profile.scale.toUpperCase()+" · "+info.profile.recommended_roles+" roles";$("statusRoot").textContent=info.root;$("openDialog").close();renderExplorer();updateChatControls();welcome("Project opened. Select a source file.");status("Workspace ready");toast("Opened "+info.name);}catch(err){status("Open failed");toast(String(err),true);}}
function setView(view){state.view=view;document.querySelectorAll(".activity").forEach(b=>b.classList.toggle("active",b.dataset.view===view));const labels={explorer:"EXPLORER",search:"SEARCH",skills:"AGENT SKILLS",source:"SOURCE CONTROL"};$("sidebarTitle").textContent=labels[view]||"EXPLORER";if(view==="explorer")renderExplorer();else if(view==="skills")renderSkills();else if(view==="search")renderSearch();else renderSource();}
document.querySelectorAll(".activity").forEach(b=>b.onclick=()=>setView(b.dataset.view));
function icon(name){const ext=name.split(".").pop().toLowerCase();const icons={rs:"◈",js:"◉",ts:"◉",tsx:"◉",jsx:"◉",json:"{}",md:"M",html:"◇",css:"#",toml:"⚙",py:"●",yml:"⚙",yaml:"⚙"};return icons[ext]||"·";}
function renderExplorer(){if(!state.project){$("sidebarContent").innerHTML='<div class="welcome-card"><div class="welcome-icon">⌘</div><h3>Start with a project</h3><p>Open a local codebase to browse and edit files safely.</p><button id="sidebarOpen2" class="button button-primary">Open folder</button></div>';$("sidebarOpen2").onclick=openDialog;return;}let html="";state.files.forEach(file=>{const depth=file.path.split("/").length-1;const name=file.path.split("/").pop();html+='<div class="tree-row '+(state.active===file.path?"selected":"")+'" style="padding-left:'+(7+depth*12)+'px" data-path="'+esc(file.path)+'" data-dir="'+file.directory+'"><span class="tree-icon">'+(file.directory?"▸":icon(name))+'</span><span>'+esc(name)+'</span></div>';});$("sidebarContent").innerHTML='<div class="tree"><div class="tree-row"><span class="tree-icon">▾</span><b>'+esc(state.project.name.toUpperCase())+'</b></div>'+(html||'<div class="empty-state">No readable source files found.</div>')+'</div>';document.querySelectorAll(".tree-row[data-path]").forEach(row=>row.onclick=()=>{if(row.dataset.dir!=="true")openFile(row.dataset.path);});}
async function openFile(path){if(!ready())return;try{let item=state.opened[path];if(!item){const content=await invoke("read_file",{path});item={content:content,original:content};state.opened[path]=item;}state.active=path;renderEditor();renderExplorer();}catch(err){toast(String(err),true);}}
function renderEditor(){const item=state.opened[state.active];if(!item)return;const dirty=item.content!==item.original;const name=state.active.split("/").pop();$("tabs").innerHTML='<div class="editor-tab active"><span>'+icon(name)+'</span><span class="'+(dirty?"editor-title-unsaved":"")+'">'+esc(name)+'</span><span class="tab-close" id="closeTab">×</span></div>';$("closeTab").onclick=()=>{if(dirty&&!confirm("Discard unsaved changes?"))return;delete state.opened[state.active];state.active=Object.keys(state.opened)[0]||null;if(state.active)renderEditor();else welcome("Select a file from Explorer.");};$("breadcrumbs").textContent=state.active;$("savedIndicator").textContent=dirty?"● Unsaved changes":"● Saved";$("savedIndicator").className=dirty?"saved-indicator editor-unsaved":"saved-indicator";$("saveBtn").disabled=!dirty;$("editorView").innerHTML='<div class="editor-content"><div class="line-numbers" id="lineNumbers"></div><textarea class="code-editor" id="codeEditor" spellcheck="false" autocapitalize="off" autocomplete="off"></textarea></div>';$("codeEditor").value=item.content;const editor=$("codeEditor");const nums=$("lineNumbers");function lines(){nums.textContent=Array.from({length:Math.max(1,editor.value.split("\n").length)},(_,i)=>i+1).join("\n");}editor.addEventListener("input",()=>{item.content=editor.value;lines();const changed=item.content!==item.original;$("saveBtn").disabled=!changed;$("savedIndicator").textContent=changed?"● Unsaved changes":"● Saved";$("savedIndicator").className=changed?"saved-indicator editor-unsaved":"saved-indicator";});editor.addEventListener("scroll",()=>{nums.scrollTop=editor.scrollTop;});lines();editor.focus();}
function welcome(message){$("tabs").innerHTML='<div class="empty-tab">WB Code <span class="muted">&nbsp;/&nbsp; Welcome</span></div>';$("breadcrumbs").textContent=message;$("editorView").innerHTML='<div class="welcome-view"><div class="hero-mark">W</div><h1>'+(state.project?"Workspace ready.":"Build with focus.")+'</h1><p>'+esc(message)+'</p><div class="welcome-actions"><button id="welcomeOpen" class="button button-primary">'+(state.project?"Refresh files":"Open project")+'</button><button id="welcomeSkills" class="button button-secondary">Agent Skills</button></div></div>';$("welcomeOpen").onclick=()=>{if(state.project){void refresh();}else{openDialog();}};$("welcomeSkills").onclick=()=>setView("skills");$("saveBtn").disabled=true;}
async function saveFile(){if(!state.active||!ready())return;const item=state.opened[state.active];if(item.content===item.original)return;try{const result=await invoke("save_file",{path:state.active,expected:item.original,content:item.content});item.original=item.content;$("savedIndicator").textContent="● Saved";$("savedIndicator").className="saved-indicator";$("saveBtn").disabled=true;toast(result.message);status("Saved");}catch(err){toast("Save blocked: "+String(err),true);status("Save conflict — reload before retry");}}
$("saveBtn").onclick=saveFile;
async function refresh(){if(!ready())return;try{state.files=await invoke("list_files");renderExplorer();toast("Explorer refreshed");}catch(err){toast(String(err),true);}}
$("refreshBtn").onclick=refresh;
$("newFileBtn").onclick=()=>{if(!state.project){toast("Open a project first.",true);return;}$("newFileDialog").showModal();};
$("newFileForm").addEventListener("submit",async e=>{if(e.submitter&&e.submitter.value==="cancel")return;e.preventDefault();const path=$("newFilePath").value.trim();if(!path)return;try{await invoke("create_file",{path:path,content:""});$("newFileDialog").close();await refresh();await openFile(path);toast("File created");}catch(err){toast(String(err),true);}});
function renderSkills(){
 if(!state.project){$("sidebarContent").innerHTML='<div class="empty-state">Open a project to install skills under <code>.wb/skills</code>.</div>';return;}
 $("sidebarContent").innerHTML='<div class="skill-install"><label>SCAN A GITHUB SKILL FOLDER</label><input id="skillUrl" placeholder="github.com/owner/repo/tree/main/skills/name"><button id="installSkillBtn" class="button button-primary">⌕ Scan & review</button><div class="skill-scan-note">Downloads to memory first. Nothing is written until the security scan passes and you approve.</div></div><div id="skillScanReport" class="skill-scan-report" hidden></div><div class="section-label">INSTALLED IN THIS PROJECT</div><div id="skillList" class="empty-state">Loading skills…</div>';
 $("installSkillBtn").onclick=installSkill;loadSkills();
}
async function loadSkills(){
 if(!ready())return;
 try{
  const items=await invoke("skills_list");let html="";
  items.forEach(skill=>{html+='<div class="skill-card"><b>'+esc(skill.name)+(skill.valid?"":" ⚠")+'</b><p>'+esc(skill.description)+'</p><div class="skill-card-actions"><button class="button button-secondary" data-read="'+esc(skill.name)+'">Read</button><button class="button button-quiet" data-remove="'+esc(skill.name)+'">Remove</button></div></div>';});
  $("skillList").innerHTML=html||'<div class="empty-state">No skills installed yet.</div>';
  document.querySelectorAll("[data-read]").forEach(b=>b.onclick=()=>readSkill(b.dataset.read));
  document.querySelectorAll("[data-remove]").forEach(b=>b.onclick=()=>removeSkill(b.dataset.remove));
 }catch(err){$("skillList").textContent=String(err);}
}
function renderSkillScan(report){
 const panel=$("skillScanReport");panel.hidden=false;panel.replaceChildren();
 const title=document.createElement("b");title.className="scan-decision "+report.decision;title.textContent="Security decision: "+report.decision.toUpperCase();panel.appendChild(title);
 const identity=document.createElement("div");identity.className="scan-identity";
 identity.textContent=report.repository+"/"+report.source_path+" · commit "+report.revision.slice(0,12)+" · "+report.file_count+" files / "+report.total_bytes+" bytes";
 panel.appendChild(identity);
 if(report.findings.length){
  report.findings.forEach(finding=>{
   const row=document.createElement("div");row.className="scan-finding "+finding.severity;
   row.textContent="["+finding.severity.toUpperCase()+"] "+finding.path+":"+finding.line+" — "+finding.message;
   panel.appendChild(row);
  });
 }else{
  const clean=document.createElement("p");clean.textContent="No suspicious pattern matched the current static rules.";panel.appendChild(clean);
 }
 const disclaimer=document.createElement("p");disclaimer.className="scan-disclaimer";disclaimer.textContent=report.disclaimer;panel.appendChild(disclaimer);
}
async function installSkill(){
 const field=$("skillUrl");let source=field.value.trim();
 if(!source){toast("Paste a GitHub folder URL first.",true);return;}
 if(!source.startsWith("https://"))source="https://"+source;
 const button=$("installSkillBtn");button.disabled=true;button.textContent="Scanning bundle…";
 try{
  const report=await invoke("skills_scan",{source});
  renderSkillScan(report);
  if(report.decision==="blocked"){
   toast("Security Gate blocked this skill. It was not installed.",true);
   return;
  }
  const warning=report.findings.length?"\n\nFindings:\n"+report.findings.map(f=>"• "+f.severity+": "+f.path+":"+f.line+" — "+f.message).join("\n"):"";
  const approved=confirm(
   "Review this exact GitHub skill source before installing:\n"+
   report.repository+"/"+report.source_path+
   "\nCommit: "+report.revision+
   "\nDecision: "+report.decision+
   warning+
   "\n\n"+report.disclaimer+
   "\n\nNothing is installed unless you approve. Continue?"
  );
  if(!approved){toast("Skill scan complete; install cancelled.");return;}
  button.textContent="Installing pinned revision…";
  const installed=await invoke("skills_install",{
   source,
   expectedRevision:report.revision,
   allowReview:report.decision==="review"
  });
  if(installed.report.revision!==report.revision){
   throw new Error("Installed revision does not match the reviewed commit; remove it and scan again.");
  }
  toast("Installed "+installed.metadata.name+" after review.");
  await loadSkills();
 }catch(err){toast(String(err),true);}
 finally{button.disabled=false;button.textContent="⌕ Scan & review";}
}
async function readSkill(name){try{const body=await invoke("skills_read",{name:name});$("editorView").innerHTML='<div class="skill-detail"></div>';$("editorView").firstChild.textContent=body;$("breadcrumbs").textContent=".wb / skills / "+name+"/SKILL.md";$("tabs").innerHTML='<div class="editor-tab active">✧ '+esc(name)+'/SKILL.md</div>';$("saveBtn").disabled=true;state.active=null;}catch(err){toast(String(err),true);}}
async function removeSkill(name){if(!confirm("Remove skill "+name+" from this project?"))return;try{await invoke("skills_remove",{name:name});toast("Removed "+name);await loadSkills();}catch(err){toast(String(err),true);}}
function renderSearch(){
 if(!state.project){
  $("sidebarContent").innerHTML='<div class="empty-state">Open a project to build its offline search index.</div>';
  return;
 }
 $("sidebarContent").innerHTML='<div class="section-label">OFFLINE PROJECT INDEX</div><div class="search-controls"><input id="searchQuery" placeholder="Search symbols, APIs, files or docs…"><div class="search-button-row"><button id="localSearchBtn" class="button button-secondary">Search local</button><button id="rebuildIndexBtn" class="button button-quiet">Rebuild index</button></div><div class="section-label">SAFE WEB SEARCH</div><label class="offline-toggle"><input id="offlineSearchToggle" type="checkbox"> Offline: cached results only</label><button id="webSearchBtn" class="button button-primary">Search web</button></div><div id="searchStatus" class="search-status">Local search works without Wi-Fi. Web search requires a connection unless cached.</div><div id="searchResults" class="search-results"></div>';
 $("localSearchBtn").onclick=runLocalSearch;
 $("rebuildIndexBtn").onclick=rebuildLocalIndex;
 $("webSearchBtn").onclick=runSafeWebSearch;
 $("searchQuery").addEventListener("keydown",event=>{
  if(event.key==="Enter"){event.preventDefault();runLocalSearch();}
 });
}
function clearSearchResults(){const box=$("searchResults");box.replaceChildren();return box;}
function addSearchSection(parent,title){
 const heading=document.createElement("div");heading.className="section-label";heading.textContent=title;parent.appendChild(heading);return heading;
}
async function runLocalSearch(){
 if(!ready())return;
 const query=$("searchQuery").value.trim();if(!query){toast("Enter search terms first.",true);return;}
 const statusNode=$("searchStatus");statusNode.textContent="Searching local index…";
 const button=$("localSearchBtn");button.disabled=true;
 try{
  const results=await invoke("search_local",{query,limit:30});
  const panel=clearSearchResults();addSearchSection(panel,"LOCAL RESULTS · "+results.length);
  if(!results.length){const empty=document.createElement("p");empty.className="empty-state";empty.textContent="No local matches. Rebuild the index after adding or changing source files.";panel.appendChild(empty);}
  results.forEach(result=>{
   const card=document.createElement("div");card.className="local-search-result";
   const title=document.createElement("button");title.className="search-result-path";title.textContent=result.path;
   title.onclick=()=>openFile(result.path);
   const excerpt=document.createElement("p");excerpt.textContent=result.excerpt;
   const score=document.createElement("span");score.className="search-score";score.textContent="score "+result.score;
   card.append(title,score,excerpt);panel.appendChild(card);
  });
  statusNode.textContent="Local search complete. This index is stored in the current project.";
 }catch(error){statusNode.textContent=String(error);toast(String(error),true);}
 finally{button.disabled=false;}
}
async function rebuildLocalIndex(){
 if(!ready())return;
 const button=$("rebuildIndexBtn");button.disabled=true;button.textContent="Indexing…";
 $("searchStatus").textContent="Scanning bounded text/source files. Protected secret paths, symlinks and generated folders are skipped.";
 try{
  const info=await invoke("index_project");
  $("searchStatus").textContent="Indexed "+info.documents+" documents · "+info.bytes_indexed.toLocaleString()+" bytes"+(info.truncated?" · limit reached":"")+". Stored locally; works offline.";
  toast("Offline index rebuilt.");
 }catch(error){$("searchStatus").textContent=String(error);toast(String(error),true);}
 finally{button.disabled=false;button.textContent="Rebuild index";}
}
async function runSafeWebSearch(){
 if(!ready())return;
 const query=$("searchQuery").value.trim();if(!query){toast("Enter search terms first.",true);return;}
 const offline=$("offlineSearchToggle").checked;
 const button=$("webSearchBtn");button.disabled=true;button.textContent=offline?"Reading cache…":"Searching…";
 $("searchStatus").textContent=offline?"Reading only cached web results; no network request will be made.":"Searching one HTTPS provider. Result pages are not fetched automatically.";
 try{
  const response=await invoke("search_web",{query,offline});
  const panel=clearSearchResults();addSearchSection(panel,"WEB RESULTS · "+response.results.length);
  response.results.forEach(result=>{
   const card=document.createElement("div");card.className="web-search-result";
   const title=document.createElement("b");title.textContent=result.title;
   const snippet=document.createElement("p");snippet.textContent=result.snippet;
   const url=document.createElement("code");url.textContent=result.url;
   const copy=document.createElement("button");copy.className="button button-quiet";copy.textContent="Copy URL";
   copy.onclick=()=>{if(navigator.clipboard?.writeText){navigator.clipboard.writeText(result.url).then(()=>toast("URL copied.")).catch(()=>toast("Clipboard unavailable.",true));}else toast("Clipboard API unavailable.",true);};
   const source=document.createElement("span");source.className="search-score";source.textContent=result.source;
   card.append(title,source,snippet,url,copy);panel.appendChild(card);
  });
  $("searchStatus").textContent="Status: "+response.status+" · cache: "+(response.from_cache?"yes":"no")+" · stale: "+(response.stale?"yes":"no")+". Review URLs yourself before opening them.";
 }catch(error){$("searchStatus").textContent=String(error);toast(String(error),true);}
 finally{button.disabled=false;button.textContent="Search web";}
}
function renderSource(){$("sidebarContent").innerHTML='<div class="empty-state">Source control view is reserved for the local Git integration. This preview does not run Git commands.</div>';}
$("toggleBottomBtn").onclick=()=>{$("bottomPanel").classList.toggle("collapsed");$("toggleBottomBtn").textContent=$("bottomPanel").classList.contains("collapsed")?"⌃":"⌄";};
function fillQuickOpen(){const q=$("quickOpenInput").value.toLowerCase();const found=state.files.filter(f=>!f.directory&&f.path.toLowerCase().includes(q)).slice(0,30);$("quickOpenResults").innerHTML=found.map(f=>'<div class="quick-result" data-open="'+esc(f.path)+'">'+esc(f.path)+'</div>').join("");document.querySelectorAll("[data-open]").forEach(row=>row.onclick=()=>{$("quickOpenDialog").close();openFile(row.dataset.open);});}
$("quickOpenInput").oninput=fillQuickOpen;
document.addEventListener("keydown",e=>{if((e.ctrlKey||e.metaKey)&&e.key.toLowerCase()==="s"){e.preventDefault();saveFile();}if((e.ctrlKey||e.metaKey)&&e.key.toLowerCase()==="p"){e.preventDefault();if(!state.project){openDialog();return;}$("quickOpenDialog").showModal();$("quickOpenInput").value="";fillQuickOpen();}if((e.ctrlKey||e.metaKey)&&e.shiftKey&&e.key.toLowerCase()==="e")setView("explorer");});
status(invoke?"WB Studio desktop connected":"Preview mode — launch Tauri desktop for file access");

function updateChatControls(){
 const ready=Boolean(state.project&&state.model);
 $("chatInput").disabled=!ready;
 $("sendButton").disabled=!ready;
 $("implementButton").disabled=!ready;
 $("chatHint").textContent=state.model
  ? (state.project?"Local model ready · project context active":"Open a project to enable coding chat")
  : "One local GGUF model · No cloud inference";
 const badge=document.querySelector(".model-state");
 if(badge)badge.textContent=state.model?"LOCAL · READY":"LOCAL · NOT LOADED";
}
async function loadLocalModel(){
 if(!ready())return;
 const path=$("modelPath").value.trim();
 if(!path){toast("Enter the full path to a GGUF model.",true);return;}
 const button=$("loadModelBtn");button.disabled=true;button.textContent="Loading model…";
 state.model=null;updateChatControls();
 $("modelInfo").textContent="Unloading any previous model, then loading one GGUF on CPU. Memory preflight is active…";
 status("Loading local model…");
 try{
  const info=await invoke("load_model",{
   path,
   contextTokens:Number($("modelContext").value)||0,
   threads:Number($("modelThreads").value)||0,
   threadsBatch:Number($("modelThreadsBatch").value)||0,
   memoryBudgetMib:Number($("modelMemory").value)||0
  });
  state.model=info;
  $("modelInfo").textContent=info.parameters.toLocaleString()+" parameters · "+info.layers+" layers · "+info.context_tokens+" tokens · CPU "+info.cpu_threads+" gen / "+info.cpu_threads_batch+" batch · weights "+formatBytes(info.weight_bytes);
  $("modelPath").value=info.path;
  updateChatControls();status("Local model ready");toast("Loaded one local model");
 }catch(error){
  state.model=null;updateChatControls();
  $("modelInfo").textContent=String(error);status("Model load failed");toast(String(error),true);
 }finally{button.disabled=false;button.textContent=state.model?"Reload local model":"Load local model · CPU";}
}

async function implementTask(){
 if(!state.project||!state.model){toast("Open a project and load a local model first.",true);return;}
 const task=$("chatInput").value.trim();if(!task)return;
 const requestId=crypto.randomUUID();
 const agentCount=Number($("agentCount").value);
 const configuredTokens=Math.max(64,Math.min(2048,Number($("chatMaxTokens").value)||512));
 const agentTokens=Math.max(64,Math.min(2048,configuredTokens));
 $("chatMessages").querySelector(".assistant-placeholder")?.remove();
 addChatMessage("user","Implement: "+task);
 const progress=document.createElement("div");progress.className="agent-progress";
 const heading=document.createElement("b");heading.textContent="Coding workflow · queued on the single local model";progress.appendChild(heading);
 const log=document.createElement("pre");log.textContent="Waiting for Architect / Analyst / Implementer / Reviewer / Verifier…";progress.appendChild(log);
 $("chatMessages").appendChild(progress);
 state.agentNodes={};state.currentRequest=requestId;state.currentAssistantNode=null;
 $("chatInput").value="";$("sendButton").disabled=true;$("implementButton").disabled=true;
 $("loadModelBtn").disabled=true;status("Coding workflow running…");
 try{
  const preview=await invoke("implement_task",{
   task,requestId,agentCount,agentTokens,editTokens:2048
  });
  state.pendingPreview=preview.request_id;
  heading.textContent="Preview ready · "+preview.files.length+" file(s)";
  const roles=preview.roles.join(" → ");
  log.textContent+=(log.textContent?"\n\n":"")+"Completed roles: "+roles;
  if(!preview.files.length){
   log.textContent+="\nThe model proposed no file changes. Review the workflow output above before refining the task.";
   state.pendingPreview=null;toast("No safe file edits were proposed.");
  }else{
   showEditReview(preview);
  }
  status("Implementation preview ready");
 }catch(error){
  heading.textContent="Implementation failed";
  log.textContent+="\n"+String(error);
  status("Implementation failed");toast(String(error),true);
 }finally{
  $("sendButton").disabled=!Boolean(state.project&&state.model);
  $("implementButton").disabled=!Boolean(state.project&&state.model);
  $("loadModelBtn").disabled=false;
  state.currentRequest=null;state.agentNodes={};
 }
}
function showEditReview(preview){
 $("reviewSummary").textContent=preview.summary||"WB Code proposed the following guarded edits.";
 $("reviewRoles").textContent="Sequential single-model roles: "+preview.roles.join(" · ");
 const container=$("reviewFiles");container.replaceChildren();
 preview.files.forEach((file,index)=>{
  const details=document.createElement("details");details.className="review-file";details.open=index===0;
  const summary=document.createElement("summary");summary.textContent=file.path;
  const kind=document.createElement("span");kind.textContent=file.operation.toUpperCase()+" · "+file.before_bytes+" → "+file.after_bytes+" bytes";summary.appendChild(kind);
  const diff=document.createElement("div");diff.className="review-diff";
  const before=document.createElement("section");const beforeTitle=document.createElement("h4");beforeTitle.textContent="BEFORE";const beforeText=document.createElement("pre");beforeText.textContent=file.before;before.append(beforeTitle,beforeText);
  const after=document.createElement("section");const afterTitle=document.createElement("h4");afterTitle.textContent="AFTER";const afterText=document.createElement("pre");afterText.textContent=file.after;after.append(afterTitle,afterText);
  diff.append(before,after);details.append(summary,diff);container.appendChild(details);
 });
 $("applyImplementationBtn").disabled=preview.files.length===0;
 $("editReviewDialog").showModal();
}
async function applyImplementation(){
 const requestId=state.pendingPreview;if(!requestId)return;
 const button=$("applyImplementationBtn");button.disabled=true;button.textContent="Applying…";
 try{
  const files=await invoke("apply_implementation",{requestId});
  $("editReviewDialog").close();state.pendingPreview=null;
  await refresh();
  toast("Applied "+files.length+" file edit(s).");
  status("Approved changes applied");
 }catch(error){
  toast(String(error),true);status("Apply conflict or error");
 }finally{button.disabled=false;button.textContent="Apply changes";}
}
async function cancelImplementation(){
 const requestId=state.pendingPreview;
 if(requestId&&invoke){try{await invoke("cancel_implementation",{requestId});}catch(error){toast(String(error),true);}}
 state.pendingPreview=null;$("editReviewDialog").close();
}
$("implementButton").onclick=implementTask;
$("applyImplementationBtn").onclick=applyImplementation;
$("cancelImplementationBtn").onclick=cancelImplementation;
$("closeReviewBtn").onclick=cancelImplementation;

function formatBytes(bytes){
 const units=["B","KB","MB","GB","TB"];let value=Number(bytes)||0,index=0;
 while(value>=1024&&index<units.length-1){value/=1024;index++;}
 return value.toFixed(index===0?0:1)+" "+units[index];
}
$("loadModelBtn").onclick=loadLocalModel;
function addChatMessage(role,text){
 const node=document.createElement("div");node.className="chat-message "+role;node.textContent=text||"";
 $("chatMessages").appendChild(node);node.scrollIntoView({block:"nearest"});
 return node;
}
async function sendChat(){
 if(!state.project||!state.model){toast("Open a project and load a local model first.",true);return;}
 const prompt=$("chatInput").value.trim();if(!prompt)return;
 const maxTokens=Math.max(32,Math.min(8192,Number($("chatMaxTokens").value)||1024));
 const requestId=crypto.randomUUID();
 $("chatMessages").querySelector(".assistant-placeholder")?.remove();
 addChatMessage("user",prompt);
 const responseNode=addChatMessage("assistant","");
 const meta=document.createElement("div");meta.className="chat-meta";meta.textContent="Generating with the local model…";$("chatMessages").appendChild(meta);
 state.currentRequest=requestId;state.currentAssistantNode=responseNode;
 $("chatInput").value="";$("sendButton").disabled=true;status("Generating response…");
 try{
  const result=await invoke("chat",{prompt,requestId,maxTokens,temperature:0.2});
  if(state.currentRequest===requestId){
   meta.textContent=result.generated_tokens+" tokens · "+result.tokens_per_second.toFixed(2)+" tokens/s · "+(result.elapsed_ms/1000).toFixed(1)+"s";
   if(!responseNode.textContent.trim())responseNode.textContent="(No text returned.)";
  }
  status("Ready");
 }catch(error){
  responseNode.classList.add("error");responseNode.textContent+=(responseNode.textContent?"\n\n":"")+String(error);
  meta.textContent="Request failed";status("Chat failed");
 }finally{
  $("sendButton").disabled=!Boolean(state.project&&state.model);
  $("implementButton").disabled=!Boolean(state.project&&state.model);
  state.currentRequest=null;state.currentAssistantNode=null;
 }
}
$("sendButton").onclick=sendChat;
$("chatInput").addEventListener("keydown",event=>{
 if(event.key==="Enter"&&!event.shiftKey){event.preventDefault();sendChat();}
});
if(window.__TAURI__&&window.__TAURI__.event&&window.__TAURI__.event.listen){
 window.__TAURI__.event.listen("wb-agent-token",event=>{
  const payload=event.payload||{};
  if(payload.request_id!==state.currentRequest)return;
  let entry=state.agentNodes[payload.role];
  if(!entry){
   const container=document.createElement("div");container.className="agent-progress";
   const title=document.createElement("b");title.textContent=payload.role;
   const output=document.createElement("pre");container.append(title,output);
   $("chatMessages").appendChild(container);entry={container,output};state.agentNodes[payload.role]=entry;
  }
  entry.output.textContent+=payload.text||"";
  $("chatMessages").scrollTop=$("chatMessages").scrollHeight;
 });
 window.__TAURI__.event.listen("wb-model-token",event=>{
  const payload=event.payload||{};
  if(payload.request_id===state.currentRequest&&state.currentAssistantNode){
   state.currentAssistantNode.textContent+=payload.text||"";
   $("chatMessages").scrollTop=$("chatMessages").scrollHeight;
  }
 });
}
updateChatControls();
