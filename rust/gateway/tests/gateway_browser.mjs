// Local UI integration fixture, no access to hardware, no external assets.
import http from "node:http";
import {readFileSync} from "node:fs";
import {spawn} from "node:child_process";
import assert from "node:assert/strict";

const files = new Map(["icon.svg","index.html","system.html","history.html","gateway.css","gateway.js","stream.js","freshness.js","measure.html","measure.css","ui-theme.css","measure.js","measure_form.js"].map(name=>
  ["/"+name,readFileSync(new URL((name==="measure_form.js"?"../src/":"../../web/")+name,import.meta.url),"utf8")]));
const browser=process.argv[2];
assert(browser,"Supply a headless Chromium executable");
const fixture=String.raw`
const by=id=>document.getElementById(id);
const check=(v,m)=>{if(!v)throw Error(m)};
const until=async (predicate,m)=>{
  for(let n=0;n<120;n++){
    if(predicate())return;
    await new Promise(r=>setTimeout(r,20));
  }
  throw Error(m+" "+by("message").textContent);
};
try{
  const page=document.documentElement.dataset.page;
  function fit(){check(document.documentElement.scrollWidth<=innerWidth,"overflow "+page+" "+document.documentElement.scrollWidth)}
  if(page==="index"){
    await until(()=>by("pgDebt")?.textContent==="96","queue summary");
    await until(()=>by("lostRaw")?.textContent==="9007199254740993","exact raw loss");
    check(by("lostEvents").textContent==="13756"&&by("lostEventDetails").textContent==="13756"&&by("lostRawDetails").textContent==="9007199254724676","loss breakdown");
    await until(()=>by("rate").textContent==="0","real zero");
    fit();
    check(by("charge").textContent==="—","charge");
    await until(()=>by("state").textContent==="Устарело","age");
    check(by("rate").textContent==="—","stale value");
    await until(()=>by("rate").textContent==="0","fresh after stale");
    await until(()=>by("lostRaw").textContent==="—"&&!by("lossError").hidden,"loss summary failure");
    check(by("rate").textContent==="0","independent radio");
    await until(()=>!by("message").hidden,"status error");
    check(by("rate").textContent==="—"&&by("state").textContent==="Шлюз недоступен","live value after HTTP 503");
    await until(()=>by("rate").textContent==="0"&&by("message").hidden,"status recovery");
    await until(()=>by("lostRaw").textContent==="9007199254740993"&&by("lossError").hidden,"loss summary recovery");
    location.href="/system";
  }else if(page==="system"){
    await until(()=>by("list").firstChild,"scan");
    fit();
    check(!by("list").querySelector("img"),"name");
    await until(()=>by("lossLoad"),"report control");
    by("lossLoad").click();
    await until(()=>by("lossNote").textContent.includes("заново"),"reject mixed boot");
    check(by("lossCsv").disabled&&!by("lossRows").children.length,"discard partial report");
    by("lossLoad").click();
    await until(()=>!by("lossCsv").disabled,"report recovery");
    check(by("lossRows").children.length===63,"first block");
    by("lossNext").click();
    check(by("lossRows").children.length===1&&by("lossRows").textContent.includes("9007199254740993")&&by("lossNext").disabled,"fixed end");
    fit();
    let blob;
    const createLoss=URL.createObjectURL,clickLoss=HTMLAnchorElement.prototype.click;
    URL.createObjectURL=b=>{blob=b;return createLoss.call(URL,b)};
    HTMLAnchorElement.prototype.click=()=>{};
    by("lossCsv").click();
    const lines=(await blob.text()).trimEnd().split("\r\n");
    check(lines.length===65&&lines[64].includes("9007199254740993")&&lines[64].includes("event")&&lines[64].includes("unknown"),"snapshot csv");
    await until(()=>by("gapLoad"),"gap report control");
    by("gapLoad").click();
    await until(()=>by("gapNote").textContent.includes("заново"),"expired event");
    check(by("gapCsv").disabled&&!by("gapRows").children.length,"no partial gaps");
    by("gapLoad").click();
    await until(()=>!by("gapCsv").disabled,"gaps");
    check(by("gapRows").children.length===3&&by("gapRows").textContent.includes("Переполнение"),"joined events");
    fit();
    blob=null;
    by("gapCsv").click();
    const gapLines=(await blob.text()).trimEnd().split("\r\n");
    check(gapLines.length===4&&gapLines[1].includes("active")&&gapLines[2].includes("1,6000003,2,3,,")&&gapLines[3].includes("overflow")&&gapLines[3].includes("1,4,1,100,96,"),"gap times");
    HTMLAnchorElement.prototype.click=clickLoss;
    URL.createObjectURL=createLoss;
    await until(()=>by("pgSetup")&&!by("pgSetup").disabled,"setup from OFF");
    by("pgSetup").click();
    await until(()=>!by("pgEditor").hidden,"edit destination");
    const form=by("pgEditor").elements;
    check(form.pass.type==="password"&&!form.pass.value&&form.port.value==="5432","password and port");
    form.host.value="primary.test";form.db.value="<db>";form.user.value="reader";form.pass.value="demo-key";
    fit();
    by("pgSave").click();
    await until(()=>by("pgEditor").hidden&&!form.pass.value,"clear credentials");
    check(!document.body.textContent.includes("demo-key"),"no secret");
    await until(()=>by("pgResume").textContent==="Установить соединение"&&!by("pgResume").disabled,"connect button");
    check(by("pgFlush").disabled,"unbound");
    by("pgSetup").click();
    await until(()=>!by("pgEditor").hidden,"edit before connect");
    check(by("pgResume").disabled&&by("pgTest").disabled&&by("pgDisconnect").disabled,"editing old target");
    form.host.value="changed.test";form.pass.value="cancel-key";
    by("pgDiscard").click();
    check(!form.pass.value&&by("pgEditor").hidden,"discard");
    await until(()=>!by("pgResume").disabled,"actions restored");
    by("pgResume").click();
    await until(()=>!by("pgDestination").hidden,"connect preview");
    check(by("pgDatabase").textContent==="<db>"&&by("pgAccept").textContent==="Привязать базу","confirm binding");
    fit();
    by("pgAccept").click();
    await until(()=>by("pgStored")?.textContent==="32","receipts");
    check(by("pgWarning").textContent.includes("независим"),"missing witness");
    check(by("pgUnknown")?.textContent==="9"&&by("pgWitnessed").textContent==="4"&&by("pgSending").textContent==="3"&&by("pgLocal").textContent==="100","separate delivery evidence");
    fit();
    window.confirm=()=>true;
    by("pgTest").click();
    await until(()=>by("pgProbe").textContent.includes("успешно"),"probe");
    check(by("pgDebt").textContent==="96","test is not a receipt");
    by("pgFlush").click();
    await until(()=>by("pgDebt").textContent==="—","invalid response");
    check(by("pgStored").textContent==="—"&&by("pgFlush").disabled&&by("pgTest").disabled,"stale actions");
    check(by("radio").textContent==="Выбор из списка","independent BLE");
    check(by("pgUnknown").textContent==="—"&&by("pgWitnessed").textContent==="—","clear old counters");
    await until(()=>by("pgWarning").textContent.includes("хранилищ"),"local fault");
    check(by("pgFlush").disabled,"not ready");
    check(by("pgUnknown").textContent==="—"&&by("pgLocal").textContent==="—","reject inconsistent states");
    await until(()=>by("pgDebt").textContent==="0","drained");
    check(by("pgWarning").hidden,"warning clear");
    check(by("pgWitnessed").textContent==="100"&&by("pgUnknown").textContent==="0","witnessed");
    window.confirm=()=>false;
    by("pgDisconnect").click();
    window.confirm=()=>true;
    by("pgDisconnect").click();
    await until(()=>by("pgState").textContent==="Отключена","disconnect");
    check(by("pgFlush").disabled&&by("pgTest").disabled,"disabled");
    check(by("pgResume")&&!by("pgResume").disabled,"resume disabled");
    by("pgResume").click();
    await until(()=>!by("pgDestination").hidden,"preview");
    check(by("pgAddress").textContent==="primary.test:5432","preview host");
    check(by("pgDatabase").textContent==="<db>"&&by("pgUser").textContent==="reader","destination");
    fit();
    by("pgCancel").click();
    check(by("pgDestination").hidden,"cancel preview");
    by("pgResume").click();
    await until(()=>!by("pgDestination").hidden,"repeat preview");
    by("pgAccept").click();
    await until(()=>by("pgResult").textContent.includes("изменились"),"stale settings");
    check(by("pgDestination").hidden&&by("pgTest").disabled,"no silent retry");
    by("pgResume").click();
    await until(()=>!by("pgDestination").hidden,"updated destination");
    check(by("pgAddress").textContent==="new.test:5432","updated address");
    by("pgAccept").click();
    await until(()=>by("pgState").textContent==="Не готова","resume pending");
    check(by("pgTest").disabled&&by("pgFlush").disabled&&by("pgDestination").hidden,"not yet granted");
    check(by("pgResult").textContent.includes("допуск"),"no false connection");
    check(!by("pgSetup").disabled&&!by("pgSetup").hidden,"bound edit");
    by("pgSetup").click();
    await until(()=>!by("pgEditor").hidden,"edit existing");
    form.host.value="other.test";form.pass.value="other-key";
    by("pgSave").click();
    await until(()=>by("pgWarning").textContent.includes("другой получатель"),"destination conflict");
    check(by("pgFlush").disabled&&by("pgDebt").textContent==="7"&&!by("pgTest").disabled,"conflict protects queue");
    await until(()=>by("pgConflict")&&!by("pgConflict").hidden,"conflict details");
    check(by("pgPrevious").textContent.includes("01".repeat(24))&&by("pgCandidate").textContent.includes("ab".repeat(24))&&by("pgCandidate").textContent.includes("9007199254740995"),"exact target");
    fit();
    check(by("pgConfirm")?.disabled,"debt blocks switch");
    by("pgReject").click();
    await until(()=>by("pgConflict").hidden&&by("pgResult").textContent.includes("отменена"),"cancel choice");
    check(by("pgDebt").textContent==="7"&&by("pgFlush").disabled,"cancel leaves queue");
    by("pgTest").click();
    await until(()=>!by("pgConflict").hidden&&!by("pgConfirm").disabled,"eligible recipient");
    window.confirm=()=>false;
    by("pgConfirm").click();
    check(!by("pgConflict").hidden,"decline confirmation");
    window.confirm=()=>true;
    by("pgConfirm").click();
    await until(()=>by("pgConflict").hidden&&by("pgResult").textContent.includes("повторная проверка"),"pending confirmation");
    check(by("pgFlush").disabled,"no early send");
    await until(()=>by("pgResult").textContent.includes("Получатель изменён"),"switch recorded");
    fit();
    check(by("pgUnknown").textContent==="96"&&by("pgWitnessed").textContent==="0","forget previous receipts");
    window.confirm=()=>false;
    by("list").firstChild.click();
    window.confirm=()=>true;
    by("list").firstChild.click();
    await until(()=>by("result").textContent,"select");
    location.href="/history";
  }else if(page==="history"){
    await until(()=>by("rows").rows.length===3,"rows");
    fit();
    check(by("plot").querySelectorAll("line.data").length===1,"gap");
    let file;
    const create=URL.createObjectURL,click=HTMLAnchorElement.prototype.click;
    URL.createObjectURL=b=>{file=b;return create.call(URL,b)};
    HTMLAnchorElement.prototype.click=()=>{};
    check(by("track")?.querySelectorAll("rect").length===3,"delivery marks");
    check(by("rows").textContent.includes("Подтверждено")&&by("rows").textContent.includes("Ждёт сверки")&&by("rows").textContent.includes("Неизвестно"),"states");
    check(by("trackNote").textContent.includes("9007199254740995")&&by("trackNote").textContent.includes("нет в памяти 1"),"revision and holes");
    check(by("streamScale")?.querySelectorAll("rect.evicted").length===1,"eviction marker");
    check(by("streamNote").textContent.includes("по № 1")&&by("streamNote").textContent.includes("вытеснено 1"),"no receipt past pending");
    by("streamCsv").click();
    const stream=(await file.text()).trimEnd().split("\r\n");
    check(stream.length===5&&stream[3]==="9007199254740995,3,1,,3,6000000,evicted,9007199254740997","loss without invented source");
    check(stream[4].endsWith(",unknown,"),"unknown delivery");
    by("deliveryCsv").click();
    const receipts=(await file.text()).trimEnd().split("\r\n");
    check(receipts.length===4&&receipts[1].endsWith(",witnessed")&&receipts[2].endsWith(",stored")&&receipts[3].endsWith(",unknown"),"receipt csv");
    by("axis").value="utc";by("axis").dispatchEvent(new Event("change"));
    check(by("track").querySelectorAll("rect").length===2,"undated receipt");
    by("axis").value="mono";by("axis").dispatchEvent(new Event("change"));
    fit();
    by("csv").click();
    const all=(await file.text()).split("\r\n");
    check(all.length===5&&all[3]==="4,1,9,3,1,8000000,,unknown,0,0,0.2,1,2,,-7","unknown date");
    by("recent").click();
    await until(()=>by("streamScale").querySelectorAll("svg").length===2,"separate boots");
    check(by("csv").disabled&&by("deliveryCsv").disabled&&!by("streamCsv").disabled,"no invented readings");
    by("streamCsv").click();
    const missing=(await file.text()).trimEnd().split("\r\n");
    check(missing.length===4&&missing[2]==="1,2,,,,,unavailable,","unexplained hole");
    by("recent").click();
    await until(()=>by("rows").rows.length===3,"restore readings");
    by("rows").querySelector("button").click();
    check(by("csv").disabled,"partial selection");
    by("rows").querySelectorAll("button")[1].click();
    check(!by("measure").hidden,"range");
    file=null;
    by("csv").click();
    check(await file.text()===all.slice(0,3).join("\r\n")+"\r\n","selected rows");
    HTMLAnchorElement.prototype.click=click;
    URL.createObjectURL=create;
    by("measure").click();
  }else{
    await until(()=>by("journal")?.elements.from.value,"journal");
    check(by("journal").elements.to.valueAsNumber-by("journal").elements.from.valueAsNumber===3000,"exclusive");
    fit();
    window.parent.document.body.textContent="GATEWAY-PASS "+innerWidth;
  }
}catch(e){window.parent.document.body.textContent="GATEWAY-FAIL "+e.message}
`;
let commands,phase,attempts,polls,reports,gaps,historyReads;
const destination=()=>({generation:attempts?"9007199254740995":"9007199254740993",host:attempts?"new.test":"primary.test",port:5432,db:"<db>",user:"reader"});
const server=http.createServer((req,res)=>{
  const path=req.url;console.log(path);
  const send=(data,mime="application/json")=>{
    res.writeHead(200,{"Content-Type":mime+"; charset=utf-8","Content-Security-Policy":"default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'none'"});
    res.end(typeof data==="string"?data:JSON.stringify(data));
  };
  if(path==="/wide")return send('<iframe width="1200" height="900" src="/"></iframe>',"text/html");
  if(path==="/narrow")return send('<iframe width="390" height="900" src="/"></iframe>',"text/html");
  const name=new Map([["/","index"],["/system","system"],["/history","history"],["/measure","measure"]]).get(path);
  if(name)return send(files.get("/"+name+".html").replace("</body>",'<script type="module" src="/verify.js"></script></body>'),"text/html");
  if(path==="/verify.js")return send(fixture,"text/javascript");
  if(files.has(path))return send(files.get(path),path.endsWith(".svg")?"image/svg+xml":path.endsWith(".css")?"text/css":"text/javascript");
  if(path.startsWith("/api/v1/ble-gaps?end=")){
    const latest=path.endsWith("=0");
    if(latest)gaps++;
    if(!latest&&gaps===1){res.writeHead(409);return res.end('{"error":"expired"}')}
    const e=(seq,boot,kind,flags,begin,end,open)=>({seq:String(seq),boot:String(boot),kind,flags,begin:String(begin),end:String(end),open:String(open)});
    const rows=latest?[e(22,2,11,22,0,3,21),e(23,2,5,5,7000000,0,0)]:
      [e(1,1,9,5,4,0,0),e(2,1,11,23,4,100,1),...Array.from({length:18},(_,i)=>({seq:String(i+3),kind:0})),e(21,1,5,5,6000003,0,0)];
    return send({volume:"21".repeat(24),boot:"2",first:"1",last:"23",active:"23",active_begin:"7000000",active_boot:"2",callbacks:"2",control_lost:false,saturated:false,rows});
  }
  if(path.startsWith("/api/v1/losses?page=")){
    const page=Number(path.split("=")[1]);
    if(!page)reports++;
    const rows=Array.from({length:page?2:63},(_,i)=>{
      const n=63*page+i+1;
      return {id:String(n),stream:n===64?2:1,boot:"1",mono_us:String(n*100),seq:n===64?"9007199254740993":String(n),version:1};
    });
    return send({page,volume:"12".repeat(24),boot:reports===1&&page?"3":"2",count:64+page,last:String(64+page),raw:String(63+page),events:"1",raw_without_detail:"0",events_without_detail:"0",rows});
  }
  if(path==="/api/v1/losses"){
    if(polls===2){res.writeHead(503);return res.end('{"error":"storage"}')}
    return send({raw:"9007199254740993",events:"13756",raw_without_detail:"9007199254724676",events_without_detail:"13756"});
  }
  if(path==="/api/status"&&++polls===3){
    res.writeHead(503,{"Content-Type":"application/json"});
    return res.end(JSON.stringify({error:"not_ready"}));
  }
  if(path==="/api/status")return send({bound:true,target:"AA:BB:**:**:**:CC",sample_matches:true,ble_connected:true,ble_stale:false,uptime_s:12,ble_last_rec:{age_ms:polls===1?5000:10,dose_msv:0,doserate_usvh:0,cps:0,flags:0,pulses_2s:0,battery:null,temp_c:18}});
  if(path==="/api/pg/config"&&req.method==="GET"&&!commands.length)return send({ok:true,mode:0,pg_pass_set:false,generation:"0",host:"",db:"af_test",user:"",port:5432});
  if(path==="/api/pg/config"&&req.method==="GET")return send({ok:true,mode:attempts!==2&&commands.includes("/api/pg/connect")?0:2,send_raw:true,pg_pass_set:true,...destination()});
  if(path==="/api/pg/conflict")return send({ok:true,key:(attempts===4?"ef":"ab").repeat(24),current:{target:"01".repeat(24),generation:"2",revision:"1"},proposed:{target:"ab".repeat(24),generation:"9007199254740995",revision:"2"}});
  if(path==="/api/pg/status"){
    const status={bound:true,connecting:false,mode:2,state:1,err:0,ready:true,test_ready:true,test:{state:commands.includes("/api/pg/test")?2:0,err:0},raw_unconfirmed:96,raw_stored:32,raw_states:[52,3,9,32,4,0,0],auto_blocked:false,flush_pending:false,prepare_error:"",retry_at_us:null};
    if(!commands.length)return send({...status,bound:false,mode:0,ready:false,test_ready:false,raw_stored:0,raw_states:[96,0,0,0,0,0,0]});
    if(!commands.includes("/api/pg/connect"))return send({...status,bound:false,ready:false,raw_stored:0,raw_states:[96,0,0,0,0,0,0]});
    if(attempts===5){attempts=6;return send({...status,connecting:true,ready:false,raw_unconfirmed:0,raw_stored:0,raw_states:[0,0,0,0,96,0,0]})}
    if(attempts===6)return send({...status,switched:"ef".repeat(24),raw_unconfirmed:96,raw_stored:0,raw_states:[0,0,96,0,0,0,0]});
    if(attempts===4)return send({...status,proposal:true,auto_blocked:true,err:13,test:{state:2,err:13},ready:false,raw_unconfirmed:0,raw_stored:0,raw_states:[0,0,0,0,96,0,0]});
    if(attempts===3)return send({...status,proposal:!commands.includes("/api/pg/cancel"),auto_blocked:true,err:13,test:{state:2,err:13},ready:false,raw_unconfirmed:7,raw_stored:0,raw_states:[7,0,0,0,89,0,0]});
    if(attempts===2)return send({...status,ready:false,test_ready:false,raw_unconfirmed:0,raw_stored:0,raw_states:[0,0,0,0,96,0,0]});
    if(commands.slice(1).includes("/api/pg/config"))return send({...status,mode:0,ready:false,test_ready:false,raw_unconfirmed:0,raw_stored:0,raw_states:[0,0,0,0,96,0,0]});
    if(commands.includes("/api/pg/flush")){
      if(phase++===0)return send({...status,raw_unconfirmed:2,raw_stored:3});
      if(phase===2)return send({...status,ready:false,prepare_error:"storage",raw_stored:0});
      return send({...status,raw_unconfirmed:0,raw_stored:0,raw_states:[0,0,0,0,100,0,0]});
    }
    return send(status);
  }
  if(path==="/api/ble/cands")return send({state:"list",scan:{active:false},gen:3,cands:[{tok:4,addr:"AA:BB:**:**:**:CC",name:"<img src=x>",rssi:-70}]});
  if(path==="/api/v1/readings"&&++historyReads===2)return send({binding_revision:"1",first:"1",last:"3",more:false,rows:[],evicted:[
    {id:"1",boot:"3",mono_us:"10",seq:"1",revision:1},{id:"2",boot:"4",mono_us:"5",seq:"3",revision:1}]});
  if(path==="/api/v1/readings")return send({binding_revision:"9007199254740995",first:"1",last:"4",more:false,evicted:[{id:"9007199254740997",boot:"3",mono_us:"6000000",seq:"3",revision:1}],rows:[1,2,4].map(n=>({delivery:n===1?5:n===2?4:3,seq:String(n),session:"1",boot:"3",source:"9",mono_us:String(n*2000000),utc_us:n===4?null:String(1700000000000000+n*2000000),time_quality:n===4?"unknown":"ntp",battery_pct:null,temp_c:-7,flags:0,pulses_2s:2,cps:1,dose_msv:0,revision:1,rate_usvh:0.2}))});
  if(path==="/api/meas")return send({active_id:0,runs:[]});
  if(path==="/api/csrf-token")return send({token:"a".repeat(32)});
  if(req.method==="POST"){
    let body="";
    req.on("data",c=>body+=c);
    req.on("end",()=>{
      const input=JSON.parse(body);
      assert.equal(req.headers["x-csrf-token"],"a".repeat(32));
      commands.push(path);
      if(path.startsWith("/api/pg/")){
        if(path.endsWith("/test")&&attempts===3){attempts=4;return send({ok:true,started:true})}
        if(path.endsWith("/confirm")){assert.deepEqual(input,{key:"ef".repeat(24)});attempts=5;return send({ok:true,started:true})}
        if(path.endsWith("/cancel")){assert.deepEqual(input,{key:"ab".repeat(24)});return send({ok:true,cancelled:true})}
        if(path.endsWith("/config")&&input.setup&&attempts===2){
          assert.deepEqual(input,{setup:{...destination(),host:"other.test"},pass:"other-key",bound:true});
          attempts=3;
          return send({ok:true,persisted:true});
        }
        if(path.endsWith("/config")&&input.setup){
          assert.deepEqual(input,{setup:{...destination(),generation:"0"},pass:"demo-key"});
          return send({ok:true,persisted:true});
        }
        if(path.endsWith("/connect")){assert.deepEqual(input,destination());return send({ok:true,started:true})}
        if(path.endsWith("/config")&&input.resume){
          assert.deepEqual(input,{resume:destination()});
          if(++attempts===1){
            res.writeHead(409,{"Content-Type":"application/json"});
            res.end(JSON.stringify({ok:false,err:"stale"}));
            return;
          }
          return send({ok:true,persisted:true});
        }
        assert.deepEqual(input,path.endsWith("/config")?{mode:0}:{});
        return send({ok:true,started:true,persisted:true});
      }
      assert.deepEqual(input,{gen:3,tok:4,confirm_clear:true});
      send({ok:true});
    });
    return;
  }
  res.writeHead(404);res.end();
});
await new Promise(r=>server.listen(0,"127.0.0.1",r));
try{
  for(const width of [1280,390]){
    commands=[];phase=0;attempts=0;polls=0;reports=0;gaps=0;historyReads=0;
    const child=spawn(browser,["--headless","--no-first-run","--disable-background-networking","--disable-sync","--disable-extensions","--window-size="+width+",900","--virtual-time-budget=18000","--dump-dom","http://127.0.0.1:"+server.address().port+(width===390?"/narrow":"/wide")],{windowsHide:true,timeout:25000});
    let output="";
    child.stdout.on("data",chunk=>output+=chunk);
    child.stderr.resume();
    const code=await new Promise((resolve,reject)=>{child.on("close",resolve);child.on("error",reject)});
    assert.equal(code,0);
    const marker=output.match(/GATEWAY-(?:FAIL|PASS)[^<]*/)?.[0];
    console.log(width,marker||"no result");
    assert(marker?.startsWith("GATEWAY-PASS"));
    if(width===390)assert.equal(marker,"GATEWAY-PASS 390");
    assert.deepEqual(commands,["/api/pg/config","/api/pg/connect","/api/pg/test","/api/pg/flush","/api/pg/config","/api/pg/config","/api/pg/config","/api/pg/config","/api/pg/cancel","/api/pg/test","/api/pg/confirm","/api/ble/select"]);
  }
}finally{server.close()}
