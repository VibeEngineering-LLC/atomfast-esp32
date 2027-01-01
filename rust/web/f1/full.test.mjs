import test from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { sha256 } from "./sha256.js";
import { fullHistory } from "./full.js";

const digest = b => createHash("sha256").update(b).digest();
const sizes = [224,224,96,384], starts = [0,97965,100527,116844,116845];
const put = (b,k,n) => b.writeBigUInt64LE(BigInt(n),k);
const u32 = (b,k,n) => b.writeUInt32LE(n,k);

test("offline SHA-256 matches Node crypto",()=>{
  for (const len of [0,1,55,56,63,64,65,4272,65536]) {
    const bytes=Uint8Array.from({length:len},(_,i)=>i);
    assert.equal(sha256(bytes),digest(bytes).toString("hex"));
  }
});

function entry(b, group, index, state) {
  b[0]=group;b[1]=state;u32(b,4,index);
  if(state!==1)return;
  b.writeUInt16LE(group===4?184:192,2);
  u32(b,12,1);put(b,16,11);u32(b,24,1);
  const x=b.subarray(32);
  if(group===4){
    put(x,0,11);put(x,8,10);put(x,40,1);put(x,48,12);
    u32(x,120,1);u32(x,124,1);
    for(const [i,n] of [8,1,10,11,12].entries())put(x,128+i*8,n);
    x[168]=1;x.fill(9,169,175);x[175]=1;x[181]=8;x[182]=1;x[183]=1;
  }else{
    u32(b,8,41);x.fill(5,0,24);
    for(const [i,n] of [[24,1],[28,1],[32,1],[36,1],[40,1],[48,1],[56,1],[64,99],[80,10],[93,1],[94,64],[112,1],[120,1]])x[i]=n;
  }
}

function setup(fault=""){
  let at=0, part=0, owner, requests=0;
  Object.defineProperty(navigator,"storage",{configurable:true,value:{
    estimate:async()=>({usage:0,quota:fault==="quota"?1024:2**29})
  }});
  globalThis.fetch=async(url,init)=>{
    requests++;
    assert.equal(url,"/api/v1/history/full?cut="+(part?"19":"0")+"&part="+part);
    const key=new Headers(init.headers).get("X-AtomFast-Reader");
    assert.match(key,/^[a-f0-9]{32}$/);owner??=key;assert.equal(key,owner);
    if(fault==="conflict"&&part===1)return new Response(null,{status:409});
    const b=Buffer.alloc(65536);b.write("F1H1");b.fill(5,8,32);
    put(b,32,1);put(b,40,7);put(b,48,19);put(b,56,part);
    let p=128;
    if(!part){
      for(let k=0;k<4;k++)u32(b,3072+4*k,starts[k+1]-starts[k]);
      p=4272;
    }else{
      while(at<starts[4]){
        const group=starts.findIndex(n=>at<n);
        const w=sizes[group-1];if(p+w>32768)break;
        entry(b.subarray(p,p+w),group,at-starts[group-1],at===0?2:group===4?1:0);
        p+=w;at++;
      }
    }
    u32(b,64,p-128);
    if(part===1&&fault!=="omitted"){
      u32(b,68,1);b[p]=1;entry(b.subarray(p+2,p+226),1,0,1);p+=1024;
    }
    if(at===starts[4]||fault==="early"&&part===1)b[4]=1;
    if(part===1&&fault==="root")put(b,40,8);
    if(part===1&&fault==="skip")put(b,56,2);
    if(part===1&&fault==="substitute")u32(b,132,9);
    if(part===1&&fault==="revision")put(b,p-1024+18,12);
    const payload=b.subarray(0,p);digest(payload).copy(payload,72);
    if(part===1&&fault==="digest")b[p-1]^=1;
    part++;
    return new Response(payload,{headers:{"Content-Length":String(p)}});
  };
  return ()=>requests;
}
test("complete snapshot includes an early replacement exactly once",async()=>{
  const parts=setup();
  const file=await fullHistory();
  assert.ok(file instanceof Blob);
  assert.ok(parts()>700);
  const text=await file.text();
  assert.equal(text.match(/F1-history-1,/g)?.length,1);
  assert.match(text,/99,,unknown/);
});
for(const fault of ["quota","conflict","root","skip","early","digest","substitute","omitted","revision"]){
  test("no partial file on "+fault,async()=>{
    const parts=setup(fault);
    await assert.rejects(fullHistory,fault==="conflict"?/HTTP 409/:undefined);
    if(fault==="quota")assert.equal(parts(),0);
    if(fault==="conflict")assert.equal(parts(),2);
  });
}
