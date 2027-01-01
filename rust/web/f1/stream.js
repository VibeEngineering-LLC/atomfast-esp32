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
