// One raw sequence window, across sources. A local eviction does not
// prove that the destination lacks the record.
const by=id=>document.getElementById(id);
const check=ok=>{if(!ok)throw Error("Не удалось сверить записи потока. Обновите историю.")};
const ns="http://www.w3.org/2000/svg";
function svg(name,attrs,text){
  const el=document.createElementNS(ns,name);
  for(const [key,value] of Object.entries(attrs))el.setAttribute(key,value);
  if(text!==undefined)el.textContent=text;
  return el;
}
function timeline(boot,rows){
  const section=document.createElement("div"),caption=document.createElement("div");
  const times=rows.map(r=>BigInt(r.mono_us));
  const lo=times.reduce((a,b)=>a<b?a:b),hi=times.reduce((a,b)=>a>b?a:b);
  const label="Запуск № "+boot+" · "+lo+"–"+hi+" мкс";
  caption.textContent=label;
  const chart=svg("svg",{viewBox:"0 0 660 20",role:"img","aria-label":label});
  chart.append(svg("line",{x1:8,y1:10,x2:652,y2:10,stroke:"var(--bd)"}));
  for(const r of rows){
    const x=lo===hi?330:8+644*Number(BigInt(r.mono_us)-lo)/Number(hi-lo);
    const point=svg("rect",{x:x-4,y:2,width:8,height:16,rx:2,class:r.tone});
    point.append(svg("title",{},"№ "+r.seq+" · "+r.mono_us+" мкс · "+r.label));
    chart.append(point);
  }
  section.append(caption,chart);
  return section;
}
export function renderStream(data,receipt,decimal){
  const button=by("streamCsv"),scale=by("streamScale"),note=by("streamNote"),list=by("streamList");
  button.disabled=true;
  scale.replaceChildren();
  list.replaceChildren();
  note.textContent="Нет проверенного снимка.";
  check([data.first,data.last,data.binding_revision].every(decimal)&&Array.isArray(data.evicted));
  const first=BigInt(data.first),last=BigInt(data.last),n=Number(last-first+1n);
  check(first>=1n&&n>=0&&n<=64&&data.rows.length+data.evicted.length<=n);
  const rows=Array.from({length:n},(_,i)=>({seq:String(first+BigInt(i)),code:"unavailable",label:"Нет сведений"}));
  function insert(r,loss){
    check([r.seq,r.boot,r.mono_us,loss?r.id:r.source].every(decimal)&&Number.isInteger(r.revision)&&r.revision>0);
    const i=Number(BigInt(r.seq)-first);
    check(rows[i]?.code==="unavailable");
    const [code,label,tone]=loss?["evicted","Вытеснено","evicted"]:receipt(r);
    check(code!=="unavailable");
    rows[i]={seq:r.seq,revision:r.revision,source:loss?"":r.source,boot:r.boot,mono_us:r.mono_us,id:loss?r.id:"",code,label,tone};
  }
  for(const r of data.rows)insert(r,false);
  for(const r of data.evicted)insert(r,true);
  const groups=new Map();
  let prefix=0;
  for(const [i,r] of rows.entries()){
    if(i===prefix&&r.code==="witnessed")prefix++;
    if(r.boot){
      if(!groups.has(r.boot))groups.set(r.boot,[]);
      groups.get(r.boot).push(r);
    }
    const tr=list.insertRow();
    for(const v of [r.seq,r.source,r.boot,r.mono_us,r.label,r.id])tr.insertCell().textContent=v||"—";
  }
  for(const [boot,entries] of groups)scale.append(timeline(boot,entries));
  const boundary=prefix?"с № "+data.first+" по № "+rows[prefix-1].seq:"нет";
  note.textContent=n?"Непрерывное подтверждение от начала страницы — "+boundary+
    ". Локально вытеснено "+data.evicted.length+", без сведений "+(n-data.evicted.length-data.rows.length)+".":"На странице нет записей.";
  button.disabled=!n;
  button.onclick=()=>{
    const lines=["binding_revision,seq,revision,source,boot,mono_us,state,loss_id"];
    for(const r of rows)lines.push([data.binding_revision,r.seq,r.revision,r.source,r.boot,r.mono_us,r.code,r.id].join(","));
    const a=document.createElement("a");
    a.href=URL.createObjectURL(new Blob([lines.join("\r\n")+"\r\n"],{type:"text/csv;charset=utf-8"}));
    a.download="stream-"+data.first+"-"+data.last+".csv";
    a.click();
    setTimeout(()=>URL.revokeObjectURL(a.href),30000);
  };
}
