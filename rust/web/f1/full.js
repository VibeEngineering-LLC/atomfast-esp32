import { sha256 } from "./sha256.js?v=29a8d5a3f8c17bee20b4";

const widths = [0,224,224,96,384];
const starts = [0,0,97965,100527,116844];
const offset = [0,0,97965*224,100527*224,100527*224+16317*96];
const check = (ok,message="Нарушена целостность среза истории") => {
  if(!ok) throw Error(message);
};
const view = b=>new DataView(b.buffer,b.byteOffset,b.byteLength);
const word = (b,p)=>view(b).getUint32(p,true);
const wide = (b,p)=>view(b).getBigUint64(p,true);
const hexes = Array.from({length:256},(_,i)=>i.toString(16).padStart(2,"0"));
const hex = a=>{let s="";for(const x of a)s+=hexes[x];return s};
function zeros(b,start=0,end=b.length){
  for(let i=start;i<end;i++)if(b[i])return false;
  return true;
}
function crc(b){
  let n=-1;
  for(const x of b){
    n^=x;
    for(let j=0;j<8;j++)n=(n>>>1)^(-(n&1)&0xedb88320);
  }
  return (~n)>>>0;
}

function dictionary(b){
  const last=wide(b,120), mask=word(b,3088), contexts=new Map(), unique=new Set();
  if(!last){
    check(zeros(b,104,3072)&&zeros(b,3088));
  }else{
    check(word(b,104)===0x52453146&&word(b,108)===1&&wide(b,112)===1n+last/8n);
    check(last<1n<<56n&&last%8n>=1n&&last%8n<=5n&&last===wide(b,3096));
    check(mask>0&&wide(b,3088)<=65535n&&wide(b,3112)<16n);
    for(let i=0;i<16;i++){
      const x=b.subarray(3120+i*72,3192+i*72);
      if(!(mask&(1<<i))){check(zeros(x));continue}
      const key=hex(x.subarray(0,64)), target=!zeros(x,0,24);
      check(!unique.has(key)&&wide(x,64)===BigInt(i));
      check(target?wide(x,48)>0n&&wide(x,56)>0n&&wide(x,24)===wide(x,56):zeros(x,0,64));
      unique.add(key);contexts.set(i,target);
    }
  }
  return {last,contexts,attempt:wide(b,3104)};
}

function snapshot(b){
  check(b.length===4272&&word(b,64)===4144&&!word(b,68)&&!word(b,4));
  const counts=[0,...[3072,3076,3080,3084].map(k=>word(b,k))];
  check(counts[1]===97965&&counts[2]===2562&&counts[3]===16317&&counts[4]<=4096);
  const boot=wide(b,32),root=wide(b,40),cut=wide(b,48);
  check(boot&&root&&cut&&!zeros(b,8,32));
  const total=starts[4]+counts[4];
  return {counts,total,root,boot,cut,...dictionary(b),instance:hex(b.subarray(8,32)),
    identity:hex(b.subarray(8,56))+hex(b.subarray(104,128)),summary:b.slice(128,3072),
    cursor:0,states:new Uint8Array(total),slots:new Uint8Array(offset[4]+counts[4]*384)};
}
function slot(s,g,i){
  const start=offset[g]+widths[g]*i;
  return s.slots.subarray(start,start+widths[g]);
}

// Bits 0,1,2 mean main entry, early original and main placeholder respectively.
// The writer can drain a delayed original after the placeholder has arrived.
function accept(s,b,p,end,early){
  const g=b[p], w=widths[g], state=b[p+1];
  check(w&&p+w<=end&&state<3);
  const i=word(b,p+4), k=starts[g]+i, data=b.subarray(p,p+w);
  check(i<s.counts[g]);
  if(state!==1)check(zeros(data,2,4)&&zeros(data,8));
  if(early){
    check(state!==2&&(s.states[k]===0||s.states[k]===5));
    s.states[k]|=2;
  }else{
    check(k===s.cursor++&&(state===2||s.states[k]===0));
    s.states[k]|=state===2?5:1;
  }
  if(state===1)slot(s,g,i).set(data);
  return p+w;
}
function consume(s,b){
  check(s.identity===hex(b.subarray(8,56))+hex(b.subarray(104,128)));
  const end=128+word(b,64);
  check(b.length>128);
  for(let p=128;p<end;)p=accept(s,b,p,end,false);
  for(let p=end;p<b.length;p+=1024){
    const count=view(b).getUint16(p,true);
    check(count>0);
    let j=p+2;
    for(let i=0;i<count;i++)j=accept(s,b,j,p+1024,true);
    check(zeros(b,j,p+1024));
  }
}

function sources(s){
  const streams=new Map([[1,1],[2,8]]), byIndex=new Map();
  let board;
  for(let i=0;i<s.counts[4];i++){
    const e=slot(s,4,i);
    if(!e[1])continue;
    const b=e.subarray(32), ref=i+1;
    check(view(e).getUint16(2,true)===184&&!word(e,8)&&word(e,12)===ref&&
      wide(e,16)===wide(b,0)&&word(e,24)===1&&!word(e,28)&&zeros(b,184));
    check(zeros(b,16,40)&&zeros(b,56,120)&&word(b,120)===ref&&word(b,124)===1);
    const device=wide(b,128),id=wide(b,136),config=wide(b,144),dict=wide(b,152),rev=wide(b,160);
    check(device&&id&&config&&dict&&rev&&id===wide(b,40)&&rev===wide(b,48)&&config===wide(b,8)&&dict===wide(b,0));
    const tag=hex(b.subarray(169,175));
    check(b[168]===1&&!zeros(b,169,175)&&(!board||tag===board)&&b[175]===1&&
      BigInt("0x"+hex(b.subarray(176,182)))===device);
    board=tag;
    const row=b[182];
    check(row<=64&&row!==2&&b[183]===(row?1:0));
    byIndex.set(ref,{id,config,dict,device,row});
  }
  return {byIndex,streams};
}

function raw(s,src,e){
  const b=e.subarray(32), source=src.byIndex.get(word(e,12)), stream=word(b,32);
  check(view(e).getUint16(2,true)===192&&[9,41].includes(word(e,8))&&word(e,24)===1&&!word(e,28));
  check(source&&word(b,28)===word(e,12)&&wide(e,16)===source.dict&&wide(b,80)===source.config&&wide(b,120)===source.id);
  check(hex(b.subarray(0,24))===s.instance&&word(b,24)===1&&word(b,36)===1&&
    (stream===1||stream>=0x80000002&&stream<=0x80000040));
  check(wide(b,40)&&wide(b,48)&&wide(b,56)&&wide(b,56)<=s.boot&&wide(b,112));
  check(word(b,88)===0 ? b[92]===0&&zeros(b,72,80) : word(b,88)===1&&(b[92]===2||b[92]===3));
  check(b[93]===1&&view(b).getUint16(94,true)===64&&zeros(b,109,112)&&zeros(b,144));
  if(source.row){
    const old=src.streams.get(source.row);
    check(!old||old===stream);src.streams.set(source.row,stream);
  }
  const v=view(b), dose=v.getFloat32(97,true),rate=v.getFloat32(101,true);
  check(Number.isFinite(dose)&&dose>=0&&rate>=0&&rate<=1000);
}
function event(s,e){
  const b=e.subarray(32);
  check(view(e).getUint16(2,true)===192&&!word(e,8)&&!word(e,12)&&wide(e,16)&&word(e,24)===5&&!word(e,28));
  check(word(b,0)===8&&word(b,4)===1&&wide(b,8)&&wide(b,16)&&wide(b,24)&&wide(b,24)<=s.boot&&
    wide(b,48)&&b[61]===1&&view(b).getUint16(62,true)===128);
}
function interval(s,e){
  const b=e.subarray(32), basis=wide(b,40), context=b[47], id=basis&((1n<<56n)-1n);
  const reason=Number(id%8n),attempt=wide(b,48),flags=b[56], row=word(b,0);
  check(view(e).getUint16(2,true)===64&&zeros(e,8,28)&&word(e,28)===context);
  check(s.contexts.has(context)&&id>0n&&id<=s.last&&reason>=1&&reason<=5&&
    attempt<=s.attempt&&(!attempt||s.contexts.get(context))&&crc(b.subarray(0,60))===word(b,60));
  const first=wide(b,28),last=first+BigInt(word(b,56)>>>8),rev=word(b,36);
  const boot=wide(b,4),lo=wide(b,12),hi=wide(b,20);
  check(first&&rev&&last<1n<<64n&&row>0&&row<=64&&flags<32&&
    !!(flags&1)===(row===2)&&(reason===5)===(row===2)&&!!attempt===!!(flags&4));
  check(flags&16?boot>0n&&boot<=s.boot&&lo<=hi&&(first!==last||lo===hi):!boot&&!lo&&!hi);
  return {row,first,last,rev,basis,id,reason,attempt,boot,lo,hi,flags};
}

function verifyLosses(s,src,losses){
  if(!s.last){check(!losses.length);return}
  const b=s.summary, rows=word(b,132), seen=new Set(), totals=Array(65).fill(0n);
  check(word(b,0)===0x314c3146&&word(b,4)===1&&!zeros(b,8,32)&&wide(b,32)>0n&&wide(b,32)<=s.root);
  check(rows>=2&&rows<=64&&wide(b,192)===BigInt(losses.length)&&zeros(b,200,232));
  check(hex(b.subarray(136,160))===s.instance&&wide(b,80)>0n&&wide(b,88)>=wide(b,80)&&word(b,128)<128);
  for(const v of losses){
    check(v.row<=rows&&!seen.has(v.id/8n));seen.add(v.id/8n);
    totals[v.row]+=v.last-v.first+1n;
  }
  check(losses.some(v=>v.id===s.last));
  const catalog=new Uint8Array(rows*36);
  let measured=0n;
  for(let i=1;i<=64;i++){
    const n=wide(b,384+24*(i-1)), missing=i===2?wide(b,64):0n;
    check(n===totals[i]+missing);
    if(i!==2){measured+=n;check(!wide(b,1920+8*(i-1))&&!wide(b,2432+8*(i-1)))}
    if(i>rows)continue;
    const stream=src.streams.get(i);
    check(stream,"Не найден поток сводки");
    const k=(i-1)*36;
    view(catalog).setBigUint64(k,BigInt(i),true);
    catalog.set(b.subarray(136,160),k+8);
    view(catalog).setUint32(k+32,stream,true);
  }
  check(sha256(catalog)===hex(b.subarray(160,192))&&wide(b,56)===measured&&!wide(b,72)&&
    wide(b,48)===wide(b,408)&&wide(b,232)===wide(b,1928)&&wide(b,232)<=wide(b,48));
}

function csv(s,deadline){
  check(s.cursor===s.total&&s.states.every(x=>x===1||x===7));
  const src=sources(s),losses=[],positions=new Uint32Array(97965),events=new Set();
  let count=0;
  for(let i=0;i<97965;i++){
    const e=slot(s,1,i);
    if(e[1]){raw(s,src,e);positions[count++]=i}
  }
  for(let i=0;i<2562;i++){
    const e=slot(s,2,i);
    if(e[1]){event(s,e);const seq=wide(e,40);check(!events.has(seq));events.add(seq)}
  }
  for(let i=0;i<16317;i++){
    const e=slot(s,3,i);
    if(e[1]){check(i===losses.length);losses.push(interval(s,e))}
  }
  verifyLosses(s,src,losses);
  const indices=positions.subarray(0,count);
  const seq=i=>wide(s.slots,i*224+72),stream=i=>word(s.slots,i*224+64);
  indices.sort((a,b)=>seq(a)===seq(b)?stream(b)-stream(a):seq(a)>seq(b)?-1:1);
  const chunks=[];
  let lines="",size=0;
  function line(...fields){
    lines+=fields.join(",")+"\r\n";
    if(lines.length>=65536)flush();
  }
  function flush(){
    deadline();
    size+=lines.length;
    check(size<=128*1024*1024,"Слишком большой файл");
    chunks.push(lines);lines="";
  }
  line("format,instance,stream,kind,seq,revision,source,boot,session,order,mono_us,utc_us,time_quality,flags,dose_msv,rate_usvh,cps,pulses_2s,battery_pct,temp_c,slot,projection,history_complete");
  let prev;
  for(const i of indices){
    check(prev===undefined||seq(i)!==seq(prev)||stream(i)!==stream(prev));prev=i;
    const b=slot(s,1,i).subarray(32),v=view(b),pulses=v.getUint16(105,true);
    line("F1-history-1",s.instance,stream(i),1,seq(i),1,wide(b,120),wide(b,56),wide(b,112),wide(b,48),
      wide(b,64),b[92]?v.getBigInt64(72,true):"",b[92]===2?"ntp":b[92]===3?"browser":"unknown",b[96],v.getFloat32(97,true),v.getFloat32(101,true),pulses/2,pulses,
      b[107]<=100?b[107]:"",v.getInt8(108),hex(b),"continuous",losses.length?0:1);
  }
  flush();
  const file=new Blob(chunks,{type:"text/csv;charset=utf-8"});
  check(file.size===size);
  return file;
}

async function space(){
  if(navigator.storage?.estimate){
    const {quota,usage}=await navigator.storage.estimate();
    return quota-usage;
  }
  if(navigator.webkitTemporaryStorage?.queryUsageAndQuota){
    return new Promise((resolve,reject)=>navigator.webkitTemporaryStorage.queryUsageAndQuota((usage,quota)=>resolve(quota-usage),reject));
  }
  return NaN;
}

const retryAdvice="Проверьте подключение к шлюзу. Повторите выгрузку через 180 с от начала предыдущей.";

async function fetchPart(url,options,deadline){
  for(let attempt=0;attempt<2;attempt++){
    deadline();
    try{
      return await fetch(url,options);
    }catch(error){
      if(options.signal.aborted||!(error instanceof TypeError))throw error;
      if(attempt===1)throw Error("Не удалось получить часть истории. "+retryAdvice);
    }
  }
}

export async function fullHistory(){
  const free=await space().catch(()=>NaN);
  check(Number.isFinite(free),"Браузер не сообщил объём свободного места. Для текущей страницы нажмите «CSV всех источников страницы».");
  check(free>=256*1024*1024,"Для полной выгрузки нужно 256 МиБ свободного места. Доступен «CSV всех источников страницы».");
  const reader=hex(crypto.getRandomValues(new Uint8Array(16)));
  const controller=new AbortController(), start=performance.now();
  const timer=setTimeout(()=>controller.abort(),180000);
  const deadline=()=>check(performance.now()-start<180000,"Срок чтения истории истёк. "+retryAdvice);
  let s;
  try{
    for(let part=0;part<900;part++){
      const url="/api/v1/history/full?cut="+(s?.cut??0)+"&part="+part;
      const response=await fetchPart(url,{cache:"no-store",credentials:"same-origin",mode:"same-origin",redirect:"error",
        headers:{"X-AtomFast-Reader":reader},signal:controller.signal},deadline);
      check(response.status!==504,"HTTP 504. Истекло время ожидания ответа шлюза. "+retryAdvice);
      check(response.status!==503,"Шлюз занят. При повторной выгрузке подождите до 180 с от начала предыдущей.");
      check(response.status===200,"HTTP "+response.status+" при чтении истории");
      // Fetch decodes gzip before exposing the stream. Content-Length is still the wire size.
      const coding=response.headers.get("Content-Encoding")?.toLowerCase();
      const wire=Number(response.headers.get("Content-Length"));
      check(coding===undefined||coding==="identity"||coding==="gzip");
      check(Number.isInteger(wire)&&wire>=18&&wire<=65536);
      const length=coding==="gzip"?Number(response.headers.get("X-F1H1-Length")):wire;
      check(Number.isInteger(length)&&length>=128&&length<=65536);
      const bytes=new Uint8Array(length),body=response.body.getReader();
      let used=0;
      for(;;){
        const {done,value}=await body.read();
        if(done)break;
        check(used+value.length<=length);bytes.set(value,used);used+=value.length;
      }
      check(used===length&&word(bytes,0)===0x31483146&&word(bytes,4)<=1&&wide(bytes,56)===BigInt(part));
      const n=word(bytes,64),blocks=word(bytes,68);
      check(n<=32640&&blocks<=32&&128+n+blocks*1024===length);
      const hash=hex(bytes.subarray(72,104));
      bytes.fill(0,72,104);
      check(sha256(bytes)===hash);
      const stored=new Uint8Array(await new Blob([bytes]).arrayBuffer());
      check(stored.length===length&&sha256(stored)===hash);
      if(!part)s=snapshot(stored);
      else consume(s,stored);
      if(word(stored,4)){
        const file=csv(s,deadline);deadline();return file;
      }
    }
    throw Error("Превышено число частей истории");
  }catch(error){
    if(controller.signal.aborted)throw Error("Срок чтения истории истёк. "+retryAdvice);
    throw error;
  }finally{clearTimeout(timer);controller.abort()}
}
