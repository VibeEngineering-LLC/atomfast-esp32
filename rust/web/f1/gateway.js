// The cursor belongs to the complete key group, including gaps without readings.
const check=ok=>{if(!ok)throw Error("Проверка истории не пройдена. Обновите страницу.")};
const uint=v=>typeof v==="string"&&/^(0|[1-9][0-9]{0,19})$/.test(v)&&BigInt(v)<=18446744073709551615n;
const id=r=>[r.seq,r.stream,r.instance].join(".");
const cmp=(a,b)=>a===b?0:a>b?1:-1;
function compare(a,b){
  return cmp(BigInt(a.seq),BigInt(b.seq))||cmp(BigInt(a.stream),BigInt(b.stream))||cmp(a.instance,b.instance);
}
export function validatePage(data,root,before){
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
export function series(rows,utc){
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
export function connected(a,b,utc){
  if(!a||a.instance!==b.instance||a.stream!==b.stream||a.boot!==b.boot||a.source!==b.source||
    a.session!==b.session||BigInt(a.seq)+1n!==BigInt(b.seq))return false;
  const near=(x,y)=>BigInt(y)>BigInt(x)&&BigInt(y)-BigInt(x)<3000000n;
  return near(a.mono_us,b.mono_us)&&(!utc||near(a.utc_us,b.utc_us));
}
export function historyCsv(rows,incomplete){
  const fields=["instance","stream","kind","seq","revision","source","boot","session","order","mono_us","utc_us","time_quality",
    "flags","dose_msv","rate_usvh","cps","pulses_2s","battery_pct","temp_c","slot"];
  const lines=[["format",...fields,"projection","history_complete"].join(",")];
  for(const r of rows)lines.push(["F1-history-1",...fields.map(k=>r[k]??""),r.projection??"continuous",incomplete?0:1].join(","));
  return lines.join("\r\n")+"\r\n";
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

export function freshness(status, elapsedMs, reachable) {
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

const $=id=>document.getElementById(id);
const put=(id,text)=>{if($(id))$(id).textContent=text};
const num=v=>Number.isFinite(v)?v.toLocaleString("ru-RU",{maximumSignificantDigits:7}):"—";
const doseLabel=v=>page==="index"&&Number.isFinite(v)&&Math.abs(v)>=0.001
  ?v.toLocaleString("ru-RU",{maximumFractionDigits:3}):num(v);
const date=ms=>new Date(ms).toISOString().replace("T"," ").slice(0,23);
const quality={browser:"Браузер",rtc:"Часы прибора",ntp:"NTP",derived:"Расчётное",unknown:"Без даты"};
const page=document.documentElement.dataset.page;
const describe={live:"Приём",unbound:"Прибор не выбран",offline:"Шлюз недоступен",waiting:"Ожидание пакета",stale:"Устарело",missing:"Нет прибора"};
const fault={stale:"Список изменился. Выберите прибор заново",busy:"Шлюз занят",bad_body:"Проверьте введённые данные",meas_active:"Сначала завершите замер",cooldown:"Дождитесь следующего поиска",no_cand:"Прибор уже отсутствует в списке",live:"Сначала запустите новый поиск",not_ready:"Приёмник ещё не готов",csrf:"Обновите страницу",storage:"Ошибка сохранения",catalog_full:"Каталог заполнен",need_clear:"Изменение привязки требует подтверждения",need_replace:"Повторите поиск с подтверждением"};
let busy=false,online=false,snapshot=null,receivedAt=0,devices=null,restarting=false;
function notice(text){
  put("message",text);
  $("message").hidden=!text;
}
$("theme").onclick=()=>{
  const root=document.documentElement;
  root.dataset.theme=root.dataset.theme==="dark"?"light":"dark";
  try{localStorage.setItem("af-theme",root.dataset.theme)}catch{}
};
async function api(path,body,revision){
  const options={cache:"no-store",signal:AbortSignal.timeout(path.startsWith("/api/v1/history")?180000:7000)};
  if(body){
    const {token}=await api("/api/csrf-token");
    if(!/^[0-9a-f]{32}$/.test(token))throw Error("Не получено подтверждение сеанса");
    options.method="POST";
    options.headers={"X-CSRF-Token":token,"Content-Type":"application/json"};
    if(path==="/api/connect"){
      if(typeof revision!=="string"||!/^(0|[1-9][0-9]{0,19})$/.test(revision)||BigInt(revision)>18446744073709551615n)throw Error("Обновите страницу и проверьте состояние сети.");
      options.headers["If-Match"]='"'+revision+'"';
    }
    options.body=JSON.stringify(body);
  }
  const r=await fetch(path,options);
  if(r.status===409&&path.startsWith("/api/v1/history"))throw Error("Данные изменились или срок просмотра истёк. Откройте последние показания заново.");
  const data=await r.json();
  if(!r.ok||data.ok===false){
    const error=Error(fault[data.error]||"Запрос отклонён, HTTP "+r.status);
    if(r.status===412)error.message="Настройки изменились. Обновите страницу и сверьте состояние шлюза.";
    error.retryInput=r.status===400||r.status===409;
    error.reason=data.err;
    throw error;
  }
  return data;
}
async function work(action,auto=false){
  if(busy||restarting)return;
  busy=true;
  if(!auto)notice("");
  try{await action()}
  catch(e){
    if(e.name==="TypeError"||e.name==="SyntaxError"||e.name==="TimeoutError"){
      online=false;
      put("pill",describe.offline);
      notice("Нет ответа шлюза. Проверьте состояние перед повтором команды.");
      if(page==="index")paint();
    }else notice(e.message);
  }finally{busy=false}
}
let answered=false;
function paint(){
  if(!answered)return;
  const {state,sample:r,ageMs}=freshness(snapshot,performance.now()-receivedAt,online);
  put("pill",describe[state]);
  put("state",describe[state]);
  put("age",ageMs===null?"Нет данных":"Последний приём "+Math.floor(ageMs/1000)+" с назад");
  put("rate",doseLabel(r?.doserate_usvh));
  put("dose",doseLabel(r?.dose_msv));
  put("speed",num(r?.cps));
  put("charge",num(r?.battery));
  put("temperature",r?num(r.temp_c)+" °C":"Температура неизвестна");
  put("pulses",r?num(r.pulses_2s)+" имп. за 2 с":"Нет данных");
  if(page==="index")$("rate").className="big "+(r?"ok":"warn");
  put("count2",num(r?.pulses_2s));
  put("temp",num(r?.temp_c));
  $("pill").className="pill "+(r?"ok":state==="offline"?"bad":"warn");
}
let lossBusy=false,lossExpiry;
function lossNumber(v){
  return typeof v==="string"&&/^(0|[1-9][0-9]{0,19})$/.test(v)&&BigInt(v)<=18446744073709551615n;
}
function showLosses(data){
  clearTimeout(lossExpiry);
  const counts=[data?.raw,data?.events,data?.raw_without_detail,data?.events_without_detail];
  const valid=counts.every(lossNumber)
    &&BigInt(counts[2])<=BigInt(counts[0])&&BigInt(counts[3])<=BigInt(counts[1]);
  ["lostRaw","lostEvents","lostRawDetails","lostEventDetails"].forEach((id,i)=>put(id,valid?counts[i]:"—"));
  $("lossError").hidden=valid;
}
// Traverse a fixed sequence range, newest page first. A reboot or a
// rotation past an unread event invalidates this snapshot.
async function readGaps(){
  const require=v=>{if(!v)throw Error("events")};
  let head,end=0n;
  const events=new Map();
  do{
    const part=await api("/api/v1/ble-gaps?end="+end);
    require(typeof part.volume==="string"&&/^[0-9a-f]{48}$/.test(part.volume)&&
      [part.boot,part.first,part.last,part.active,part.active_begin,part.active_boot,part.callbacks].every(lossNumber));
    if(!head){head=part;end=BigInt(head.last)}
    const first=BigInt(head.first);
    require(part.volume===head.volume&&part.boot===head.boot&&part.first===head.first&&
      BigInt(part.last)>=BigInt(head.last)&&first===(BigInt(head.last)>2562n?BigInt(head.last)-2561n:head.last==="0"?0n:1n));
    const expected=end===0n?0:Math.min(Number((end-1n)%21n)+1,Number(end-first+1n));
    require(Array.isArray(part.rows)&&part.rows.length===expected);
    for(let i=expected-1;i>=0;i--){
      const e=part.rows[i];
      require(e.seq===String(end--)&&[0,5,9,11].includes(e.kind));
      if(e.kind!==0)require([e.boot,e.begin,e.end,e.open].every(lossNumber)&&e.boot!=="0"&&BigInt(e.boot)<=BigInt(head.boot));
      events.set(e.seq,e);
    }
    put("gapNote","Прочитано событий "+events.size);
  }while(end>0n&&end>=BigInt(head.first));
  const rows=[],closed=new Set();
  function append(id,kind,boot,begin,finish,state){
    const same=finish&&boot===finish.boot;
    if(same)require(BigInt(finish.end)>=BigInt(begin));
    rows.push({id,kind,boot,begin,endBoot:finish?.boot??"",end:finish?.end??"",
      duration:same?String(BigInt(finish.end)-BigInt(begin)):"",state,close:finish?.seq??""});
  }
  const cause=e=>e.kind===5?"silence":"overflow";
  let other=0;
  for(const e of events.values()){
    if(!e.kind){other++;continue}
    if(e.kind===11){
      const start=events.get(e.open);
      require([22,23].includes(e.flags)&&e.open!=="0"&&BigInt(e.open)<BigInt(e.seq)&&!closed.has(e.open)&&e.open!==head.active);
      if(start){
        require([5,9].includes(start.kind)&&start.flags===5&&(e.flags===23?
          start.boot===e.boot&&start.begin===e.begin:BigInt(start.boot)<BigInt(e.boot)));
      }else require(BigInt(e.open)<BigInt(head.first));
      closed.add(e.open);
      append(e.open,start?cause(start):"unknown",start?.boot??(e.flags===23?e.boot:""),start?.begin??(e.flags===23?e.begin:""),e,"resumed");
    }else if(e.flags===7){
      require(e.kind===5&&e.open==="0"&&e.seq!==head.active);
      append(e.seq,cause(e),e.boot,e.begin,e,"resumed");
    }else{
      require(e.flags===5&&e.open==="0"&&(closed.has(e.seq)||e.seq===head.active));
    }
  }
  if(head.active!=="0"){
    const e=events.get(head.active);
    require(e?e.flags===5&&e.boot===head.active_boot&&e.begin===head.active_begin:BigInt(head.active)<BigInt(head.first));
    rows.unshift({id:head.active,kind:e?cause(e):"unknown",boot:head.active_boot,begin:head.active_begin,endBoot:"",end:"",duration:"",state:"active",close:""});
  }
  return {head,rows,other};
}
if(page==="system"){
  let report;
  $("gapLoad").onclick=async()=>{
    $("gapLoad").disabled=$("gapCsv").disabled=true;
    $("gapRows").replaceChildren();
    put("gapNote","Чтение событий…");
    try{
      report=await readGaps();
      const {head:h,rows,other}=report;
      put("gapNote","Перерывов в снимке "+rows.length+". События № "+(h.last==="0"?"—":h.first+"–"+h.last)+
        ". Вне отчёта "+other+". Потеряно уведомлений очереди "+(h.saturated?"не менее ":"")+h.callbacks+"."+
        (h.control_lost?" Утрачено управляющее событие.":"")+(BigInt(h.first)>1n?" Ранние события вытеснены.":""));
      $("gapRows").replaceChildren(...rows.map(r=>{
        const item=document.createElement("details"),title=document.createElement("summary"),text=document.createElement("p");
        item.className=r.state;
        const label={silence:"Нет пакетов",overflow:"Переполнение очереди",unknown:"Причина неизвестна"}[r.kind];
        title.textContent=label+" · "+(r.state==="active"?"возврат не зарегистрирован":"приём возобновился");
        text.textContent="Событие № "+r.id+". Начало "+(r.boot?"при запуске № "+r.boot+", "+r.begin+" мкс":"неизвестно")+
          (r.endBoot?". Возврат при запуске № "+r.endBoot+", "+r.end+" мкс. Длительность "+(r.duration?r.duration+" мкс":"неизвестна"):"");
        item.append(title,text);
        return item;
      }));
      $("gapCsv").disabled=false;
    }catch{put("gapNote","Не удалось сверить события. Загрузите отчёт заново.")}
    finally{$("gapLoad").disabled=false}
  };
  $("gapCsv").onclick=()=>{
    const {head:h,rows}=report;
    const lines=["snapshot_boot,first_event,last_event,open_event,close_event,cause,start_boot,start_us,end_boot,end_us,duration_us,state,missing_readings"];
    for(const r of rows)lines.push([h.boot,h.first,h.last,r.id,r.close,r.kind,r.boot,r.begin,r.endBoot,r.end,r.duration,r.state,"unknown"].join(","));
    const a=document.createElement("a");
    a.href=URL.createObjectURL(new Blob([lines.join("\r\n")+"\r\n"],{type:"text/csv;charset=utf-8"}));
    a.download="ble-gaps-"+h.boot+"-"+h.last+".csv";
    a.click();
    setTimeout(()=>URL.revokeObjectURL(a.href),30000);
  };
}
// Each loss occupies one slot. Appends beyond the first response's
// boundary are harmless. A replaced slot has a strictly newer ID.
async function readLossReport(){
  const rows=[];
  let head,events=0,replaced=16317;
  const require=v=>{if(!v)throw Error("snapshot")};
  for(let page=0;!head||rows.length<head.count;page++){
    const part=await api("/api/v1/losses?page="+page);
    require(part.page===page&&Number.isInteger(part.count)&&part.count>=0&&part.count<=16317&&
      Array.isArray(part.rows)&&part.rows.length===Math.min(63,part.count-page*63));
    require([part.raw,part.events,part.raw_without_detail,part.events_without_detail,part.boot,part.last].every(lossNumber));
    if(!head)head=part;
    require(typeof part.volume==="string"&&/^[0-9a-f]{48}$/.test(part.volume)&&part.volume===head.volume&&part.boot===head.boot&&
      part.count>=head.count&&BigInt(part.last)>=BigInt(head.last)&&BigInt(part.raw)>=BigInt(head.raw)&&BigInt(part.events)>=BigInt(head.events));
    for(const r of part.rows){
      if(rows.length===head.count)break;
      require([r.id,r.boot,r.mono_us,r.seq].every(lossNumber)&&r.boot!=="0"&&r.seq!=="0"&&
        [1,2].includes(r.stream)&&Number.isInteger(r.version)&&r.version>0&&r.version<=4294967295);
      if(r.id!==String(rows.length+1)){
        require(head.count===16317&&r.stream===1&&events===0&&r.id===String(replaced+1));
        replaced++;
      }
      if(r.stream===2)events++;
      rows.push(r);
    }
    put("lossNote","Прочитано "+rows.length+" из "+head.count);
  }
  require(head.last===String(head.count<16317?head.count:replaced));
  require(BigInt(head.events)-BigInt(head.events_without_detail)===BigInt(events)&&
    BigInt(head.raw)-BigInt(head.raw_without_detail)===BigInt(rows.length-events));
  return {head,rows};
}
if(page==="system"){
  let report,offset=0;
  function drawLosses(){
    const {rows}=report;
    $("lossPages").hidden=!rows.length;
    $("lossPrev").disabled=offset===0;
    $("lossNext").disabled=offset+63>=rows.length;
    put("lossPage",(offset+1)+"–"+Math.min(offset+63,rows.length)+" из "+rows.length);
    $("lossRows").replaceChildren(...rows.slice(offset,offset+63).map(r=>{
      const item=document.createElement("details"),title=document.createElement("summary"),text=document.createElement("p");
      title.textContent=(r.stream===1?"Показание":"Событие")+" № "+r.seq+" · запуск "+r.boot+" · "+r.mono_us+" мкс";
      text.textContent="Поток "+r.stream+" · версия "+r.version+" · запись о потере № "+r.id+". Вытеснена одна запись. Восстановление не подтверждено.";
      item.append(title,text);
      return item;
    }));
  }
  $("lossPrev").onclick=()=>{offset-=63;drawLosses()};
  $("lossNext").onclick=()=>{offset+=63;drawLosses()};
  $("lossLoad").onclick=async()=>{
    $("lossLoad").disabled=$("lossCsv").disabled=$("lossPages").hidden=true;
    $("lossRows").replaceChildren();
    report=null;
    put("lossNote","Чтение журнала…");
    try{
      report=await readLossReport();
      const {head:h}=report;
      put("lossNote","Снимок за запуск № "+h.boot+". Показаний вытеснено "+h.raw+", без подробностей "+h.raw_without_detail+". Событий вытеснено "+h.events+", без подробностей "+h.events_without_detail+".");
      offset=0;
      drawLosses();
      $("lossCsv").disabled=false;
    }catch{put("lossNote","Не удалось получить единый снимок. Загрузите отчёт заново.")}
    finally{$("lossLoad").disabled=false}
  };
  $("lossCsv").onclick=()=>{
    const {rows,head:h}=report;
    const lines=["kind,snapshot_boot,stream,boot,mono_us,seq,version,loss_id,count,cause,recovery"];
    for(const r of rows)lines.push(["record",h.boot,r.stream===1?"raw":"event",r.boot,r.mono_us,r.seq,r.version,r.id,1,"evicted","unknown"].join(","));
    for(const [stream,count] of [["raw",h.raw_without_detail],["event",h.events_without_detail]]){
      if(count!=="0")lines.push(["without_detail",h.boot,stream,"","","","","",count,"evicted","unknown"].join(","));
    }
    const a=document.createElement("a");
    a.href=URL.createObjectURL(new Blob([lines.join("\r\n")+"\r\n"],{type:"text/csv;charset=utf-8"}));
    a.download="losses-"+h.boot+"-"+h.last+".csv";
    a.click();
    setTimeout(()=>URL.revokeObjectURL(a.href),30000);
  };
}
async function pollLosses(){
  if(lossBusy)return;
  lossBusy=true;
  const start=performance.now();
  try{
    const data=await api("/api/v1/losses");
    const left=6000-(performance.now()-start);
    if(!online||document.hidden||left<=0)return showLosses(null);
    showLosses(data);
    lossExpiry=setTimeout(()=>showLosses(null),left);
  }catch{showLosses(null)}
  finally{lossBusy=false}
}
async function update(){
  const start=performance.now();
  let s;
  try{s=await api("/api/status");answered=true}
  catch(e){
    globalThis.afTime?.(null);
    answered=true;online=false;
    if(page==="index"){paint();showLosses(null)}
    else if(page==="history")paint();
    else put("pill",describe.offline);
    throw e;
  }
  if(!online&&page!=="history")notice("");
  online=true;
  globalThis.afTime?.(s.time_ok===true?s.now_utc:null);
  snapshot=s;
  receivedAt=start;
  put("wifi",s.setup_closing?"Точка настройки закрывается":s.wifi_connected?"Подключено":s.setup_active?"Точка настройки":"Нет связи");
  put("clock",s.time_ok&&Number.isFinite(s.now_utc)?date(s.now_utc*1000).slice(0,19):"Не синхронизировано");
  put("source",quality[s.time_quality]||"Неизвестен");
  put("boot",num(s.boot_count));
  put("received",num(s.ble_rx_total));
  put("bad",num(s.ble_bad_total));
  put("uptime",Math.floor(s.uptime_s/3600)+" ч "+Math.floor(s.uptime_s%3600/60)+" мин");
  if(page==="index"){
    put("target",s.target||"Нет привязки");
    paint();
    if(!initialRead)await pollLosses();
  }else if(page==="history"){
    paint();
  }else{
    put("pill",s.wifi_connected?"Wi-Fi подключён":"Шлюз на связи");
    renderDevices(await api("/api/ble/cands"));
  }
}
function renderDevices(data){
  const labels={list:"Выбор из списка",scan:"Поиск",opening:"Подключение",confirming:"Проверка прибора",live:"Подключён",wait:"Ожидание",stopping:"Остановка поиска",forgetting:"Удаление привязки"};
  devices=data;
  put("target",data.tgt?[data.tgt.name,data.tgt.addr].filter(Boolean).join(" · "):"Нет привязки");
  put("radio",labels[data.state]||"Неизвестно");
  $("forget").disabled=!data.tgt;
  $("cancel").hidden=data.state!=="list"||!data.tgt;
  $("scan").disabled=!["list","wait","live"].includes(data.state);
  put("note",data.note==="incomplete"?"Получена часть объявлений. Повторите поиск.":data.scan.active?"Идёт поиск, до 20 секунд":data.state==="list"&&!data.cands.length?"Приборы не найдены":"");
  const rows=data.cands.map(c=>{
    const btn=document.createElement("button");
    btn.className="btn";
    btn.textContent=(c.name||c.kind)+" · "+c.addr+" · "+c.rssi+" дБм · № "+c.tok;
    btn.disabled=!["list","scan"].includes(data.state);
    btn.onclick=()=>choose("select",{gen:data.gen,tok:c.tok},btn.textContent);
    return btn;
  });
  $("list").replaceChildren(...rows);
}
function command(action,body,prompt){
  if(busy||!devices||!online||!confirm(prompt))return;
  work(async()=>{
    put("result","");
    await api("/api/ble/"+action,body);
    put("result","Команда принята. Проверьте состояние привязки.");
    await update();
  });
}
function choose(action,body,label){
  command(action,{...body,confirm_clear:true},"Подключить "+label+"? После проверки изменится привязка. История сохранится.");
}
if(page==="system"){
  $("scan").onclick=()=>command("rescan",{replace:devices?.state==="live"},devices?.state==="live"?"Прервать приём и начать поиск?":"Начать поиск приборов?");
  $("forget").onclick=()=>command("forget",{confirm:true},"Удалить привязку "+devices?.tgt?.addr+"? Автоподключение прекратится. История сохранится.");
  $("cancel").onclick=()=>command("cancel",{},"Вернуться к выбранному прибору?");
  $("manual").onsubmit=e=>{
    e.preventDefault();
    const f=e.target.elements;
    const addr=f.addr.value.trim();
    choose("manual",{addr,atype:Number(f.atype.value)},addr);
  };
  $("sync").onclick=()=>work(async()=>{
    if(!confirm("Установить на шлюзе время этого устройства?"))return;
    await api("/api/time",{epoch_ms:Date.now(),manual:true});
    await update();
  });
  const apReveal=$("apReveal"),apKey=$("apKey");
  let expiry,serial=0;
  function hideKey(){
    ++serial;
    clearTimeout(expiry);
    apKey.textContent="";
    apKey.hidden=true;
    apReveal.textContent="Показать пароль";
    apReveal.setAttribute("aria-expanded","false");
  }
  apReveal.onclick=()=>{
    if(!apKey.hidden){hideKey();return}
    work(async()=>{
      const attempt=++serial;
      const {pass}=await api("/api/local-ap/show",{});
      if(attempt!==serial||document.hidden||$("network").hidden)return;
      if(!/^[a-zA-Z0-9_-]{12}$/.test(pass))throw Error("Не удалось получить пароль");
      apKey.textContent=pass;
      apKey.hidden=false;
      apReveal.textContent="Скрыть пароль";
      apReveal.setAttribute("aria-expanded","true");
      expiry=setTimeout(hideKey,15000);
    });
  };
  window.addEventListener("pagehide",hideKey);
  window.addEventListener("hashchange",hideKey);
  document.addEventListener("visibilitychange",hideKey);
  let editRevision;
  $("station").oninput=()=>{editRevision??=snapshot?.wifi_rev};
  $("station").onsubmit=e=>{
    e.preventDefault();
    const f=e.target.elements;
    if(!confirm("Сохранить сеть и перезапустить шлюз?"))return;
    work(async()=>{
      const ssid=f.ssid.value,pass=f.pass.value;
      f.pass.value="";
      let saved;
      try{
        saved=await api("/api/connect",{ssid,pass},editRevision??snapshot?.wifi_rev);
        if(saved.ok!==true)throw Error("Нет подтверждения записи.");
      }catch(e){
        if(!e.retryInput){
          for(const element of f)element.disabled=true;
          put("result","Обновите страницу и сверьте состояние шлюза перед повтором.");
        }
        throw e;
      }
      editRevision=undefined;
      if(saved.changed===false){
        put("result","Эта сеть уже сохранена. Перезапуск не требуется.");
        return;
      }
      restarting=true;
      put("pill","Перезапуск");
      put("result","Настройки приняты. Откройте шлюз по адресу в новой сети.");
    });
  };
}
// Keep local expiry running while the single HTTP owner is reading history.
let polling=null,reading=false,initialRead=false;
function refresh(){
  if(document.hidden||reading||polling)return;
  polling=update().catch(()=>{online=false;paint()}).finally(()=>{polling=null});
}
if(page==="system"){
  work(update);
  setInterval(()=>{if(!document.hidden)work(update,true)},2000);
  document.addEventListener("visibilitychange",()=>{if(!document.hidden){online=false;work(update,true)}});
}else{
  setInterval(paint,200);
  setInterval(refresh,2000);
  document.addEventListener("visibilitychange",()=>{paint();refresh()});
  refresh();
}
let batch=null,stack=[],selection=[],current=[],groups=new Map();
function regroup(){
  const utc=$("axis").value==="utc";
  groups=series(batch.rows,utc);
  $("group").replaceChildren(...Array.from(groups.keys(),(k,i)=>new Option((i+1)+". "+k.slice(0,k.lastIndexOf(" · ")),k)));
  selection=[];
  draw();
}
function choosePoint(i){
  selection=selection.length===1?[selection[0],i].sort((a,b)=>a-b):[i];
  draw();
}
function draw(){
  if(!batch)return;
  const utc=$("axis").value==="utc",metric=$("metric").value;
  current=groups.get($("group").value)??[];
  const hidden=utc?batch.rows.filter(r=>r.utc_us===null).length:0;
  put("identity","Срез "+batch.root+" · "+$("group").value);
  put("page","Журнал · страница "+(stack.length+1)+" · регистраций "+batch.details.length+
      (hidden?" · без даты "+hidden+" (доступны на шкале от включения)":""));
  const svg=$("plot"),table=$("rows");
  svg.replaceChildren();table.replaceChildren();
  put("trackNote","Точек в ряду "+current.length+" · "+$("metric").selectedOptions[0].textContent);
  put("pick","");
  $("csv").disabled=!current.length||selection.length===1;
  put("csv",selection.length===2?"CSV выделения":"CSV");
  put("metricName",({rate_usvh:"Мощность дозы, мкЗв/ч",cps:"Скорость счёта, имп/с",pulses_2s:"Импульсы за 2 с",battery_pct:"Заряд AtomFast, %",temp_c:"Температура AtomFast, °C"})[metric]);
  if(!current.length){put("trackNote",utc?"Нет показаний с датой":"Нет показаний");return}
  const x=current.map(r=>Number(utc?r.utc_us:r.mono_us)/1e6),y=current.map(r=>r[metric]);
  const lo=Math.min(...x),hi=Math.max(...x);
  const valid=y.filter(Number.isFinite);
  if(!valid.length){put("trackNote","Нет данных для этой величины");return}
  const a=Math.min(...valid),b=Math.max(...valid),pad=Math.max((b-a)/8,Math.abs(b)*0.01,0.001);
  const ymin=a>=0?Math.max(0,a-pad):a-pad,ymax=b+pad;
  const w=Math.max(320,Math.min(1100,svg.clientWidth||800)),right=w-16;
  svg.setAttribute("viewBox","0 0 "+w+" 225");
  const X=i=>lo===hi?w/2:80+(x[i]-lo)*(right-80)/(hi-lo);
  const Y=i=>184-(y[i]-ymin)*162/(ymax-ymin);
  const stamp=v=>utc?date(v*1000).slice(11,19):"+"+num(v)+" с";
  function add(tag,attrs,text){
    const n=document.createElementNS(svg.namespaceURI,tag);
    for(const [k,v] of Object.entries(attrs))n.setAttribute(k,v);
    if(text!==undefined)n.textContent=text;
    svg.append(n);return n;
  }
  const ticks=Math.max(2,Math.floor((right-80)/90));
  for(let j=0;j<=ticks;j++){
    const tx=80+(right-80)*j/ticks;
    add("line",{x1:tx,x2:tx,y1:22,y2:184});
    if(j&&j<ticks&&lo!==hi&&w>500&&stamp(lo).length<10)add("text",{x:tx,y:211,"text-anchor":"middle"},stamp(Math.round(lo+(hi-lo)*j/ticks)));
  }
  for(let j=0;j<=5;j++){
    add("line",{x1:80,x2:right,y1:184-32.4*j,y2:184-32.4*j});
    add("text",{x:74,y:189-32.4*j,"text-anchor":"end"},(ymin+(ymax-ymin)*j/5).toLocaleString("ru-RU",{maximumSignificantDigits:4}));
  }
  add("text",{x:80,y:211},stamp(lo));
  if(lo!==hi)add("text",{x:right,y:211,"text-anchor":"end"},stamp(hi));
  current.forEach((r,i)=>{
    const chosen=selection.length&&i>=selection[0]&&i<=selection.at(-1);
    const tr=table.insertRow();
    if(chosen)tr.className="chosen";
    const b=document.createElement("button");b.className="btn";b.textContent=r.seq;b.onclick=()=>choosePoint(i);
    tr.insertCell().append(b);
    for(const cell of [r.stream,r.source,r.boot,r.revision,"+"+num(Number(r.mono_us)/1e6)+" с",r.utc_us===null?"—":date(Number(r.utc_us)/1000),quality[r.time_quality],num(r.rate_usvh),num(r.cps),num(r.pulses_2s),num(r.battery_pct),num(r.temp_c)])tr.insertCell().textContent=cell;
    if(!Number.isFinite(y[i]))return;
    const prev=current[i-1],derived=utc&&r.time_quality==="derived";
    if(connected(prev,r,utc)&&Number.isFinite(y[i-1])){
      add("line",{x1:X(i-1),x2:X(i),y1:Y(i-1),y2:Y(i),class:"data"+(derived||utc&&prev.time_quality==="derived"?" derived":"")});
    }
    const dot=add("circle",{cx:X(i),cy:Y(i),r:current.length>30&&w<540?2:3.5,class:(chosen?"chosen ":"")+(derived?"derived":"")});
    if(!chosen&&!derived&&connected(prev,r,utc)&&Number.isFinite(y[i-1])&&current[i+1]&&connected(r,current[i+1],utc)&&Number.isFinite(y[i+1]))dot.setAttribute("data-inner","1");
    dot.append(add("title",{},r.seq+" · "+stamp(x[i])+" · "+num(y[i])+" · "+quality[r.time_quality]));
    dot.onclick=()=>choosePoint(i);
  });
  if(selection.length===1)put("pick","Выберите конец интервала");
  if(selection.length===2)put("pick","Выбрано показаний "+(selection[1]-selection[0]+1));
}
function showPage(data){
  batch=data;
  const list=$("historyGaps");
  list.replaceChildren();
  const note=text=>{
    const item=document.createElement("li");
    item.textContent=text;
    list.append(item);
  };
  for(const g of data.gaps)note("Поток "+g.stream+" · № "+g.first+" · "+
    (g.scope==="registration"?"отсутствует регистрация":"пропуск редакций "+g.revision_first+"–"+g.revision_last));
  for(const r of data.detached)note("Поток "+r.stream+" · № "+r.seq+" · редакция "+r.revision+
    " после разрыва, вне графика · "+num(r.rate_usvh)+" мкЗв/ч");
  put("gapSummary",(data.incomplete?"Детализация неполная. ":"")+
    "Пропусков на странице "+data.gaps.length+". Отдельных редакций "+data.detached.length+
    ". Регистраций с дополнительными редакциями "+data.details.filter(k=>k.more).length+".");
  $("older").disabled=!data.next;
  $("newer").hidden=$("newer").disabled=!stack.length;
  $("pageCsv").disabled=!data.rows.length&&!data.detached.length;

  regroup();
}
async function load(older,initial=false){
    if(reading)return;
    reading=true;initialRead=initial;
    const root=older?batch.root:"0",before=older?batch.next:"0";
    $("fullCsv").disabled=true;
    for(const id of ["older","newer","csv","pageCsv","recent"])$(id).disabled=true;
    try{
      await polling;
      if(initial&&!online){
        put("page","Когда шлюз будет доступен, нажмите «Последние».");
        return;
      }
      put("page","Чтение журнала…");
      // Start the first graph before the independent loss summary.
      const request=api("/api/v1/history?kind=1&root="+root+"&before="+before);
      if(initial)void pollLosses();
      const data=await request;
      validatePage(data,root,before);
      if(older)stack.push(batch);else stack=[];
      showPage(data);
    }catch(e){
      batch=null;stack=[];current=[];selection=[];groups.clear();
      for(const id of ["rows","plot","historyGaps","group"])$(id).replaceChildren();
      for(const id of ["trackNote","gapSummary","pick","identity"])put(id,"");
      put("page","Просмотр остановлен. "+e.message+" Для нового среза нажмите «Последние».");

      $("csv").disabled=true;
    }finally{
      reading=false;
      $("fullCsv").disabled=$("recent").disabled=false;
      initialRead=false;
      if(!initial||online)refresh();
    }
}
function downloadHistory(rows){
  if(!rows.length||!batch)return;
  const csv=historyCsv(rows,batch.incomplete||batch.gaps.length>0);
  const a=document.createElement("a");
  a.href=URL.createObjectURL(new Blob([csv],{type:"text/csv;charset=utf-8"}));
  a.download="F1-history-1-page-"+batch.root+"-"+(stack.length+1)+".csv";
  a.click();
  setTimeout(()=>URL.revokeObjectURL(a.href),30000);
}
if(page==="index"){
  const metric=$("metric");
  const buttons=Array.from(metric.options||[],option=>{
    const b=document.createElement("button");
    b.textContent=option.textContent;
    b.onclick=()=>{metric.value=option.value;metric.onchange();sync()};
    return b;
  });
  function sync(){buttons.forEach((b,i)=>b.setAttribute("aria-pressed",String(i===metric.selectedIndex)))}
  $("units").replaceChildren(...buttons);sync();
  $("markers").onchange=()=>{$("plot").classList.toggle("sparse",!$("markers").checked)};
  let timer;
  globalThis.addEventListener?.("resize",()=>{clearTimeout(timer);timer=setTimeout(draw,100)});
  $("fullCsv").onclick=async()=>{
    if(reading)return;
    reading=true;
    $("recent").disabled=true;
    $("fullCsv").disabled=true;
    put("fullStatus","Чтение и проверка полного среза…");
    try{
      await polling;
      const {fullHistory}=await import("./full.js?v=2cb99002815de8fe030b");
      const file=await fullHistory();
      const a=document.createElement("a");
      a.href=URL.createObjectURL(file);
      a.download="F1-history-1.csv";
      a.click();
      setTimeout(()=>URL.revokeObjectURL(a.href),30000);
      put("fullStatus","Срез проверен. Файл передан браузеру. Повторная выгрузка доступна через 180 с от начала предыдущей.");
    }catch(e){
      put("fullStatus","Выгрузка остановлена. Файл не создан. "+e.message);
    }finally{
      reading=false;
      $("fullCsv").disabled=$("recent").disabled=false;
      refresh();
    }
  };
  $("pageCsv").onclick=()=>{
    const rows=[...batch.rows,...batch.detached.map(r=>({...r,projection:"detached"}))];
    rows.sort((a,b)=>BigInt(a.order)<BigInt(b.order)?-1:BigInt(a.order)>BigInt(b.order)?1:0);
    downloadHistory(rows);
  };
  $("csv").onclick=()=>downloadHistory(selection.length===2?current.slice(selection[0],selection[1]+1):current);
  $("older").onclick=()=>load(true);
  $("newer").onclick=()=>showPage(stack.pop());
  $("recent").onclick=()=>load(false);
  $("axis").onchange=()=>{if(batch)regroup()};
  for(const id of ["group","metric"])$(id).onchange=()=>{selection=[];draw()};
  $("reset").onclick=()=>{selection=[];draw()};
  if(!document.hidden)load(false,true);
  else document.addEventListener("visibilitychange",()=>{if(!document.hidden)load(false,true)},{once:true});
}
