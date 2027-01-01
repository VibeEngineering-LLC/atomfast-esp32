import test from "node:test";
import assert from "node:assert/strict";
import {validatePage,historyCsv,series,connected} from "./stream.js";
const instance="ab".repeat(24);
const point=(seq,boot="1",stream="1")=>({
  instance,stream,kind:1,seq:String(seq),source:stream,boot,order:String(seq),session:"1",revision:1,
  mono_us:"2000000",time_quality:"unknown",utc_us:null,flags:0,dose_msv:1,rate_usvh:0.1,pulses_2s:4,
  cps:2,battery_pct:null,temp_c:20,slot:"00".repeat(192)
});
const batch=rows=>({root:"9007199254740993",next:null,incomplete:false,rows,gaps:[],detached:[],
  details:rows.map(({seq,stream,instance})=>({seq,stream,instance,more:false}))});
test("equal positions and exclusive cursor",()=>{
  const rows=Array.from({length:64},(_,i)=>point(64-i,"1","2"));
  const a={...batch(rows),next:"1.2."+instance};
  validatePage(a,"0","0");
  validatePage(batch([point(1)]),a.root,a.next);
  assert.throws(()=>validatePage(batch([point(1,"1","2")]),a.root,a.next));
  assert.throws(()=>validatePage({...a,next:a.next.slice(0,-1)},"0","0"));
  assert.throws(()=>validatePage(batch([point(1),point(1)]),"0","0"));
});
test("separate boots, derived UTC marker, exact CSV",()=>{
  const rows=[point(2,"2"),point(1)];
  assert.equal(series(rows,false).size,2);
  assert.equal(series(rows,true).size,0);
  const csv=historyCsv(rows,false);
  assert.match(csv,/F1-history-1/);
  assert.match(csv,/2000000,,unknown/);
  assert.ok(csv.endsWith("\r\n"));
  rows.forEach((r,i)=>Object.assign(r,{utc_us:String(1700000000000000-i*2000000),time_quality:"derived"}));
  assert.equal(series(rows,true).size,1);
  assert.equal(connected(rows[1],rows[0],true),false);
  assert.match(historyCsv(rows,false),/1700000000000000,derived/);
  rows[0].boot="1"; rows[0].mono_us="4000000";
  assert.equal(connected(rows[1],rows[0],true),true);
  rows[0].stream="2";
  assert.equal(connected(rows[1],rows[0],true),false);
});
test("page draws 64 + 1, navigates back and stops on a stale cut",async()=>{
  const {readFileSync}=await import("node:fs");
  const html=readFileSync(new URL("./index.html",import.meta.url),"utf8");
  class Element{
    constructor(){this.children=[];this.value="";this.dataset={};}
    replaceChildren(...items){this.children=items;if(items.length)this.value=items[0].value}
    append(...items){this.children.push(...items)}
    setAttribute(k,v){this[k]=v}
    insertRow(){const row=new Element();this.append(row);return row}
    insertCell(){return this.insertRow()}
  }
  const ids=new Map([...html.matchAll(/ id="([^"]+)"/g)].map(m=>[m[1],new Element()]));
  const get=id=>ids.get(id);
  get("axis").value="mono";
  get("metric").value="rate_usvh";
  get("metric").selectedOptions=[{textContent:"мкЗв/ч"}];
  globalThis.setInterval=()=>0;
  globalThis.setTimeout=()=>0;
  globalThis.document={addEventListener(){},documentElement:{dataset:{page:"index"}},getElementById:get,createElement:()=>new Element(),createElementNS:(_,tag)=>Object.assign(new Element(),{tag})};
  globalThis.Option=class{constructor(text,value){this.textContent=text;this.value=value}};
  const pages=[{...batch(Array.from({length:64},(_,i)=>point(64-i,"1","2"))),next:"1.2."+instance},batch([point(1)]),null];
  const paths=[];
  globalThis.fetch=async path=>{
    if(path==="/api/status")return {ok:true,json:async()=>({bound:false})};
    if(path==="/api/v1/losses")return {ok:true,json:async()=>({})};
    paths.push(path);
    const data=pages.shift();
    return {status:data?200:409,ok:!!data,json:async()=>data};
  };
  const tick=()=>new Promise(resolve=>setImmediate(resolve));
  // Mirror the shared /freshness.js route of web.rs without opening a socket.
  const {registerHooks}=await import("node:module");
  const hooks=registerHooks({resolve(name,context,next){
    return next(name.startsWith("./freshness.js?")?"."+name:name,context);
  }});
  try{await import("./gateway.js")}finally{hooks.deregister()}
  await tick();
  assert.equal(get("rows").children.length,64,get("message").textContent);
  assert.equal(get("plot").children.filter(n=>n.tag==="circle").length,64);
  get("older").onclick(); await tick();
  assert.equal(paths[1],"/api/v1/history?kind=1&root=9007199254740993&before=1.2."+instance);
  assert.equal(get("rows").children.length,1);
  get("newer").onclick();
  assert.equal(get("rows").children.length,64);
  get("older").onclick();await tick();
  assert.equal(get("rows").children.length,0);
  assert.equal(get("csv").disabled,true);
  assert.match(get("page").textContent,/изменились/);
  assert.equal(paths.length,3);
});
