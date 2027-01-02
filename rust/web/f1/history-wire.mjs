// Feed the browser's actual decoder with Rust F1H1 responses via a local pipe.
import {fullHistory} from "./full.js";
import assert from "node:assert/strict";
const chunks=[];
for await(const b of process.stdin)chunks.push(b);
const bytes=Buffer.concat(chunks);
let at=0,part=0;
Object.defineProperty(navigator,"storage",{value:{estimate:async()=>({usage:0,quota:2**29})}});
globalThis.fetch=async(url,opts)=>{
  assert.equal(url,"/api/v1/history/full?cut="+(part?1:0)+"&part="+part++);
  assert.match(opts.headers["X-AtomFast-Reader"],/^[0-9a-f]{32}$/);
  const n=bytes.readUInt32LE(at);
  at+=4;
  const payload=bytes.subarray(at,at+n);
  at+=n;
  return new Response(payload,{headers:{"Content-Length":String(n),"Content-Type":"application/octet-stream"}});
};
const file=await fullHistory();
const rows=(await file.text()).trimEnd().split("\r\n").slice(1).map(s=>s.split(","));
assert.equal(rows.length,65);
assert.equal(rows.filter(r=>r[2]==="2147483650").length,1);
assert.equal(new Set(rows.map(r=>r[2]+"."+r[4])).size,65);
assert.ok(rows.every(r=>r[0]==="F1-history-1"&&r[15]==="0.5"&&r[16]==="4"));
assert.equal(rows.filter(r=>r[11]===""&&r[12]==="unknown").length,63);
assert.equal(rows.filter(r=>r[11]==="1700000000123456"&&r[12]==="browser").length,1);
assert.equal(rows.filter(r=>r[11]==="1700000002123456"&&r[12]==="ntp").length,1);
assert.equal(at,bytes.length);
console.log("F1H1: "+part+" parts, two sources, 65 CSV records");
