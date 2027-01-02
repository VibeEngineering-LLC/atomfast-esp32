"use strict";
(()=>{
 const $=id=>document.getElementById(id);
 const network=$("network"),save=$("save"),result=$("result");
 if(location.origin!=="http://192.168.4.1"||window.top!==window.self)return;
 let pending=Promise.resolve(),reading;
 function request(path,options={}){
   const t=ticket;
   async function send(){
     if(t!==ticket)throw 0;
     return perform(path,options);
   }
   const response=pending.then(send);
   pending=response.catch(()=>{});
   return response;
 }
 async function perform(path,options){
   const ctl=new AbortController(),timer=setTimeout(()=>ctl.abort(),path.startsWith("/api/v1/history?")?185000:15000);
   if(!options.method)reading=ctl;
   try{
     const res=await fetch(path,{...options,
        credentials:"omit",cache:"no-store",redirect:"error",mode:"same-origin",referrerPolicy:"same-origin",signal:ctl.signal});
     if(!res.ok)throw res.status;
     const data=await res.json();
     if(!data||data.ok===false)throw 0;
     return data;
   }finally{clearTimeout(timer);if(reading===ctl)reading=null}
 }
function isNum(v) { return typeof v === 'number' && isFinite(v); }
function sparkPath(vals, w, h, pad) {
  if (!isNum(w) || !isNum(h)) { return ''; }
  if (!isNum(pad) || pad < 0) { pad = 2; }
  var arr = [];
  if (vals && typeof vals === 'object' && vals.length) {
    for (var i = 0; i < vals.length; i++) {
      if (isNum(vals[i])) { arr.push(vals[i]); }
    }
  }
  if (arr.length === 0) { return ''; }
  var min = arr[0];
  var max = arr[0];
  for (var j = 1; j < arr.length; j++) {
    if (arr[j] < min) { min = arr[j]; }
    if (arr[j] > max) { max = arr[j]; }
  }
  var range = max - min;
  var midY = (h / 2).toFixed(1);
  var parts = [];
  for (var k = 0; k < arr.length; k++) {
    var x;
    if (arr.length === 1) { x = w / 2; }
    else { x = pad + (w - 2 * pad) * (k / (arr.length - 1)); }
    var y;
    if (range === 0) { y = h / 2; }
    else { y = (h - pad) - (h - 2 * pad) * ((arr[k] - min) / range); }
    var cmd = (k === 0) ? 'M' : 'L';
    parts.push(cmd + x.toFixed(1) + ' ' + y.toFixed(1));
  }
  return parts.join(' ');
}
function yToPx(v, min, max, top, height) {
        if (max <= min) return top + height / 2;
        return top + height * (1 - (v - min) / (max - min));
    }

    function xToPx(t, t0, t1, left, width) {
        if (t1 <= t0) return left;
        return left + width * (t - t0) / (t1 - t0);
    }

    
function integer(value, min, max) {
  return Number.isInteger(value) && value >= min && value <= max;
}

function nonnegative(value) {
  return Number.isFinite(value) && value >= 0;
}

function validSample(r) {
  return integer(r.flags, 0, 255) &&
    nonnegative(r.dose_msv) && nonnegative(r.doserate_usvh) &&
    integer(r.pulses_2s, 0, 65535) && nonnegative(r.cps) &&
    (r.battery === null || integer(r.battery, 0, 100)) &&
    integer(r.temp_c, -128, 127);
}

function freshness(status, elapsedMs, reachable) {
  const record = status?.bound === true && status.sample_matches === true
    ? status.ble_last_rec : null;
  const age = integer(record?.age_ms, 0, Number.MAX_SAFE_INTEGER) && nonnegative(elapsedMs)
    ? record.age_ms + elapsedMs : null;
  const ageMs = age !== null && age <= Number.MAX_SAFE_INTEGER ? age : null;

  let state;
  if (reachable !== true) state = "offline";
  else if (status?.bound === false) state = "unbound";
  else if (status?.bound !== true) state = "waiting";
  else if (status.ble_connected === false) state = "missing";
  else if (status.ble_connected !== true || !record || !validSample(record)) state = "waiting";
  else if (status.ble_stale !== false || ageMs === null || ageMs >= 6000) state = "stale";
  else state = "live";

  return { state, ageMs, sample: state === "live" ? record : null };
}

// The cursor belongs to the complete key group, including gaps without readings.
const check=ok=>{if(!ok)throw Error("Проверка истории не пройдена. Обновите страницу.")};
const uint=v=>typeof v==="string"&&/^(0|[1-9][0-9]{0,19})$/.test(v)&&BigInt(v)<=18446744073709551615n;
const id=r=>[r.seq,r.stream,r.instance].join(".");
const cmp=(a,b)=>a===b?0:a>b?1:-1;
function compare(a,b){
  return cmp(BigInt(a.seq),BigInt(b.seq))||cmp(BigInt(a.stream),BigInt(b.stream))||cmp(a.instance,b.instance);
}
function validatePage(data,root,before){
  check(uint(data.root)&&data.root!=="0"&&(root==="0"||data.root===root));
  check([data.rows,data.detached,data.gaps,data.details].every(Array.isArray)&&typeof data.incomplete==="boolean");
  const keys=new Set();
  let previous;
  if(before!=="0"){
    const [seq,stream,instance]=before.split(".");
    previous={seq,stream,instance};
  }
  check(data.details.length<=64);
  for(const k of data.details){
    check(uint(k.stream)&&+k.stream>0&&+k.stream<=4294967295&&uint(k.seq)&&k.seq!=="0"&&
      typeof k.instance==="string"&&/^[a-f0-9]{48}$/.test(k.instance)&&typeof k.more==="boolean");
    check(!previous||compare(previous,k)>0);
    keys.add(id(k));
    previous=k;
  }
  check(data.next===null||(keys.size===64&&data.next===id(previous)));
  const seen=new Set();
  for(const r of [...data.rows,...data.detached]){
    check(keys.has(id(r))&&!seen.has(id(r))&&r.kind===1&&Number.isInteger(r.revision)&&r.revision>0);
    check([r.boot,r.source,r.session,r.mono_us,r.order].every(uint)&&typeof r.slot==="string"&&/^[0-9a-f]{384}$/.test(r.slot));
    check(r.time_quality==="unknown"?r.utc_us===null:
      ["rtc","ntp","derived","browser"].includes(r.time_quality)&&typeof r.utc_us==="string"&&
      /^-?(0|[1-9][0-9]{0,18})$/.test(r.utc_us)&&Math.abs(Number(r.utc_us)/1000)<=8640000000000000);
    check([r.flags,r.rate_usvh,r.dose_msv,r.cps,r.pulses_2s,r.temp_c].every(Number.isFinite)&&
      (r.battery_pct===null||Number.isFinite(r.battery_pct)));
    seen.add(id(r));
  }
  for(const gap of data.gaps){
    const k=id({...gap,seq:gap.first});
    check(keys.has(k)&&gap.first===gap.last&&["version","registration"].includes(gap.scope));
    seen.add(k);
  }
  check(seen.size===keys.size);
}
function series(rows,utc){
  const groups=new Map();
  for(const r of rows){
    if(utc&&r.utc_us===null)continue;
    const name="Источник "+r.source+" · поток "+r.stream+(utc?" · UTC":" · запуск "+r.boot)+" · "+r.instance;
    if(!groups.has(name))groups.set(name,[]);
    groups.get(name).push(r);
  }
  for(const group of groups.values())group.sort((a,b)=>cmp(BigInt(a.order),BigInt(b.order)));
  return groups;
}
function connected(a,b,utc){
  if(!a||a.instance!==b.instance||a.stream!==b.stream||a.boot!==b.boot||a.source!==b.source||
    a.session!==b.session||BigInt(a.seq)+1n!==BigInt(b.seq))return false;
  const near=(x,y)=>BigInt(y)>BigInt(x)&&BigInt(y)-BigInt(x)<3000000n;
  return near(a.mono_us,b.mono_us)&&(!utc||near(a.utc_us,b.utc_us));
}
function historyCsv(rows,incomplete){
  const fields=["instance","stream","kind","seq","revision","source","boot","session","order","mono_us","utc_us","time_quality",
    "flags","dose_msv","rate_usvh","cps","pulses_2s","battery_pct","temp_c","slot"];
  const lines=[["format",...fields,"projection","history_complete"].join(",")];
  for(const r of rows)lines.push(["F1-history-1",...fields.map(k=>r[k]??""),r.projection??"continuous",incomplete?0:1].join(","));
  return lines.join("\r\n")+"\r\n";
}

const put=(k,v)=>{$(k).textContent=v};
const num=v=>Number.isFinite(v)?v.toLocaleString("ru-RU",{maximumSignificantDigits:6}):"—";
const nat=n=>Number.isSafeInteger(n)&&n>=0;
const valid=ok=>{if(!ok)throw Error("Некорректные данные")};
const phases={RUN:"Идёт замер",WAIT:"Ожидание",ABSENT:"Нет связи",PAUSED:"Пауза",FULL:"Журнал заполнен",STOPPED:"Остановлен",COMPLETE:"Завершён",INTERRUPTED:"Прерван"};
let ticket=0,timer,expiry,mode="",batch=null,trail=[],groups=new Map(),attempts=[],runId=0;
function lockTabs(v){for(const k of ["toWifi","toMeasure","toHistory"])$(k).disabled=v}
function switchView(tab){
  reading?.abort();clearTimeout(scanTimer);
  ticket++;mode=tab;
  clearTimeout(timer);clearTimeout(expiry);
  network.hidden=tab!=="wifi";
  $("history").hidden=tab!=="history";$("measure").hidden=tab!=="measure";
  for(const [k,t] of [["toWifi","wifi"],["toMeasure","measure"],["toHistory","history"]]){
    $(k).setAttribute("aria-pressed",String(tab===t));
  }
  if(tab!=="wifi")$("pass").value="";
  put("result","");trail=[];clearHistory();clearResults();
  live(null,"Чтение прибора…");
  if(tab==="wifi")setup(ticket);
  if(tab==="measure"){poll(ticket);loadRuns()}
  if(tab==="history")loadPage([]);
}
for(const [k,t] of [["toWifi","wifi"],["toMeasure","measure"],["toHistory","history"]]){
  $(k).onclick=()=>{if(!$(k).disabled&&mode!==t)switchView(t)};
}
function explainRead(e){
  if(e===401||e===403)return "Подключитесь к сети шлюза и обновите страницу.";
  if(e===409)return "Срез изменился. Нажмите «Последние».";
  return e instanceof Error&&e.message==="Некорректные данные"?"Некорректные данные шлюза.":"Данные недоступны. Повторите запрос.";
}
function live(r,status){
  put("mbTitle","Мощность дозы");put("mbSub",status);
  put("mbRate",num(r?.doserate_usvh));put("mbCounts",num(r?.pulses_2s));
  put("mbCps",num(r?.cps));put("mbDose",num(r?.dose_msv));
  put("extra",r?"Заряд "+(r.battery===null?"неизвестен":r.battery+" %")+" · "+r.temp_c+" °C":"");
}
async function poll(t){
  if(t!==ticket||document.hidden)return;
  const start=performance.now();
  try{
    const data=await request("/api/live");
    if(t!==ticket)return;
    const f=freshness(data,performance.now()-start,true);
    clearTimeout(expiry);
    if(f.sample){
      valid(f.sample.pulses_2s===2*f.sample.cps);
      live(f.sample,"Приём · обновление каждые 2 с");
      expiry=setTimeout(()=>{if(t===ticket)live(null,"Данные устарели")},6000-f.ageMs);
    }else live(null,({unbound:"Прибор не выбран",missing:"Нет связи с прибором",waiting:"Ожидание корректного пакета",stale:"Данные устарели"})[f.state]);
  }catch(e){if(t===ticket)live(null,explainRead(e))}
  if(t===ticket)timer=setTimeout(()=>poll(t),2000);
}
document.addEventListener("visibilitychange",()=>{
  if(mode==="measure"){
    if(document.hidden){ticket++;clearTimeout(timer);clearTimeout(expiry);live(null,"Приостановлено")}
    else switchView("measure");
  }
});
function row(id,fields,bad=false){
  const tr=$(id).insertRow();if(bad)tr.className="msbad";
  for(const item of fields)tr.insertCell().textContent=item;
}
function download(name,content){
  const a=document.createElement("a");
  a.href=URL.createObjectURL(new Blob([content],{type:"text/csv;charset=utf-8"}));
  a.download=name;document.body.append(a);a.click();a.remove();
  setTimeout(()=>URL.revokeObjectURL(a.href),30000);
}
function clearResults(){
  attempts=[];runId=0;
  $("msRun").replaceChildren();$("attempts").replaceChildren();
  $("results").hidden=true;$("refresh").disabled=false;
  $("mbSparkPath").setAttribute("d","");
  for(const k of ["msSum","msRunInfo","msPlotNote","phase"])put(k,"");
}
async function loadRuns(selected){
  const t=ticket;clearResults();
  $("refresh").disabled=true;put("phase","Чтение запусков…");
  try{
    const data=await request("/api/meas");
    if(t!==ticket)return;
    valid(data.ok===true&&nat(data.active_id)&&Array.isArray(data.runs)&&data.runs.every(r=>
      nat(r.id)&&r.id>0&&nat(r.res_n)&&(!r.state||Object.hasOwn(phases,r.state))));
    const active=data.runs.find(r=>r.id===data.active_id);
    valid(!data.active_id||active);
    if(!data.runs.length){put("phase","Замеров пока нет.");return}
    const phase=active?"№ "+active.id+" · "+phases[active.state]+" · "+num(active.usv_h)+" мкЗв/ч":"Нет активного замера";
    put("phase",phase);
    const run=data.runs.find(r=>r.id===selected)||active||data.runs.at(-1);
    const reply=await request("/api/meas/results?id="+run.id+"&limit=200");
    if(t!==ticket)return;
    const {rows,sum}=reply;
    valid(reply.ok===true&&reply.run.id===run.id&&Array.isArray(rows)&&rows.length<=200&&
      nat(reply.from_idx)&&nat(sum.rows)&&sum.rows===reply.from_idx+rows.length&&nat(sum.n_valid)&&sum.n_valid<=sum.rows);
    for(const r of rows)valid([r.i,r.attempt,r.t_ms,r.counts,r.seq].every(nat)&&
      [r.cps,r.usv_h,r.eps_pct].every(x=>x===null||Number.isFinite(x)&&x>=0)&&
      (r.lost===null||nat(r.lost))&&typeof r.valid==="boolean"&&typeof r.partial==="boolean"&&
      typeof r.stop_reason==="string"&&/^[a-z_]+$/.test(r.stop_reason));
    attempts=rows;runId=run.id;
    $("msRun").replaceChildren(...data.runs.reverse().map(r=>new Option("№ "+r.id+" · "+(phases[r.state]||"В журнале"),String(r.id))));
    $("msRun").value=String(run.id);
    put("msSum","Действительных "+sum.n_valid+" из "+sum.rows+" · показано "+rows.length);
    for(const r of rows)row("attempts",[r.i+" / "+r.attempt,num(r.usv_h),num(r.cps),num(r.counts),num(r.t_ms/1000),num(r.lost),
      (r.valid?"Действителен":"Недействителен")+(r.partial?" · неполный":"")],!r.valid);
    const spark=rows.length>1&&rows.every((r,i)=>r.valid&&!r.partial&&Number.isFinite(r.usv_h)&&(!i||r.i===rows[i-1].i+1));
    $("sparks").hidden=!spark;
    if(spark)$("mbSparkPath").setAttribute("d",sparkPath(rows.map(r=>r.usv_h),300,48,4));
    put("msPlotNote",spark?"Мощность дозы по порядку замеров, мкЗв/ч":"");
    $("resultsCsv").disabled=!rows.length;$("results").hidden=false;
  }catch(e){if(t===ticket)put("phase",explainRead(e))}
  finally{if(t===ticket)$("refresh").disabled=false}
}
$("refresh").onclick=()=>loadRuns(runId);
$("msRun").onchange=()=>loadRuns(Number($("msRun").value));
$("resultsCsv").onclick=()=>{
  if(!attempts.length)return;
  const fields=["seq","i","attempt","valid","partial","t_ms","counts","lost","cps","usv_h","eps_pct","stop_reason"];
  download("measure-"+runId+".csv",[fields.join(","),...attempts.map(r=>fields.map(k=>r[k]??"").join(","))].join("\r\n")+"\r\n");
};
function clearHistory(){
  batch=null;groups.clear();
  $("readings").hidden=true;$("rows").replaceChildren();$("group").replaceChildren();
  $("chart").width=1;
  for(const k of ["page","gaps","summary"])put(k,"");
  for(const k of ["older","newer","csv"])$(k).disabled=true;
  $("recent").disabled=false;
}
function checkPage(data,root,before){
  validatePage(data,root,before);
  for(const r of [...data.rows,...data.detached]){
    valid([r.seq,r.stream,r.boot,r.source,r.session,r.order].every(x=>uint(x)&&x!=="0")&&
      r.revision<=2&&r.dose_msv>=0&&r.rate_usvh>=0&&integer(r.flags,0,255)&&
      integer(r.pulses_2s,0,65535)&&r.cps===r.pulses_2s/2&&integer(r.temp_c,-128,127)&&
      (r.battery_pct===null||integer(r.battery_pct,0,100)));
  }
  for(const g of data.gaps)valid(uint(g.first)&&uint(g.stream)&&typeof g.instance==="string"&&
    (g.scope==="registration"||integer(g.revision_first,1,2)&&integer(g.revision_last,g.revision_first,2)));
}
async function loadPage(path){
  const t=ticket,root=path.length?batch.root:"0",before=path.at(-1)||"0";
  clearHistory();$("recent").disabled=true;put("page","Чтение журнала…");
  try{
    const data=await request("/api/v1/history?kind=1&root="+root+"&before="+before);
    if(t!==ticket)return;
    checkPage(data,root,before);batch=data;trail=path;
    groups=series(data.rows,false);
    $("group").replaceChildren(...Array.from(groups,([name,rows])=>new Option(
      "Источник "+rows[0].source+" · запуск "+rows[0].boot+" · поток "+rows[0].stream,name)));
    put("page",data.details.length?"Страница "+(trail.length+1)+" · регистраций "+data.details.length+" · срез "+data.root:"Нет записей.");
    const notes=[];
    if(data.incomplete)notes.push("Детализация неполная.");
    for(const g of data.gaps)notes.push("Поток "+g.stream+", № "+g.first+" · "+(g.scope==="registration"?"пропуск":"нет редакций "+g.revision_first+"–"+g.revision_last));
    for(const r of data.detached)notes.push("№ "+r.seq+" · отдельная редакция "+r.revision+" вне графика");
    if(data.details.some(x=>x.more))notes.push("Есть дополнительные редакции.");
    put("gaps",notes.join(" · "));
    $("older").disabled=!data.next;$("newer").disabled=!trail.length;
    $("csv").disabled=!data.rows.length&&!data.detached.length;
    $("readings").hidden=!groups.size;
    renderHistory();
  }catch(e){
    if(t===ticket){clearHistory();put("page",explainRead(e))}
  }finally{if(t===ticket)$("recent").disabled=false}
}
$("recent").onclick=()=>loadPage([]);
$("older").onclick=()=>loadPage([...trail,batch.next]);
$("newer").onclick=()=>loadPage(trail.slice(0,-1));
$("csv").onclick=()=>{
  if(!batch)return;
  const rows=[...batch.rows.map(r=>({...r,projection:"continuous"})),...batch.detached.map(r=>({...r,projection:"detached"}))];
  download("F1-history-1-page-"+batch.root+"-"+(trail.length+1)+".csv",historyCsv(rows,
    batch.incomplete||!!batch.gaps.length||!!batch.detached.length||!!batch.next||!!trail.length));
};
function renderHistory(){
  const rows=groups.get($("group").value);
  if(!rows)return;
  $("rows").replaceChildren();
  for(const r of rows)row("rows",[r.seq,num(+r.mono_us/1e6),num(r.rate_usvh),num(r.cps),num(r.pulses_2s),num(r.dose_msv),
    num(r.battery_pct),r.temp_c,r.utc_us===null?"—":new Date(+r.utc_us/1000).toISOString()+" · "+r.time_quality,r.revision]);
  const key=$("metric").value,cv=$("chart"),ctx=cv.getContext("2d");
  const w=cv.clientWidth||300,h=235,dpr=Math.min(3,window.devicePixelRatio||1);
  cv.width=w*dpr;cv.height=h*dpr;ctx.scale(dpr,dpr);
  const points=rows.map(r=>({x:Number(r.mono_us)/1e6,y:r[key]}));
  const finite=points.filter(p=>Number.isFinite(p.y));
  put("summary",finite.length?"Точек "+finite.length+" · по горизонтали секунды от старта. Пропуски не соединяются.":"Нет значений для этой величины.");
  if(!finite.length)return;
  const left=58,plotW=w-left-12,top=14,plotH=h-48;
  const scale={min:Math.min(0,...finite.map(p=>p.y)),max:Math.max(0,...finite.map(p=>p.y))};
  if(scale.max===scale.min)scale.max++;
  const t0=Math.min(...points.map(p=>p.x)),t1=Math.max(...points.map(p=>p.x));
  const cssVar=k=>getComputedStyle(document.body).getPropertyValue(k);
  ctx.font="12px monospace";ctx.fillStyle=cssVar("--txt");
  for(let i=0;i<=4;i++){
    const y=top+plotH*i/4;
    ctx.strokeStyle=cssVar("--bd");ctx.beginPath();ctx.moveTo(left,y);ctx.lineTo(left+plotW,y);ctx.stroke();
    ctx.textAlign="right";ctx.fillText(num(scale.max-(scale.max-scale.min)*i/4),left-6,y+4,left-7);
  }
  ctx.textAlign="left";ctx.fillText(num(t0),left,h-9,plotW/2);
  if(t1!==t0){ctx.textAlign="right";ctx.fillText(num(t1),left+plotW,h-9,plotW/2)}
  let viewRows=[];
  function strokeLine(def, field, scale, width, alpha) {
    var pts = viewRows;
    if (!pts || pts.length < 2) return;
    ctx.globalAlpha = alpha;
    ctx.strokeStyle = cssVar(def.color);
    ctx.lineWidth = width;
    ctx.setLineDash(def.dash || []);
    ctx.lineJoin = 'round'; ctx.lineCap = 'round';
    ctx.beginPath();
    for (var pi = 0; pi < pts.length; pi++) {
      var px = xToPx(pts[pi].x, t0, t1, left, plotW);
      var py = yToPx(pts[pi].y, scale.min, scale.max, top, plotH);
      if (pi === 0) ctx.moveTo(px, py); else ctx.lineTo(px, py);
    }
    ctx.stroke();
    ctx.setLineDash([]);
    ctx.globalAlpha = 1;
  }

  const flush=()=>{strokeLine({color:"--accent"},key,scale,2,1);viewRows=[]};
  points.forEach((p,i)=>{
    if(!connected(rows[i-1],rows[i],false)||!Number.isFinite(p.y))flush();
    if(Number.isFinite(p.y))viewRows.push(p);
  });
  flush();
  ctx.fillStyle=cssVar("--accent");
  for(const p of finite){ctx.beginPath();ctx.arc(xToPx(p.x,t0,t1,left,plotW),yToPx(p.y,scale.min,scale.max,top,plotH),3,0,2*Math.PI);ctx.fill()}
}
$("group").onchange=$("metric").onchange=renderHistory;
window.addEventListener("resize",()=>{if(mode==="history"&&batch)renderHistory()});

const ssid=$("ssid"),pass=$("pass"),nets=$("nets"),rescan=$("rescan");
let scanDisabled=false,revision=null,scanTimer,selected=null,posting=false,known=[];
// Wfix12 IDF auth modes. The POST identifies a station by SSID only.
const supported=n=>[0,3,4,6,7].includes(n.auth);
const mixed=name=>known.some(n=>n.ssid===name&&n.auth!==0);
const permitted=n=>supported(n)&&(n.auth!==0||!mixed(n.ssid));
function select(n){
  if(posting||n&&!permitted(n))return;
  selected=n;
  if(n)ssid.value=n.ssid;
  pass.value="";
  pass.disabled=n?.auth===0;
  pass.required=!!n&&n.auth!==0;
  put("security",pass.disabled?"Открытая сеть. Пароль не нужен.":pass.required?
    "Защищённая сеть. Введите пароль Wi-Fi.":"Для открытой сети оставьте пароль пустым.");
  for(const btn of nets.children){
    const on=!!n&&btn.network.ssid===n.ssid&&btn.network.auth===n.auth;
    btn.className=on?"net sel":"net";btn.setAttribute("aria-pressed",String(on));
  }
  if(n&&!pass.disabled)pass.focus();
}
ssid.oninput=()=>select(null);
function renderNetworks(list){
  const names=new Map();
  for(const n of list){
    valid(typeof n.ssid==="string"&&integer(n.rssi,-128,0)&&integer(n.auth,0,255));
    if(!n.ssid||/[\0\r\n]/.test(n.ssid)||new TextEncoder().encode(n.ssid).length>32)continue;
    const key=JSON.stringify([n.ssid,n.auth]);
    if(!names.has(key)||n.rssi>names.get(key).rssi)names.set(key,n);
  }
  known=Array.from(names.values()).sort((a,b)=>b.rssi-a.rssi);
  if(selected&&!known.some(n=>n.ssid===selected.ssid&&n.auth===selected.auth&&permitted(n)))select(null);
  const buttons=known.map(n=>{
    const btn=document.createElement("button"),label=document.createElement("bdi"),signal=document.createElement("span");
    label.className="name";label.textContent=n.ssid;
    signal.className="sig";signal.textContent=(n.auth?"🔒 ":"Откр. ")+n.rssi+" dBm";
    const active=selected?.ssid===n.ssid&&selected.auth===n.auth;
    btn.type="button";btn.network=n;btn.className=active?"net sel":"net";
    btn.disabled=!permitted(n);
    if(btn.disabled)signal.textContent=n.auth?"Нет поддержки":"Совпадает имя";
    btn.setAttribute("aria-pressed",String(active));btn.append(label,signal);
    btn.onclick=()=>select(n);return btn;
  });
  nets.replaceChildren(...buttons);
  put("scanStatus",buttons.length?"Найдено сетей · "+buttons.length:"Сети не найдены.");
}
async function csrf(t){
  const {token}=await request("/api/csrf-token");
  if(t!==ticket||typeof token!=="string"||!/^[0-9a-f]{32}$/.test(token))throw 403;
  return token;
}
async function scan(t,refresh=false,start=performance.now()){
  clearTimeout(scanTimer);
  if(posting||t!==ticket)return;
  rescan.disabled=true;put("scanStatus","Поиск сетей…");
  nets.replaceChildren();
  try{
    const options=refresh?{headers:{"X-CSRF-Token":await csrf(t)}}:{};
    if(t!==ticket||posting)return;
    const d=await request(refresh?"/api/scan?refresh=1":"/api/scan",options);
    if(t!==ticket||posting)return;
    valid(d.ok===true&&typeof d.scanning==="boolean"&&typeof d.error==="boolean"&&nat(d.generation)&&Array.isArray(d.networks));
    scanDisabled=d.restart_required===true;
    if(scanDisabled){
      known=[];
      selected=null;
      pass.disabled=pass.required=false;
      put("security","Для открытой сети оставьте пароль пустым.");
      put("scanStatus","Поиск остановлен. Введите сеть вручную. Чтобы повторить поиск, перезагрузите шлюз.");
      return;
    }
    if(d.scanning){
      valid(performance.now()-start<30000);
      scanTimer=setTimeout(()=>scan(t,false,start),1400);return;
    }
    valid(!d.error);
    renderNetworks(d.networks);
  }catch{
    if(t!==ticket||posting)return;
    put("scanStatus","Поиск не удался. Введите сеть вручную.");
  }
  rescan.disabled=false;
}
async function setup(t,refresh=false){
  save.disabled=true;rescan.disabled=true;
  try{
    const d=await request("/api/status");
    if(t!==ticket)return;
    valid(uint(d.wifi_rev)&&typeof d.setup_closing==="boolean");
    if(d.setup_closing){
      put("scanStatus","Точка доступа закрывается.");nets.replaceChildren();return;
    }
    if(revision!==null&&revision!==d.wifi_rev){
      put("result","Настройки изменились. Обновите страницу.");put("scanStatus","Нужна повторная проверка.");return;
    }
    revision=d.wifi_rev;save.disabled=false;
    put("result","");
    await scan(t,refresh);
  }catch{
    if(t===ticket){
      put("scanStatus","Шлюз не отвечает.");rescan.disabled=false;
      put("result","Проверьте подключение и нажмите «Обновить».");
    }
  }
}
rescan.onclick=()=>{if(!rescan.disabled&&!posting)return setup(ticket,true)};
network.onsubmit=async e=>{
  e.preventDefault();
  if(save.disabled||posting||revision===null||mode!=="wifi")return;
  if(!ssid.value||new TextEncoder().encode(ssid.value).length>32){
    put("result","Название должно занимать от 1 до 32 байт UTF-8.");return;
  }
  const matches=known.filter(n=>n.ssid===ssid.value);
  if(matches.length&&!matches.some(permitted)){
    put("result","Тип защиты этой сети не поддерживается.");return;
  }
  if(matches.length&&mixed(ssid.value)&&!pass.value){
    put("result","Для этой сети нужен пароль.");return;
  }
  if(matches.length&&!mixed(ssid.value)&&pass.value){
    put("result","Для открытой сети оставьте пароль пустым.");return;
  }
  if(pass.value&&!/^[\x20-\x7e]{8,63}$/.test(pass.value)&&
    (matches.some(n=>n.auth===6)||!/^[0-9A-Fa-f]{64}$/.test(pass.value))){
    put("result","Проверьте пароль. Используйте от 8 до 63 печатных символов ASCII.");return;
  }
  const t=ticket;
  posting=true;clearTimeout(scanTimer);
  save.disabled=true;rescan.disabled=true;lockTabs(true);
  const body=JSON.stringify({ssid:ssid.value,pass:pass.disabled?"":pass.value});
  pass.value="";pass.disabled=ssid.disabled=true;
  for(const btn of nets.children)btn.disabled=true;
  put("scanStatus","Сохранение…");put("result","Проверка сеанса…");
  let retry=false;
  try{
    const token=await csrf(t);
    if(t!==ticket)return;
    const d=await request("/api/connect",{method:"POST",body,headers:{
      "Content-Type":"application/json","X-CSRF-Token":token,"If-Match":'"'+revision+'"'}});
    if(t!==ticket)return;
    if(d.ok!==true)throw 0;
    retry=d.changed===false;
    put("result",retry?"Эта сеть уже сохранена.":"Сеть сохранена. После перезапуска подключитесь к той же сети, что и шлюз.");
  }catch(code){
    if(t!==ticket)return;
    retry=code===400||code===409;
    put("result",({400:"Проверьте название сети и пароль Wi-Fi.",409:"Шлюз занят. Повторите позже.",
      412:"Настройки изменились. Обновите страницу.",403:"Запрос отклонён. Обновите страницу."})[code]||
      "Нет подтверждения от шлюза. Проверьте состояние перед повтором.");
  }finally{
    if(t===ticket){
      posting=false;put("scanStatus",retry&&scanDisabled?"Чтобы повторить поиск, перезагрузите шлюз.":"");lockTabs(false);
      if(retry){
        save.disabled=ssid.disabled=false;rescan.disabled=scanDisabled;pass.disabled=selected?.auth===0;
        for(const btn of nets.children)btn.disabled=!permitted(btn.network);
      }else{revision=null;lockTabs(true)}
    }
  }
};
function start(){
  posting=false;revision=null;selected=null;known=[];
  ssid.disabled=pass.disabled=pass.required=false;
  select(null);
  $("tabs").hidden=false;
  document.body.classList.add("session");
  lockTabs(false);switchView("wifi");
}
window.addEventListener("pagehide",()=>{
  switchView("");ssid.value=pass.value="";selected=null;revision=null;
  nets.replaceChildren();$("tabs").hidden=true;
});
window.addEventListener("pageshow",event=>{if(event.persisted)start()});
start();

})();
