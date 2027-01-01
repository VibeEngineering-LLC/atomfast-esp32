import { startBody } from "./measure_form.js?v=e143bdc168a2f5950792";

const el = id => document.getElementById(id);
const plan = el("plan"), journal = el("journal"), runs = el("runs");
const present = v => typeof v === "number" && Number.isFinite(v);
const number = (v,d=3) => present(v) ? v.toLocaleString("ru-RU",{maximumFractionDigits:d}) : "—";
const phase = {RUN:"Идёт замер",WAIT:"Ожидание старта",ABSENT:"Нет связи с прибором",PAUSED:"Пауза",FULL:"Журнал заполнен",STOPPED:"Остановлен",COMPLETE:"Завершён",INTERRUPTED:"Прерван"};
const reason = {time:"По времени",sigma:"Цель достигнута",target_limit:"Цель достигнута на пределе",limit:"Предел времени, цель не достигнута",manual:"Остановлен вручную",history_end:"Из журнала",interrupted:"Прерван",error:"Ошибка или потеря связи"};
const errors = {bad_value:"Проверьте параметры",bad_state:"Состояние изменилось. Обновите страницу",busy:"Уже идёт замер",no_source:"Нет данных выбранного прибора",time_not_synced:"Часы шлюза не синхронизированы",journal_full:"Недостаточно места в журнале",storage:"Ошибка записи",no_data:"В выбранном интервале нет данных",changed:"Данные изменились. Повторите расчёт",ambiguous:"Нельзя однозначно определить интервал",bad_range:"Проверьте границы интервала",capacity:"Недостаточно места",csrf:"Обновите страницу и проверьте состояние замера"};
let active=0, connected=false, busy=false, latest=[], review=null, pendingSave=null;
const show = text => {el("message").textContent=text; el("message").hidden=!text};
function toggle(id,visible){
  const box=el(id);
  box.hidden=!visible;
  box.querySelectorAll("input,select").forEach(input=>input.disabled=!visible);
}
function layout(){
  const f=plan.elements, isSeries=f.mode.value==="series", fromLog=f.mode.value==="journal";
  plan.hidden=fromLog;
  journal.hidden=!fromLog;
  toggle("series",isSeries);
  f.n.disabled=!isSeries||f.endless.checked;
  toggle("duration",f.stop_mode.value==="time");
  toggle("precision",f.stop_mode.value==="sigma");
  toggle("at",f.start_mode.value==="at");
  toggle("delay",f.start_mode.value==="delay");
  for(const btn of document.querySelectorAll("[data-mode],[data-stop]")){
    btn.setAttribute("aria-pressed",String(btn.dataset.mode===f.mode.value||btn.dataset.stop===f.stop_mode.value));
  }
  const scope=el("scope").value;
  for(const id of ["lower","upper"])toggle(id,scope==="range");
  for(const id of ["begin","end"])toggle(id,scope==="utc");
  el("legacy").hidden=scope==="unknown";
  el("start").disabled=busy||!connected||!!active;
  for(const id of ["preview","save"])el(id).disabled=busy||!!active||!connected;
  for(const id of ["pause","resume","stop"])el(id).disabled=busy||!connected||!active;
  for(const id of ["refresh","runs","legacy","full"])el(id).disabled=busy;
}
for(const btn of document.querySelectorAll("[data-mode],[data-stop]")){
  btn.onclick=()=>{
    if(btn.dataset.mode)plan.elements.mode.value=btn.dataset.mode;
    else plan.elements.stop_mode.value=btn.dataset.stop;
    layout();
  };
}
plan.onchange=layout;
el("scope").onchange=layout;
el("theme").onclick=()=>{
  const root=document.documentElement;
  root.dataset.theme=root.dataset.theme==="dark"?"light":"dark";
  try {localStorage.setItem("af-theme",root.dataset.theme)} catch {}
};
async function request(path,body){
  const opts={cache:"no-store"};
  if(body){
    const {token}=await request("/api/csrf-token");
    if(!/^[0-9a-f]{32}$/.test(token))throw Error("Шлюз не выдал код подтверждения");
    Object.assign(opts,{method:"POST",headers:{"Content-Type":"application/json","X-CSRF-Token":token},body:JSON.stringify(body)});
  }
  const r=await fetch(path,opts);
  const data=await r.json();
  if(!r.ok||data.ok===false) throw Error(errors[data.error||data.err]||"Шлюз вернул HTTP "+r.status);
  return data;
}
async function task(action,automatic=false){
  if(busy)return;
  busy=true;
  if(!automatic)show("");
  layout();
  try {await action()}
  catch(e){
    if(e instanceof TypeError||e instanceof SyntaxError){
      globalThis.afTime?.(null);
      connected=false;
      el("pill").textContent="Нет ответа";
      el("live").hidden=true;
      show("Нет подтверждённого ответа шлюза. Проверьте состояние запуска перед повтором команды.");
    }else show(e.message);
  }finally{busy=false;layout()}
}
function graph(){
  const svg=el("chart"), key=el("metric").value;
  svg.replaceChildren();
  function add(tag,attrs,text){
    const node=document.createElementNS(svg.namespaceURI,tag);
    for(const [k,v] of Object.entries(attrs))node.setAttribute(k,v);
    if(text!==undefined)node.textContent=text;
    svg.append(node);
    return node;
  }
  const values=latest.map(r=>r[key]).filter(present);
  if(!values.length){el("legend").textContent="Нет значений для графика";return}
  const max=Math.max(...values)||1;
  for(let j=0;j<3;j++){
    const y=124-j*54;
    add("line",{x1:88,x2:706,y1:y,y2:y});
    add("text",{x:78,y:y+4,"text-anchor":"end"},number(max*j/2));
  }
  latest.forEach((r,i)=>{
    if(!present(r[key]))return;
    const x=latest.length===1?396:88+i*618/(latest.length-1);
    const dot=add("circle",{cx:x,cy:124-108*r[key]/max,r:4,class:r.valid?"":"invalid"});
    dot.append(add("title",{},"№ "+r.i+" / "+r.attempt+" · "+number(r[key])+" · "+r.time_quality));
    if(i===0||i===latest.length-1)add("text",{x,y:147,"text-anchor":"middle"},r.i+"/"+r.attempt);
  });
  el("legend").textContent="По порядку попыток. Красные точки — недействительные попытки. Пропуски не соединяются.";
}
el("metric").onchange=graph;
function results(data){
  const {sum,rows,run}=data;
  latest=rows;
  el("summary").textContent=(run.name?run.name+" · ":"")+"Действительных результатов "+sum.n_valid+" из "+sum.rows+
    " · "+number(sum.counts)+" имп. · "+number(sum.live_s)+" с · "+number(sum.pooled_cps)+" ± "+number(sum.pooled_sigma)+" имп/с"+
    (data.from_idx?" · Показаны последние "+rows.length+" попыток":"");
  el("rows").replaceChildren();
  for(const r of rows){
    const tr=el("rows").insertRow();
    const time=present(r.t0_utc)?new Date(r.t0_utc*1000).toISOString().slice(0,19).replace("T"," "):"Без даты";
    const status=(r.valid?"":"Недействителен · ")+(reason[r.stop_reason]||r.stop_reason)+(r.partial?" · неполный":"")+(r.time_jump?" · скачок часов":"");
    if(!r.valid)tr.className="invalid";
    for(const value of [r.i+" / "+r.attempt+" · seq "+r.seq,time,number(r.t_ms/1000),number(r.counts),number(r.cps)+" ± "+number(r.cps_sigma),number(r.usv_h)+" ± "+number(r.usv_h_sigma),number(r.eps_pct,2),number(r.lost),status]){
      tr.insertCell().textContent=value;
    }
  }
  el("detail").hidden=false;
  graph();
}
async function refresh(prefer){
  const data=await request("/api/meas");
  globalThis.afTime?.(data.time_ok===false?null:data.now_utc);
  if(!connected)show("");
  connected=true;
  active=data.active_id;
  el("pill").textContent=active?"Запуск № "+active:"Шлюз на связи";
  el("clock").textContent=present(data.now_utc)?"Время шлюза "+new Date(data.now_utc*1000).toISOString().slice(11,19)+" UTC":"Часы шлюза не синхронизированы";
  const current=data.runs.find(r=>r.id===active);
  el("live").hidden=!current;
  if(current){
    el("phase").textContent=phase[current.state]+" · № "+active+" · замер "+current.result+", попытка "+current.attempt;
    el("counts").textContent=current.packets?number(current.pulses):"—";
    el("seconds").textContent=number(current.live_us/1e6);
    el("speed").textContent=number(current.cps);
    el("rate").textContent=number(current.usv_h);
    el("epsilon").textContent=present(current.eps_pct)?"± "+number(current.eps_pct,2)+" %":"";
    el("pause").hidden=current.state!=="RUN";
    el("resume").hidden=current.state!=="PAUSED";
  }
  const chosen=String(prefer||runs.value||active||"");
  el("total").textContent="Результаты ("+data.runs.length+")";
  runs.replaceChildren(...data.runs.reverse().map(r=>new Option("№ "+r.id+" · "+(phase[r.state]||"В журнале")+" · "+r.res_n,r.id)));
  if([...runs.options].some(o=>o.value===chosen))runs.value=chosen;
  if(!runs.value){
    el("detail").hidden=true;
    el("summary").textContent="Замеров пока нет. Запустите первый.";
    return;
  }
  results(await request("/api/meas/results?id="+runs.value+"&limit=200"));
}
el("refresh").onclick=()=>task(()=>refresh());
runs.onchange=()=>{el("detail").hidden=true;task(()=>refresh())};
plan.onsubmit=e=>{
  e.preventDefault();
  task(async()=>{
    const form=new FormData(plan);
    if(form.get("stop_mode")==="time")form.set("t_s",+form.get("hours")*3600 + +form.get("minutes")*60 + +form.get("seconds"));
    const reply=await request("/api/v1/meas/start",startBody(form));
    await refresh(reply.id);
  });
};
for(const cmd of ["pause","resume","stop"]){
  el(cmd).onclick=()=>task(async()=>{
    const id=active;
    if(!id)return;
    await request("/api/meas/"+cmd,{id});
    await refresh(id);
  });
}
function interval(form){
  function seconds(key){
    const t=Date.parse(form.elements[key].value+"Z")/1000;
    if(!Number.isSafeInteger(t)||t<0)throw Error("Проверьте время UTC");
    return t;
  }
  const from=seconds("from"),to=seconds("to");
  if(to<=from)throw Error("Конец интервала должен быть позже начала");
  return {from,to};
}
function clearPreview(){review=null;pendingSave=null;el("review").hidden=true}
journal.oninput=e=>{if(e.target.name!=="title")clearPreview()};
journal.onsubmit=e=>{
  e.preventDefault();
  task(async()=>{
    clearPreview();
    const q=interval(journal);
    const data=await request("/api/meas/journal?"+new URLSearchParams(q));
    const now=interval(journal);
    if(now.from!==q.from||now.to!==q.to)return;
    const r=data.res;
    review={...q,token:data.token};
    el("estimate").textContent=(r.valid?"Действителен":"Недействителен")+" · "+number(r.counts)+" имп. · "+number(r.t_ms/1000)+" с · "+number(r.cps)+" имп/с · потери "+number(r.lost);
    el("review").hidden=false;
  });
};
el("save").onclick=()=>task(async()=>{
  if(!review)return;
  const name=journal.elements.title.value.trim();
  if(new TextEncoder().encode(name).length>34)throw Error("Сократите название до 34 байт UTF-8");
  if(!pendingSave){
    const [hi,lo]=crypto.getRandomValues(new Uint32Array(2));
    pendingSave={...review,name,command_id:(hi%2097152)*4294967296+lo||1};
  }
  if(name!==pendingSave.name)throw Error("Сначала повторите расчёт с новым названием");
  const reply=await request("/api/meas/journal-save",pendingSave);
  clearPreview();
  await refresh(reply.id);
});
el("export").onsubmit=e=>{
  e.preventDefault();
  const legacy=e.submitter===el("legacy");
  task(async()=>{
    const id=runs.value, q=new URLSearchParams({id}), form=el("export");
    const scope=el("scope").value;
    if(scope==="unknown")q.set("unknown","1");
    if(scope==="range")for(const k of ["first","last"])q.set(k,form.elements[k].value);
    if(scope==="utc"){
      const {from,to}=interval(form);
      q.set("from_us",String(from)+"000000");
      q.set("to_us",String(to)+"000000");
    }
    el("download").textContent="Подготовка файла…";
    const r=await fetch("/api/meas/results"+(legacy?"":".v1")+".csv?"+q);
    if(!r.ok){
      el("download").textContent="";
      const data=await r.json();
      if(r.status===422)throw Error("Запись "+data.seq+" нельзя представить в прежнем формате. Выберите CSV Rust.");
      throw Error("Файл недоступен. Проверьте диапазон.");
    }
    const blob=await r.blob();
    if(blob.size!==Number(r.headers.get("Content-Length")))throw Error("Получен неполный файл. Скачайте заново.");
    const a=document.createElement("a");
    a.href=URL.createObjectURL(blob);
    a.download="measure-"+id+(legacy?"":".v1")+".csv";
    a.click();
    setTimeout(()=>URL.revokeObjectURL(a.href),30000);
    const count=r.headers.get("X-AtomFast-UTC-Unknown");
    el("download").textContent=count?"Вне выборки "+count+" записей без даты. Выберите «Без даты окончания».":"Файл получен полностью.";
  });
};
const range=new URLSearchParams(location.hash.slice(1));
if(range.has("from") && range.has("to")){
  const start=Number(range.get("from")),end=Number(range.get("to"));
  if(Number.isSafeInteger(start)&&Number.isSafeInteger(end)&&start>=0&&end>start&&end<=4294967295){
    plan.elements.mode.value="journal";
    journal.elements.from.value=new Date(start*1000).toISOString().slice(0,19);
    journal.elements.to.value=new Date(end*1000).toISOString().slice(0,19);
  }
}
layout();
task(()=>refresh());
setInterval(()=>{if(!document.hidden&&!busy)task(()=>refresh(),true)},5000);
