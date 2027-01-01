// No sockets. Exercise both production modules with the elements declared in each page.
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
const read=name=>readFileSync(new URL("../../web/"+name,import.meta.url),"utf8");
const tick=()=>new Promise(resolve=>setImmediate(resolve));
const elements={};
function page(name){
  const html=read(name+".html");
  for(const key of Object.keys(elements))delete elements[key];
  for(const [,id] of html.matchAll(/\bid="([^"]+)"/g)){
    elements[id]={textContent:"",replaceChildren(...rows){this.rows=rows}};
  }
  globalThis.document={documentElement:{dataset:{page:name}},getElementById:id=>elements[id],
    createElement:()=>({}),addEventListener(){}};
}
globalThis.window={addEventListener(){}};
globalThis.confirm=()=>true;
let poll;
globalThis.setInterval=fn=>{poll=fn};
globalThis.setTimeout=()=>0;
let closing=false,fail=false,offline=false,bootToken="ab".repeat(16);
const commands=[],paths=[];
globalThis.fetch=async (path,options)=>{
  paths.push(path);
  if(offline)throw TypeError("offline");
  const response=(data,ok=true)=>({ok,json:async()=>data});
  if(path==="/api/csrf-token")return response({token:bootToken});
  if(options.method==="POST"){
    commands.push([path,JSON.parse(options.body),options.headers["X-CSRF-Token"]]);
    return fail?response({error:"bad_network"},false):response({ok:true});
  }
  if(path==="/api/status")return response(document.documentElement.dataset.page==="setup"
    ?{setup_closing:closing,station_ip:closing?"198.51.100.2":null}:{wifi_connected:true});
  if(path==="/api/ble/cands")return response({state:"list",scan:{active:false},gen:3,
    cands:[{name:"Plus2",addr:"01:02:**:**:**:06",tok:4,rssi:-50}]});
  if(path==="/api/pg/status")return response({});
  throw Error(path);
};
page("setup");
const fields=elements.station.elements={ssid:{value:"x"},pass:{value:"x"}};
await import("../../web/setup.js");
await tick();
assert.equal(elements.wifi.textContent,"Точка настройки");
closing=true;
await poll();
assert.match(elements.wifi.textContent,/закрывается.*http:\/\/198\.51\.100\.2\/system/);
closing=false;
await poll();
assert.equal(elements.wifi.textContent,"Точка настройки");
const submit=()=>elements.station.onsubmit({preventDefault(){}});
fail=true;
await submit();
assert.match(elements.result.textContent,/название сети.*пароль/);
assert.equal(fields.pass.value,"");
assert.equal(elements.save.disabled,false);
fail=false;
await submit();
await submit();
assert.equal(elements.save.disabled,true);
assert.match(elements.wifi.textContent,/проверьте подключение/);
offline=true;
await poll();
assert.equal(elements.save.disabled,true);
offline=false;
await poll();
assert.equal(elements.save.disabled,true);
bootToken="cd".repeat(16);
await poll();
assert.equal(elements.save.disabled,false);
assert.match(elements.result.textContent,/Проверьте название сети/);
fields.ssid.value="y";
await submit();
assert.equal(elements.save.disabled,true);
bootToken="ab".repeat(16);
assert.deepEqual([...new Set(paths)],["/api/status","/api/csrf-token","/api/connect"]);
page("system");
await import("../../web/gateway.js");
await tick();
assert.equal(elements.scan.disabled,false);
elements.scan.onclick();
await tick();
assert.match(elements.list.rows[0].textContent,/Plus2/);
elements.list.rows[0].onclick();
await tick();
const token="ab".repeat(16);
assert.deepEqual(commands,[
  ["/api/connect",{ssid:"x",pass:"x"},token],
  ["/api/connect",{ssid:"x",pass:""},token],
  ["/api/connect",{ssid:"y",pass:""},"cd".repeat(16)],
  ["/api/ble/rescan",{replace:false},token],
  ["/api/ble/select",{gen:3,tok:4,confirm_clear:true},token]
]);
console.log("Setup, warning, retry, station scan and Plus2 selection passed");
