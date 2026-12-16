// Research-only reproducible generator and verifier; no runtime consumer.
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
function makeStudy(old) {
  const RC=["1","8082","800000000000808a","8000000080008000","808b","80000001","8000000080008081","8000000000008009","8a","88","80008009","8000000a","8000808b","800000000000008b","8000000000008089","8000000000008003","8000000000008002","8000000000000080","800a","800000008000000a","8000000080008081","8000000000008080","80000001","8000000080008008"].map(s=>BigInt("0x"+s));
  const mask=(1n<<64n)-1n, rot=(x,n)=>((x<<BigInt(n))|(x>>BigInt(64-n)))&mask;
  function perm(s,rounds){for(let r=24-rounds;r<24;r++){const parity=Array.from({length:5},(_,i)=>s[i]^s[i+5]^s[i+10]^s[i+15]^s[i+20]);for(let i=0;i<25;i++)s[i]^=parity[(i+4)%5]^rot(parity[(i+1)%5],1);let x=1,y=0,carry=s[1];for(let t=0;t<24;t++){const nx=y,ny=(2*x+3*y)%5,i=nx+5*ny,next=s[i];s[i]=rot(carry,((t+1)*(t+2)/2)%64);carry=next;x=nx;y=ny;}for(let y=0;y<5;y++){const row=s.slice(5*y,5*y+5);for(let x=0;x<5;x++)s[5*y+x]=row[x]^((~row[(x+1)%5])&row[(x+2)%5]);}s[0]^=RC[r];}}
  const fromHex=h=>Array.from(h.match(/../g)||[],x=>parseInt(x,16)), hex=a=>a.map(x=>x.toString(16).padStart(2,"0")).join("");
  function ts(d,msg,n=32,rounds=12){const rate=136,s=Array(25).fill(0n),padded=[...msg,d];while(padded.length%rate)padded.push(0);padded[padded.length-1]^=128;for(let off=0;off<padded.length;off+=rate){for(let i=0;i<rate;i++)s[i>>3]^=BigInt(padded[off+i])<<BigInt((i%8)*8);perm(s,rounds)}const out=[];while(out.length<n){for(let i=0;i<rate&&out.length<n;i++)out.push(Number((s[i>>3]>>BigInt((i%8)*8))&255n));if(out.length<n)perm(s,rounds)}return out}
  const require=(ok,msg)=>{if(!ok)throw Error(msg)};
  require(hex(ts(31,[],64))==="367a329dafea871c7802ec67f905ae13c57695dc2c6663c61035f59a18f8e7db11edc0e12e91ea60eb6b32df06dd7f002fbafabb6e13ec1cc20d995547600db0","RFC9861 KAT");
  require(hex(ts(6,[],32,24))==="a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a","SHA3 KAT");
  require(hex(ts(31,[],32,24))==="46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f","SHAKE256 KAT");
  const label=Array.from("PulseDAG/PulseHash/round-study/v1",c=>c.charCodeAt(0));
  return old.vectors.map(row=>{
    const pre=fromHex(row.pre_pow_hex),n=BigInt(row.nonce),nonce=Array.from({length:8},(_,i)=>Number((n>>BigInt(i*8))&255n));
    const P=ts(17,pre),A=ts(18,[...P,...nonce]),B=ts(19,A);
    require(hex(P)===row.prehash&&hex(A)===row.nonce_stage&&hex(B)===row.two_stage,"old pin mismatch "+row.name);
    const compute=rounds=>{const h=(stage,msg)=>ts(31,[...label,stage,...msg],32,rounds);const p=h(1,pre),a=h(2,[...p,...nonce]),b=h(3,a);return {prehash:hex(p),nonce_stage:hex(a),two_stage:hex(b)}};
    return {name:row.name,pre_pow_hex:row.pre_pow_hex,nonce:row.nonce,turbo12:compute(12),shake24:compute(24)};
  });
}
const root = new URL("../docs/fixtures/", import.meta.url);
const old = JSON.parse(readFileSync(fileURLToPath(new URL("pulsehash_matrix_controls_vectors.json", root)), "utf8"));
const actual = makeStudy(old);
const expected = JSON.parse(readFileSync(fileURLToPath(new URL("pulsehash_round_study_vectors.json", root)), "utf8")).vectors;
if (JSON.stringify(actual) !== JSON.stringify(expected)) throw Error("round-study fixture mismatch");
console.log("PASS RFC9861, SHA3-256, SHAKE256 KATs; " + actual.length + " original and round-study rows");
