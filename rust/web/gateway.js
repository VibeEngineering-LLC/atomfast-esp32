import {renderStream} from "./stream.js";
import {freshness} from "./freshness.js";
const $=id=>document.getElementById(id);
const put=(id,text)=>{if($(id))$(id).textContent=text};
const num=v=>Number.isFinite(v)?v.toLocaleString("ru-RU",{maximumSignificantDigits:7}):"—";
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
try{document.documentElement.dataset.theme=localStorage.getItem("af-theme")||"light"}catch{}
$("theme").onclick=()=>{
  const root=document.documentElement;
  root.dataset.theme=root.dataset.theme==="dark"?"light":"dark";
  try{localStorage.setItem("af-theme",root.dataset.theme)}catch{}
};
async function api(path,body){
  const options={cache:"no-store",signal:AbortSignal.timeout(path.startsWith("/api/v1/readings")?180000:7000)};
  if(body){
    const {token}=await api("/api/csrf-token");
    if(!/^[0-9a-f]{32}$/.test(token))throw Error("Не получено подтверждение сеанса");
    options.method="POST";
    options.headers={"X-CSRF-Token":token,"Content-Type":"application/json"};
    options.body=JSON.stringify(body);
  }
  const r=await fetch(path,options);
  const data=await r.json();
  if(!r.ok||data.ok===false){
    const error=Error(fault[data.error]||"Запрос отклонён, HTTP "+r.status);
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
      if(page!=="history")delivery(null);
      put("pill",describe.offline);
      notice("Нет ответа шлюза. Проверьте состояние перед повтором команды.");
      if(page==="index")paint();
    }else notice(e.message);
  }finally{busy=false}
}
function paint(){
  const {state,sample:r,ageMs}=freshness(snapshot,performance.now()-receivedAt,online);
  put("pill",describe[state]);
  put("state",describe[state]);
  put("age",ageMs===null?"Нет данных":"Последний приём "+Math.floor(ageMs/1000)+" с назад");
  put("rate",num(r?.doserate_usvh));
  put("dose",num(r?.dose_msv));
  put("speed",num(r?.cps));
  put("charge",num(r?.battery));
  put("temperature",r?num(r.temp_c)+" °C":"Температура неизвестна");
  put("pulses",r?num(r.pulses_2s)+" имп. за 2 с":"Нет данных");
  $("rate").className="big "+(r?"ok":"warn");
}
const pgErrors=["","Ошибка сети","Сервер не найден","Режим не поддерживается","Нет доступа к БД","Неверное число итераций","Ошибка протокола","Ошибка сервера","Ошибка запроса","Недостаточно памяти","Ошибка устройства","Ошибка хранилища","Ошибка идентификации","На сервере зарегистрирован другой получатель. Проверьте реквизиты базы"];
const pgPreparation=new Map([["storage","Не удалось прочитать локальное хранилище."],["metadata","Не удалось сверить описания данных."],["limits","Проверьте ограничения размера партии."]]);
let pgExpiry,recipient=null,firstConnection=false;
let editingGeneration=null,profileBound=false,editingBound=false,editingOff=false;
function lockEditorActions(){
  for(const id of ["pgTest","pgFlush","pgDisconnect","pgResume"])$(id).disabled=true;
}
function closeEditor(){
  const form=$("pgEditor");
  form.elements.pass.value="";
  form.reset();
  form.hidden=true;
  editingGeneration=null;
  $("pgSetup").setAttribute("aria-expanded","false");
}
function editDestination(){
  if($("pgSetup").disabled||editingGeneration!==null)return;
  work(async()=>{
    closeRecipient();
    closeEditor();
    const c=await api("/api/pg/config");
    if(document.hidden||$("pgSetup").disabled||![0,2].includes(c.mode)||
       typeof c.generation!=="string"||!/^(0|[1-9][0-9]{0,19})$/.test(c.generation)||
       typeof c.pg_pass_set!=="boolean"||!Number.isInteger(c.port)||
       ![c.host,c.user,c.db].every(v=>typeof v==="string")){
      put("pgResult","Настройки недоступны. Обновите состояние шлюза.");return;
    }
    const form=$("pgEditor"),f=form.elements;
    for(const key of ["host","port","db","user"])f[key].value=c[key];
    f.pass.required=!c.pg_pass_set;
    put("pgPassHint",c.pg_pass_set?"Пароль сохранён. При смене сервера, порта, базы или пользователя введите пароль заново.":"Введите пароль для доступа к базе.");
    showConflict(null);
    editingGeneration=c.generation;
    editingBound=profileBound;
    editingOff=c.mode===0;
    put("pgConfigHint",editingBound
      ?(editingOff?"Отправка останется отключённой до возобновления передачи.":"Перед отправкой шлюз сверит получателя. При несовпадении показания останутся в очереди.")
      :"Для отправки выбраны исходные показания. После сохранения отдельно установите соединение и подтвердите получателя.");
    lockEditorActions();
    $("pgSetup").setAttribute("aria-expanded","true");
    put("pgResult","");
    form.hidden=false;
    f.host.focus();
  });
}
function saveDestination(event){
  event.preventDefault();
  if(busy||restarting||editingGeneration===null||document.hidden||$("pgSetup").disabled)return;
  const f=event.target.elements;
  const setup={generation:editingGeneration,host:f.host.value,port:f.port.valueAsNumber,db:f.db.value,user:f.user.value};
  const pass=f.pass.value;
  f.pass.value="";
  work(async()=>{
    put("pgResult","Сохранение настроек…");
    try{
      const saved=await api("/api/pg/config",editingBound?{setup,pass,bound:true}:{setup,pass});
      if(saved.persisted!==true)throw Error();
      closeEditor();
      put("pgResult",editingBound?(editingOff?"Настройки сохранены. Отправка отключена.":"Настройки сохранены. Для отправки нужна проверка получателя."):"Настройки сохранены. Для первой привязки выберите «Установить соединение».");
    }catch(e){
      if(e.reason==="stale"||e.reason==="bound"){
        closeEditor();
        put("pgResult","Настройки изменились. Откройте их заново.");
      }else put("pgResult",e.reason==="incomplete"?"Введите пароль для указанного получателя.":"Сохранение не подтверждено. Проверьте поля и состояние шлюза.");
    }finally{await pollDelivery()}
  });
}
function closeRecipient(){
  recipient=null;
  $("pgDestination").hidden=true;
  $("pgAccept").disabled=true;
  $("pgResume").setAttribute("aria-expanded","false");
  for(const field of ["pgAddress","pgDatabase","pgUser"])put(field,"");
}
function showRecipient(){
  if(busy||restarting||$("pgResume").disabled)return;
  const first=firstConnection;
  work(async()=>{
    closeEditor();
    closeRecipient();
    put("pgResult","Чтение настроек…");
    try{
      const c=await api("/api/pg/config");
      if($("pgResume").disabled||document.hidden||first!==firstConnection||c.mode!==(first?2:0)){
        put("pgResult","Проверьте состояние передачи заново.");return;
      }
      if(c.pg_pass_set!==true||c.send_raw!==true||!Number.isInteger(c.port)||c.port<1||c.port>65535||
        ![c.host,c.db,c.user].every(v=>typeof v==="string"&&v.length>0)||
        typeof c.generation!=="string"||!/^[1-9][0-9]{0,19}$/.test(c.generation)){
        put("pgResult","Заполните настройки БД и выберите передачу исходных показаний.");return;
      }
      const {generation,host,port,db,user}=c;
      recipient={generation,host,port,db,user};
      put("pgAccept",first?"Привязать базу":"Включить передачу");
      put("pgAddress",host+":"+port);
      put("pgDatabase",db);
      put("pgUser",user);
      put("pgResult","");
      $("pgResume").setAttribute("aria-expanded","true");
      $("pgDestination").hidden=false;
      $("pgAccept").disabled=false;
      $("pgCancel").focus();
    }catch{put("pgResult","Не удалось прочитать настройки БД.")}
  });
}
function acceptRecipient(){
  if(busy||restarting||!recipient||document.hidden)return;
  const resume=recipient, first=firstConnection;
  closeRecipient();
  work(async()=>{
    put("pgResult","Проверка настроек…");
    try{
      if(first){
        const accepted=await api("/api/pg/connect",resume);
        if(accepted.started!==true)throw Error();
        put("pgResult","Запрошена первая привязка. Проверьте состояние передачи.");
        return;
      }
      const response=await api("/api/pg/config",{resume});
      if(response.persisted!==true)throw Error();
      put("pgResult","Передача включена. Для отправки нужен допуск сервера.");
    }catch(e){
      const messages=new Map([
        ["stale","Настройки изменились. Проверьте получателя заново."],
        ["unbound","Нет привязки к БД. Сначала установите соединение."],
        ["incomplete","Проверьте настройки БД и выбор показаний."],
        ["busy","Шлюз занят. Проверьте получателя позже."]
      ]);
      put("pgResult",messages.get(e.reason)||"Включение не подтверждено. Проверьте состояние передачи.");
    }finally{await pollDelivery()}
  });
}
let proposalKey=null,pendingSwitch=null;
function showConflict(detail,status){
  const id=v=>typeof v==="string"&&/^[0-9a-f]{48}$/.test(v);
  const counter=v=>typeof v==="string"&&/^[1-9][0-9]{0,19}$/.test(v)&&
    (v.length<20||v<="18446744073709551615");
  const valid=v=>id(v?.target)&&!/^0+$/.test(v.target)&&counter(v.generation)&&counter(v.revision);
  const describe=v=>v.target+"\nПоколение "+v.generation+"\nРедакция привязки "+v.revision;
  const ok=id(detail?.key)&&valid(detail.current)&&valid(detail.proposed)&&
    describe(detail.current)!==describe(detail.proposed);
  proposalKey=ok?detail.key:null;
  put("pgPrevious",ok?describe(detail.current):"");
  put("pgCandidate",ok?describe(detail.proposed):"");
  $("pgConflict").hidden=!ok;
  $("pgReject").disabled=!ok;
  const reason=!ok?"":status.raw_unconfirmed!==0?"Сначала завершите сверку записей с прежней базой.":
    BigInt(detail.proposed.revision)<=BigInt(detail.current.revision)?"Нужна более новая редакция привязки.":
    !status.test_ready?"Дождитесь готовности проверки.":"После смены шлюз заново сверит сохранённые показания с выбранной базой.";
  put("pgSwitchHint",reason);
  $("pgConfirm").disabled=!ok||status.raw_unconfirmed!==0||!status.test_ready||
    BigInt(detail.proposed.revision)<=BigInt(detail.current.revision);
}
function confirmRecipient(){
  if(!proposalKey||document.hidden||busy||restarting||$("pgConfirm").disabled)return;
  const key=proposalKey;
  if(!confirm("Сменить получателя на указанную базу?\n"+$("pgCandidate").textContent+
    "\nШлюз повторно проверит получателя. Подтверждения прежней базы использоваться не будут."))return;
  work(async()=>{
    showConflict(null);
    try{
      const result=await api("/api/pg/confirm",{key});
      if(result.started!==true)throw Error();
      pendingSwitch=key;
      put("pgResult","Запрошена повторная проверка получателя. Дождитесь результата.");
    }catch(e){
      const messages=new Map([
        ["stale","Предложение устарело. Сверьте получателя заново."],
        ["debt","Остались неподтверждённые записи для прежней базы."],
        ["revision","Нужна более новая редакция привязки."]
      ]);
      put("pgResult",messages.get(e.reason)||"Смена не подтверждена. Проверьте состояние передачи.");
    }finally{await pollDelivery()}
  });
}
function rejectRecipient(){
  if(!proposalKey||document.hidden||busy||restarting)return;
  const key=proposalKey;
  work(async()=>{
    showConflict(null);
    try{
      const result=await api("/api/pg/cancel",{key});
      if(result.cancelled!==true)throw Error();
      put("pgResult","Смена получателя отменена. Отправка остановлена.");
    }catch(e){
      put("pgResult",e.reason==="stale"?"Проверка устарела. Сверьте получателя заново.":"Отмена не подтверждена. Проверьте состояние шлюза.");
    }finally{await pollDelivery()}
  });
}
function delivery(s,remaining=6000){
  clearTimeout(pgExpiry);
  const counts=s?.raw_states;
  const total=Array.isArray(counts)&&counts.length===7&&counts.every(n=>Number.isInteger(n)&&n>=0&&n<=97965)
    ?counts.reduce((a,b)=>a+b,0):null;
  const consistent=total!==null&&total<=97965&&counts[3]===s.raw_stored&&total-counts[4]===s.raw_unconfirmed;
  const valid=consistent&&[0,1,2].includes(s.mode)&&[0,1,2].includes(s.state)&&
    [s.raw_stored,s.raw_unconfirmed].every(n=>Number.isSafeInteger(n)&&n>=0)&&s.raw_stored<=s.raw_unconfirmed&&
    [s.bound,s.connecting,s.ready,s.test_ready,s.auto_blocked,s.flush_pending].every(v=>typeof v==="boolean")&&
    [0,1,2].includes(s.test?.state)&&[s.err,s.test.err].every(n=>Number.isInteger(n)&&n>=0&&n<pgErrors.length)&&
    (s.prepare_error===""||pgPreparation.has(s.prepare_error));
  const warnings=[];
  let state="—",probe="—";
  if(valid){
    pgExpiry=setTimeout(()=>delivery(null),remaining);
    state=s.mode===0?"Отключена":s.mode!==2?"Режим не поддерживается":s.connecting?"Проверка получателя":s.auto_blocked?"Автоотправка остановлена":
      !s.bound&&s.test.state!==1?"База не привязана":s.test.state===1?"Проверка связи":s.state===2?"Идёт отправка":s.flush_pending?"В очереди":
      s.retry_at_us!=null?"Ожидание повтора":s.ready?"Готова":"Не готова";
    probe=["Не запускалась","Выполняется",pgErrors[s.test.err]||"Завершена успешно"][s.test.state];
    if(s.mode===2){
      if(s.prepare_error)warnings.push(pgPreparation.get(s.prepare_error));
      if(s.auto_blocked)warnings.push("Автоотправка остановлена.");
      if(s.err)warnings.push(pgErrors[s.err]+".");
    }
    if(s.raw_stored)warnings.push("БД приняла данные. Для окончательного подтверждения нужна независимая сверка.");
  }else{
    warnings.push("Состояние очереди неизвестно.");
    if(s&&pgPreparation.has(s.prepare_error))warnings.push(pgPreparation.get(s.prepare_error));
  }
  put("pgState",state);
  put("pgProbe",probe);
  put("pgDebt",valid?num(s.raw_unconfirmed):"—");
  put("pgLocal",valid?num(total):"—");
  ["pgQueued","pgSending","pgUnknown","pgStored","pgWitnessed","pgConflicts","pgExempt"]
    .forEach((id,i)=>put(id,valid?num(counts[i]):"—"));
  if(valid&&counts[2])warnings.push("Для записей с неизвестным результатом нужна сверка с получателем.");
  put("pgWarning",warnings.join(" "));
  $("pgWarning").hidden=!warnings.length;
  if(page==="system"){
    if(valid&&pendingSwitch&&!s.connecting){
      put("pgResult",s.switched===pendingSwitch?"Получатель изменён. Показания требуют сверки с новой базой.":"Смена не подтверждена. Проверьте получателя заново.");
      pendingSwitch=null;
    }
    const enabled=valid&&s.mode===2&&!restarting;
    showConflict(enabled&&s.bound&&s.err===13&&s.auto_blocked&&s.proposal===true&&!s.ready&&editingGeneration===null?s.detail:null,s);
    $("pgTest").disabled=!enabled||s.connecting||!s.test_ready||s.test.state===1;
    $("pgFlush").disabled=!enabled||!s.bound||s.connecting||!s.ready||s.flush_pending||s.state===2||!!s.prepare_error;
    const off=valid&&s.mode===0&&!restarting;
    $("pgDisconnect").disabled=!valid||s.mode===0||restarting;
    $("pgDisconnect").hidden=off;
    const first=enabled&&!s.bound;
    const resume=off&&s.bound;
    const editable=(enabled||off)&&!s.connecting&&s.state!==2&&s.test.state!==1;
    profileBound=!!(valid&&s.bound);
    $("pgSetup").hidden=!valid;
    put("pgSetup",profileBound?"Изменить реквизиты":"Настроить PostgreSQL");
    $("pgSetup").disabled=!editable;
    if((!editable||editingBound!==profileBound)&&editingGeneration!==null)closeEditor();
    $("pgResume").hidden=!resume&&!first;
    $("pgResume").disabled=!resume&&!(first&&s.test_ready&&!s.connecting&&s.test.state!==1&&s.state!==2);
    if(recipient&&($("pgResume").disabled||firstConnection!==first))closeRecipient();
    if(editingGeneration!==null)lockEditorActions();
    firstConnection=first;
    put("pgResume",first?"Установить соединение":"Возобновить передачу");
  }
}
async function pollDelivery(){
  const start=performance.now();
  try{
    const status=await api("/api/pg/status");
    if(page==="system"&&status.proposal===true){
      try{status.detail=await api("/api/pg/conflict")}catch{status.detail=null}
    }
    const remaining=6000-(performance.now()-start);
    delivery(!document.hidden&&remaining>0?status:null,remaining);
  }
  catch{delivery(null)}
}
function pgCommand(action){
  if(restarting)return;
  if(busy){put("pgResult","Шлюз занят. Повторите команду.");return}
  const disconnect=action==="config";
  if(disconnect&&!confirm("Остановить отправку в БД? Настройки и локальные записи сохранятся."))return;
  work(async()=>{
    put("pgResult","");
    try{
      await api("/api/pg/"+action,disconnect?{mode:0}:{});
      put("pgResult",disconnect?"Отправка отключена.":action==="test"?"Запрошена проверка связи.":"Отправка запрошена. Дождитесь подтверждения.");
    }catch(e){
      put("pgResult","Выполнение команды не подтверждено. Проверьте состояние перед повтором.");
    }finally{await pollDelivery()}
  });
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
  try{s=await api("/api/status")}
  catch(e){
    online=false;
    delivery(null);
    if(page==="index"){paint();showLosses(null)}
    else put("pill",describe.offline);
    throw e;
  }
  if(!online)notice("");
  online=true;
  snapshot=s;
  receivedAt=start;
  put("wifi",s.setup_closing?"Точка настройки закрывается":s.wifi_connected?"Подключено":s.setup_active?"Точка настройки":"Нет связи");
  put("clock",s.time_ok?date(s.now_utc*1000).slice(0,19):"Не синхронизировано");
  put("source",quality[s.time_quality]||"Неизвестен");
  put("boot",num(s.boot_count));
  put("received",num(s.ble_rx_total));
  put("bad",num(s.ble_bad_total));
  put("uptime",Math.floor(s.uptime_s/3600)+" ч "+Math.floor(s.uptime_s%3600/60)+" мин");
  if(page==="index"){
    put("target",s.target||"Нет привязки");
    paint();
    void pollLosses();
  }else{
    put("pill",s.wifi_connected?"Wi-Fi подключён":"Шлюз на связи");
    renderDevices(await api("/api/ble/cands"));
  }
  await pollDelivery();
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
  $("pgConfirm").onclick=confirmRecipient;
  $("pgReject").onclick=rejectRecipient;
  $("pgSetup").onclick=editDestination;
  $("pgEditor").onsubmit=saveDestination;
  $("pgDiscard").onclick=()=>{closeEditor();$("pgSetup").focus();work(pollDelivery,true)};
  window.addEventListener("pagehide",closeEditor);
  $("pgResume").onclick=showRecipient;
  $("pgAccept").onclick=acceptRecipient;
  $("pgCancel").onclick=()=>{closeRecipient();$("pgResume").focus()};
  $("pgTest").onclick=()=>pgCommand("test");
  $("pgFlush").onclick=()=>pgCommand("flush");
  $("pgDisconnect").onclick=()=>pgCommand("config");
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
  $("station").onsubmit=e=>{
    e.preventDefault();
    const f=e.target.elements;
    if(!confirm("Сохранить сеть и перезапустить шлюз?"))return;
    work(async()=>{
      const ssid=f.ssid.value,pass=f.pass.value;
      f.pass.value="";
      await api("/api/connect",{ssid,pass});
      restarting=true;
      delivery(null);
      put("pill","Перезапуск");
      put("result","Настройки приняты. Откройте шлюз по адресу в новой сети.");
    });
  };
}
if(page!=="history"){
  work(update);
  setInterval(()=>{if(!document.hidden)work(update,true)},2000);
  if(page==="index")setInterval(paint,200);
  document.addEventListener("visibilitychange",()=>{delivery(null);if(!document.hidden){online=false;if(page==="index")paint();work(update,true)}});
}

const receipts=[
  ["unavailable","Нет сведений","uncertain"],
  ["ready","В очереди","pending"],
  ["sending","В обработке","pending"],
  ["unknown","Неизвестно","uncertain"],
  ["stored","Ждёт сверки","pending"],
  ["witnessed","Подтверждено","verified"],
  ["conflict","Конфликт","conflict"],
  ["exempt","Не требуется","exempt"]
];
const receipt=r=>Number.isInteger(r.delivery)&&receipts[r.delivery]||receipts[0];
let batch=null,stack=[],selection=[],current=[];
const group=r=>r.source+"/"+r.boot;
function choosePoint(i){
  selection=selection.length===1?[selection[0],i].sort((a,b)=>a-b):[i];
  draw();
}
function draw(){
  if(!batch)return;
  const utc=$("axis").value==="utc",metric=$("metric").value;
  const groupRows=batch.rows.filter(r=>group(r)===$("group").value);
  current=groupRows.filter(r=>!utc||r.utc_us!==null);
  const hidden=groupRows.length-current.length;
  put("page",(batch.last==="0"?"Журнал пуст":"Записи "+batch.first+"–"+batch.last+" · сохранено "+batch.rows.length)+(hidden?" · без даты "+hidden:""));
  const svg=$("plot"),table=$("rows");
  svg.replaceChildren();table.replaceChildren();
  const absent=BigInt(batch.last)-BigInt(batch.first)+1n-BigInt(batch.rows.length);
  put("trackNote","Верхняя полоса показывает доставку на момент чтения. Редакция привязки "+(batch.binding_revision??"—")+
    ". Во всём диапазоне страницы нет в памяти "+absent+" записей. Их доставка здесь неизвестна.");
  $("deliveryCsv").disabled=!current.length||!lossNumber(batch.binding_revision);
  $("measure").hidden=true;
  put("pick","");
  $("csv").disabled=!current.length||selection.length===1;
  put("csv",selection.length===2?"CSV выделения":"CSV текущей таблицы");
  if(!current.length)return;
  const x=current.map(r=>Number(utc?r.utc_us:r.mono_us)/1e6),y=current.map(r=>r[metric]);
  const lo=Math.min(...x),hi=Math.max(...x);
  const ymin=Math.min(0,...y.filter(Number.isFinite)),ymax=Math.max(ymin+0.001,...y.filter(Number.isFinite));
  const X=i=>lo===hi?420:94+(x[i]-lo)*680/(hi-lo);
  const Y=i=>184-(y[i]-ymin)*162/(ymax-ymin);
  const stamp=v=>utc?date(v*1000).slice(11,19):"+"+num(v)+" с";
  function add(tag,attrs,text){
    const n=document.createElementNS(svg.namespaceURI,tag);
    for(const [k,v] of Object.entries(attrs))n.setAttribute(k,v);
    if(text!==undefined)n.textContent=text;
    svg.append(n);return n;
  }
  for(let j=0;j<3;j++){
    add("line",{x1:94,x2:775,y1:184-81*j,y2:184-81*j});
    add("text",{x:86,y:189-81*j,"text-anchor":"end"},num(ymin+(ymax-ymin)*j/2));
  }
  add("text",{x:94,y:211},stamp(lo));
  if(lo!==hi)add("text",{x:775,y:211,"text-anchor":"end"},stamp(hi));
  const track=add("g",{id:"track"});
  current.forEach((r,i)=>{
    const [,label,tone]=receipt(r);
    const mark=add("rect",{x:X(i)-4,y:3,width:8,height:10,rx:1,class:tone});
    mark.append(add("title",{},r.seq+" · "+label));
    track.append(mark);
    const chosen=selection.length&&i>=selection[0]&&i<=selection.at(-1);
    const tr=table.insertRow();
    if(chosen)tr.className="chosen";
    const b=document.createElement("button");b.className="btn";b.textContent=r.seq;b.onclick=()=>choosePoint(i);
    tr.insertCell().append(b);
    for(const cell of ["+"+num(Number(r.mono_us)/1e6)+" с",r.utc_us===null?"—":date(Number(r.utc_us)/1000),quality[r.time_quality],num(r.rate_usvh),num(r.cps),num(r.pulses_2s),num(r.battery_pct),num(r.temp_c)])tr.insertCell().textContent=cell;
    const status=tr.insertCell();
    status.textContent=label;
    status.className=tone;
    if(!Number.isFinite(y[i]))return;
    const prev=current[i-1],derived=utc&&r.time_quality==="derived";
    if(prev&&Number.isFinite(y[i-1])&&prev.session===r.session&&BigInt(prev.seq)+1n===BigInt(r.seq)&&x[i]>x[i-1]&&x[i]-x[i-1]<3&&BigInt(r.mono_us)-BigInt(prev.mono_us)<3000000n){
      add("line",{x1:X(i-1),x2:X(i),y1:Y(i-1),y2:Y(i),class:"data"+(derived||utc&&prev.time_quality==="derived"?" derived":"")});
    }
    const dot=add("circle",{cx:X(i),cy:Y(i),r:5,class:(chosen?"chosen ":"")+(derived?"derived":"")});
    dot.append(add("title",{},r.seq+" · "+num(y[i])+" · "+quality[r.time_quality]));
    dot.onclick=()=>choosePoint(i);
  });
  if(selection.length===1)put("pick","Выберите конец интервала");
  if(selection.length===2){
    const rows=current.slice(selection[0],selection[1]+1);
    if(rows.some(r=>r.utc_us===null||r.time_quality==="derived")){
      put("pick","Для расчёта требуется подтверждённое время UTC");return;
    }
    const from=Math.floor(Number(rows[0].utc_us)/1e6),to=Math.floor(Number(rows.at(-1).utc_us)/1e6)+1;
    if(to<=from){put("pick","Время изменилось. Уточните границы.");return}
    put("pick",date(from*1000).slice(0,19)+" — "+date(to*1000).slice(0,19)+" UTC, конец не включён");
    $("measure").href="/measure#from="+from+"&to="+to;
    $("measure").hidden=false;
  }
}
function load(pages){
  work(async()=>{
    put("pill","Чтение журнала");
    const data=await api("/api/v1/readings"+(pages.length?"?before="+pages.at(-1):""));
    renderStream(data,receipt,lossNumber);
    batch=data;stack=pages;selection=[];
    const options=[...new Set(batch.rows.map(group))];
    $("group").replaceChildren(...options.map(key=>new Option("Источник "+key.replace("/"," · запуск "),key)));
    $("older").disabled=!data.more;
    $("newer").disabled=!stack.length;
    put("pill","Локальная история");
    draw();
  });
}
if(page==="history"){
  $("deliveryCsv").onclick=()=>{
    const lines=["binding_revision,source,boot,seq,revision,mono_us,utc_us,time_quality,delivery"];
    for(const r of current){
      const values=[batch.binding_revision,r.source,r.boot,r.seq,String(r.revision),r.mono_us];
      if(!values.every(lossNumber)||!(r.utc_us===null||lossNumber(r.utc_us))||!Object.hasOwn(quality,r.time_quality)){
        notice("Проверьте формат показаний перед выгрузкой.");
        return;
      }
      lines.push([...values,r.utc_us??"",r.time_quality,receipt(r)[0]].join(","));
    }
    const a=document.createElement("a");
    a.href=URL.createObjectURL(new Blob([lines.join("\r\n")+"\r\n"],{type:"text/csv;charset=utf-8"}));
    a.download="delivery-"+batch.first+"-"+batch.last+".csv";
    a.click();
    setTimeout(()=>URL.revokeObjectURL(a.href),30000);
  };
  $("csv").onclick=()=>{
    if(!current.length||selection.length===1)return;
    const rows=selection.length===2?current.slice(selection[0],selection[1]+1):current;
    // Only numeric fields, decimal strings and fixed time-quality codes.
    const keys=["seq","revision","source","boot","session","mono_us","utc_us","time_quality","flags","dose_msv","rate_usvh","cps","pulses_2s","battery_pct","temp_c"];
    const csv=[keys.join(","),...rows.map(r=>keys.map(k=>r[k]??"").join(","))].join("\r\n")+"\r\n";
    const a=document.createElement("a");
    a.href=URL.createObjectURL(new Blob([csv],{type:"text/csv;charset=utf-8"}));
    a.download="readings-"+rows[0].seq+"-"+rows.at(-1).seq+".v1.csv";
    a.click();
    setTimeout(()=>URL.revokeObjectURL(a.href),30000);
  };
  $("older").onclick=()=>load([...stack,batch.first]);
  $("newer").onclick=()=>load(stack.slice(0,-1));
  $("recent").onclick=()=>load([]);
  for(const id of ["group","axis","metric"])$(id).onchange=()=>{selection=[];draw()};
  $("reset").onclick=()=>{selection=[];draw()};
  load([]);
}
