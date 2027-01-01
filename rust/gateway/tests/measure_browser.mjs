// Local UI integration fixture, no access to hardware, no external assets.
import http from "node:http";
import {readFileSync} from "node:fs";
import {spawn} from "node:child_process";
import assert from "node:assert/strict";

const files = new Map(["icon.svg","measure.html","measure.css","ui-theme.css","measure.js","measure_form.js"].map(name=>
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
  await until(()=>!by("start").disabled,"load");
  check(document.documentElement.scrollWidth<=innerWidth,"horizontal overflow "+innerWidth+"/"+document.documentElement.scrollWidth);
  by("theme").click();
  check(document.documentElement.dataset.theme==="dark","theme");
  document.querySelector('[data-mode="series"]').click();
  document.querySelector('[data-stop="sigma"]').click();
  by("start").click();
  await until(()=>!by("pause").hidden&&!by("pause").disabled,"start");
  check(by("counts").textContent==="0" && by("rate").textContent==="0","zero");
  by("pause").click();
  await until(()=>!by("resume").hidden&&!by("resume").disabled,"pause");
  by("resume").click();
  await until(()=>!by("pause").hidden&&!by("pause").disabled,"resume");
  by("stop").click();
  await until(()=>by("live").hidden&&!by("start").disabled,"stop");
  check(by("rows").textContent.includes("36")&&by("rows").textContent.includes("3,6"),"totals");
  check(by("chart").querySelectorAll("circle").length===1,"chart");
  document.querySelector('[data-mode="journal"]').click();
  by("journal").elements.from.value="2025-01-01T00:00";
  by("journal").elements.to.value="2025-01-01T00:01";
  by("preview").click();
  await until(()=>!by("review").hidden&&!by("save").disabled,"preview");
  by("save").click();
  await until(()=>by("runs").value==="2"&&!by("save").disabled,"save");
  check(!by("summary").querySelector("img"),"text");
  check(document.documentElement.scrollWidth<=innerWidth,"result overflow "+innerWidth+"/"+document.documentElement.scrollWidth);
  document.body.textContent="MEASURE-PASS "+innerWidth;
}catch(e){document.body.textContent="MEASURE-FAIL "+e.message}
if(window.parent!==window)window.parent.document.body.textContent=document.body.textContent;
`;
let active,state,commands;
const row={i:1,attempt:1,seq:1,time_quality:"unknown",t0_utc:null,t_ms:10000,npk:5,counts:36,cps:3.6,cps_sigma:.6,usv_h:.14,eps_pct:16.66,valid:true,lost:0,stop_reason:"time"};
const server=http.createServer((req,res)=>{
  const path=req.url.split("?")[0];
  const send=(data,mime="application/json")=>{
    res.writeHead(200,{"Content-Type":mime+"; charset=utf-8","Content-Security-Policy":"default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'"});
    res.end(typeof data==="string"?data:JSON.stringify(data));
  };
  if(path==="/narrow")return send('<iframe width="390" height="900" src="/mobile"></iframe>',"text/html");
  if(path==="/mobile"){
    // Permit embedding only in the test harness to exercise the mobile viewport.
    res.writeHead(200,{"Content-Type":"text/html; charset=utf-8","Content-Security-Policy":"default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'none'"});
    return res.end(files.get("/measure.html").replace("</body>",'<script type="module" src="/verify.js"></script></body>'));
  }
  if(path==="/measure")return send(files.get("/measure.html").replace("</body>",'<script type="module" src="/verify.js"></script></body>'),"text/html");
  if(path==="/verify.js")return send(fixture,"text/javascript");
  if(files.has(path))return send(files.get(path),path.endsWith(".svg")?"image/svg+xml":path.endsWith(".css")?"text/css":"text/javascript");
  if(path==="/api/meas")return send({ok:true,active_id:active,now_utc:null,runs:state?[{id:1,state,packets:1,pulses:0,cps:0,usv_h:0,result:1,attempt:1,live_us:2000000,res_n:1},...(state==="SAVED"?[{id:2,res_n:1,state:null}]:[])]:[]});
  if(path==="/api/meas/results")return send({ok:true,run:{name:"<img src=x>"},sum:{n_valid:1,rows:1,counts:36,live_s:10,pooled_cps:3.6,pooled_sigma:.6},rows:[row]});
  if(path==="/api/meas/journal")return send({ok:true,token:"b".repeat(64),res:row});
  if(path==="/api/csrf-token")return send({token:"a".repeat(32)});
  if(req.method==="POST"){
    let body="";
    req.on("data",c=>body+=c);
    req.on("end",()=>{
      const input=JSON.parse(body);
      assert.equal(req.headers["x-csrf-token"],"a".repeat(32));
      commands.push(path);
      if(path==="/api/v1/meas/start"){assert.equal(input.n,3);assert.equal(input.stop_mode,"sigma");active=1;state="RUN"}
      if(path==="/api/meas/pause")state="PAUSED";
      if(path==="/api/meas/resume")state="RUN";
      if(path==="/api/meas/stop"){state="STOPPED";active=0}
      if(path==="/api/meas/journal-save"){assert.equal(input.token,"b".repeat(64));assert.equal(input.to-input.from,60);assert(input.command_id>0);state="SAVED"}
      send({ok:true,id:state==="SAVED"?2:1});
    });
    return;
  }
  res.writeHead(404);res.end();
});
await new Promise(r=>server.listen(0,"127.0.0.1",r));
try{
  for(const width of [1280,390]){
    active=0;state=null;commands=[];
    const child=spawn(browser,["--headless","--no-first-run","--disable-background-networking","--disable-sync","--disable-extensions","--window-size="+width+",900","--virtual-time-budget=12000","--dump-dom","http://127.0.0.1:"+server.address().port+(width===390?"/narrow":"/measure")],{windowsHide:true});
    let output="";
    child.stdout.on("data",chunk=>output+=chunk);
    child.stderr.resume();
    const code=await new Promise((resolve,reject)=>{child.on("close",resolve);child.on("error",reject)});
    assert.equal(code,0);
    const marker=output.match(/MEASURE-(?:FAIL|PASS)[^<]*/)?.[0];
    console.log(width,marker||"no result");
    assert(marker?.startsWith("MEASURE-PASS"));
    if(width===390)assert.equal(marker,"MEASURE-PASS 390");
    assert.deepEqual(commands,["/api/v1/meas/start","/api/meas/pause","/api/meas/resume","/api/meas/stop","/api/meas/journal-save"]);
  }
}finally{server.close()}
