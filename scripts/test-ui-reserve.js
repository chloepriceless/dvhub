// Verhalten von ui-1.1/reserve.js beim Speichern, mit nachgebautem Dreiwege-Abgleich (config_base_merge.rs).
// Aufruf: node scripts/test-ui-reserve.js
const fs=require('fs'),vm=require('vm'),assert=require('assert');
function E(t){return{set value(v){this._v=String(v)},get value(){return this._v||''},tag:t,children:[],dataset:{},listeners:{},hidden:false,disabled:false,validity:{badInput:false},appendChild(c){this.children.push(c);return c},addEventListener(n,f){this.listeners[n]=f},focus(){}}}
const J=x=>JSON.parse(JSON.stringify(x)),same=(a,b)=>JSON.stringify(a)===JSON.stringify(b),O=x=>x&&typeof x==='object'&&!Array.isArray(x);
function merge(i,b,c,k){if(same(i,b))return c;if(!(O(i)&&O(b)&&O(c))){if(!same(c,b)&&!same(c,i))k.push(1);return i}const o={};for(const n of new Set([...Object.keys(c),...Object.keys(b),...Object.keys(i)])){const v=merge(i[n],b[n],c[n],k);if(v!==undefined)o[n]=v}return o}
const wait=()=>new Promise(r=>setTimeout(r,20));
async function page(start){const s={cfg:J(start),posts:[]},els=[],body=E('body');
 const document={readyState:'complete',body:{},createElement:t=>{const e=E(t);els.push(e);return e},querySelector:()=>body,getElementById:()=>null,addEventListener(){}};
 const ctx={document,window:{},MutationObserver:class{observe(){}},requestAnimationFrame(){},JSON,Number,Array,Error,Promise,fetch:async(p,o)=>{if(!o)return{ok:true,json:async()=>({config:J(s.cfg)})};const b=JSON.parse(o.body),k=[];const m=merge(b.config,b.base,s.cfg,k);s.posts.push(b);if(k.length)return{ok:false,status:409,json:async()=>({ok:false,error:'config_conflict'})};s.cfg=m;return{ok:true,json:async()=>({ok:true,config:J(m)})}}};
 vm.createContext(ctx);vm.runInContext(fs.readFileSync(require('path').join(__dirname,'../ui-1.1/reserve.js'),'utf8'),ctx);await wait();
 s.sel=els.find(e=>e.tag==='select');s.inp=els.find(e=>e.tag==='input');s.price=els.filter(e=>e.tag==='input')[1];s.field=els.find(e=>e.children.includes(s.price));s.st=els.find(e=>e.tag==='p');
 s.set=async(e,v)=>{e.value=v;e.listeners.change();await wait()};return s}
const T=[];const test=(n,f)=>T.push([n,f]);
test('anderswo geänderte Prozent bleiben, wenn hier nur der Modus wechselt',async()=>{const s=await page({optimizer:{eosReserveSocPct:30}});s.cfg.optimizer.eosReserveSocPct=45;await s.set(s.sel,'window');assert.deepStrictEqual(s.cfg.optimizer,{eosReserveSocPct:45,eosReserveMode:'window'});assert.equal(s.inp.value,'45')});
test('anderswo geänderter Modus bleibt, wenn hier nur Prozent wechselt',async()=>{const s=await page({optimizer:{eosReserveSocPct:30,eosReserveMode:'soft'}});s.cfg.optimizer.eosReserveMode='window';await s.set(s.inp,'40');assert.deepStrictEqual(s.cfg.optimizer,{eosReserveSocPct:40,eosReserveMode:'window'});assert.equal(s.sel.value,'window')});
test('dasselbe Feld anderswo geändert: Konflikt, nichts überschrieben',async()=>{const s=await page({optimizer:{eosReserveSocPct:30}});s.cfg.optimizer.eosReserveSocPct=45;await s.set(s.inp,'40');assert.equal(s.cfg.optimizer.eosReserveSocPct,45);assert.match(s.st.textContent,/anderswo geändert/)});
test('zweimal nacheinander speichern ohne falschen Konflikt',async()=>{const s=await page({optimizer:{eosReserveSocPct:30}});await s.set(s.inp,'40');await s.set(s.inp,'50');await s.set(s.sel,'window');assert.deepStrictEqual(s.cfg.optimizer,{eosReserveSocPct:50,eosReserveMode:'window'})});
test('aus, dann weich mit neuer Prozentzahl',async()=>{const s=await page({a:1,optimizer:{eosReserveSocPct:30,eosReserveMode:'window'}});await s.set(s.sel,'off');assert.deepStrictEqual(s.cfg,{a:1,optimizer:{}});const n=s.posts.length;await s.set(s.sel,'soft');assert.equal(s.posts.length,n);await s.set(s.inp,'40');assert.deepStrictEqual(s.cfg.optimizer,{eosReserveSocPct:40,eosReserveMode:'soft'})});
test('ohne optimizer und mit ungültiger Zahl',async()=>{const s=await page({});await s.set(s.sel,'soft');await s.set(s.inp,'130');assert.equal(s.posts.length,0);await s.set(s.inp,'35');assert.deepStrictEqual(s.cfg,{optimizer:{eosReserveSocPct:35,eosReserveMode:'soft'}})});
test('Reservewert nur bei weich, leer schaltet auf Automatik',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:50}});
 assert(!s.field.hidden);assert.equal(s.price.value,'');
 await s.set(s.price,'21.5');assert.equal(s.cfg.optimizer.eosReserveValueCtKwh,21.5);
 await s.set(s.price,'');assert(!('eosReserveValueCtKwh' in s.cfg.optimizer));
 await s.set(s.price,'0');assert.strictEqual(s.cfg.optimizer.eosReserveValueCtKwh,0);
 await s.set(s.sel,'window');assert(s.field.hidden);assert(!('eosReserveValueCtKwh' in s.cfg.optimizer));
 await s.set(s.sel,'off');assert(s.field.hidden);
});
test('ungültiger Reservewert ändert nichts',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:50,eosReserveValueCtKwh:20}});
 assert.equal(s.price.value,'20');
 for(const v of ['-1','1e999'])await s.set(s.price,v);
 s.price.validity.badInput=true;await s.set(s.price,'');assert.equal(s.posts.length,0);
});
(async()=>{let bad=0;for(const[n,f]of T){try{await f();console.log('ok',n)}catch(e){bad++;console.log('ROT',n,'|',e.message.split('\n')[0])}}process.exit(bad?1:0)})();
