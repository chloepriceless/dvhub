// Verhalten von ui-1.1/mehrere-autos.js beim Löschen eines Einmal-Ziels, mit nachgebautem Dreiwege-Abgleich
// (config_base_merge.rs). Aufruf: node scripts/test-ui-mehrere-autos.js
const fs=require('fs'),vm=require('vm'),assert=require('assert');
function E(t){const e={tag:t,children:[],listeners:{},hidden:false,disabled:false,className:'',setAttribute(){},
 appendChild(c){this.children.push(c);return c},addEventListener(n,f){this.listeners[n]=f},contains(){return false}};
 let txt='';Object.defineProperty(e,'textContent',{get(){return txt},set(v){txt=String(v);if(v==='')e.children=[]}});return e}
const J=x=>JSON.parse(JSON.stringify(x)),same=(a,b)=>JSON.stringify(a)===JSON.stringify(b),O=x=>x&&typeof x==='object'&&!Array.isArray(x);
function merge(i,b,c,k){if(same(i,b))return c;if(!(O(i)&&O(b)&&O(c))){if(!same(c,b)&&!same(c,i))k.push(1);return i}const o={};for(const n of new Set([...Object.keys(c),...Object.keys(b),...Object.keys(i)])){const v=merge(i[n],b[n],c[n],k);if(v!==undefined)o[n]=v}return o}
const wait=()=>new Promise(r=>setTimeout(r,20));
async function page(start){const s={cfg:J(start),posts:[]},els=[],body=E('body');
 const document={readyState:'complete',hidden:false,activeElement:null,body:{},
  createElement:t=>{const e=E(t);els.push(e);return e},createTextNode:t=>E('#text'),
  querySelector:q=>q.includes('settings.js')?{}:q.includes('sa-cfg-card-body')?body:null,
  getElementById:id=>els.find(e=>e.id===id)||null,addEventListener(){}};
 const lps={loadpoints:[{id:1,title:'Eins'},{id:2,title:'Zwei',vehicleCapacityWh:50000},{id:3,title:'Drei',vehicleCapacityWh:75000}]};
 const ctx={document,window:{},MutationObserver:class{observe(){}},requestAnimationFrame(){},setInterval(){},Date,JSON,Number,Array,Object,String,Math,isNaN,isFinite,Error,Promise,
  fetch:async(p,o)=>{if(p==='/api/integrations/evcc')return{ok:true,json:async()=>J(lps)};if(p==='/api/license/state')return{ok:true,json:async()=>({status:'active'})};
   if(!o)return{ok:true,json:async()=>({config:J(s.cfg)})};const b=JSON.parse(o.body),k=[];const m=merge(b.config,b.base,s.cfg,k);s.posts.push(b);
   if(k.length)return{ok:false,status:409,json:async()=>({ok:false,error:'config_conflict'})};s.cfg=m;return{ok:true,json:async()=>({ok:true,config:J(m)})}}};
 vm.createContext(ctx);vm.runInContext(fs.readFileSync(require('path').join(__dirname,'../ui-1.1/mehrere-autos.js'),'utf8'),ctx);await wait();
 const btn=t=>{const b=els.filter(e=>e.tag==='button'&&e.textContent===t).pop();assert.ok(b,'Knopf '+t+' fehlt');return b};
 s.click=async t=>{btn(t).listeners.click();await wait()};
 s.hints=()=>els.filter(e=>e.tag==='span'&&e.className==='ma-hint').map(e=>e.textContent);
 s.status=()=>{const p=els.filter(e=>e.tag==='p'&&/ma-status/.test(e.className)).pop();return p?p.textContent:''};
 return s}
const T=[];const test=(n,f)=>T.push([n,f]);
const AT='2030-01-10T06:00:00.000Z';
const start=()=>({optimizer:{evEvccLoadpoint:1,evCars:[{loadpoint:2,evDepartureOnce:AT,evDepartureOnceMinSocPct:60}]}});
test('unverändertes Einmal-Ziel wird gelöscht',async()=>{const s=await page(start());await s.click('Mehr Angaben');await s.click('Löschen');
 assert.deepStrictEqual(s.cfg.optimizer.evCars,[{loadpoint:2}])});
test('anderswo geänderter Prozentwert bei gleicher Abfahrt: Konflikt, nichts gelöscht',async()=>{const s=await page(start());await s.click('Mehr Angaben');
 s.cfg.optimizer.evCars[0].evDepartureOnceMinSocPct=90;await s.click('Löschen');
 assert.deepStrictEqual(s.cfg.optimizer.evCars,[{loadpoint:2,evDepartureOnce:AT,evDepartureOnceMinSocPct:90}]);assert.match(s.status(),/anderswo geändert/)});
test('anderswo geänderte Abfahrt: Konflikt, nichts gelöscht',async()=>{const s=await page(start());await s.click('Mehr Angaben');
 s.cfg.optimizer.evCars[0].evDepartureOnce='2030-01-11T06:00:00.000Z';await s.click('Löschen');
 assert.equal(s.cfg.optimizer.evCars[0].evDepartureOnce,'2030-01-11T06:00:00.000Z');assert.match(s.status(),/anderswo geändert/)});
const week=r=>[1,2,3,4,5,6,7].map(d=>Object.assign({day:d,departure:'07:00'},r));
test('Tagesziel targetValue (%) ist das Ziel zur Abfahrt, auch gegen den Höchst-Ladestand',async()=>{
 const s=await page({optimizer:{evEvccLoadpoint:1,evCars:[{loadpoint:2,evMaxSocPct:85,evWeeklyDepartures:week({targetValue:90})}]}});await s.click('Mehr Angaben');
 assert.ok(s.hints().some(h=>/liegt unter dem Ziel zur Abfahrt \(90 %\)/.test(h)),s.hints().join(' | '))});
test('Tagesziel in km mit Verbrauch und Akkugröße aus evcc: in Prozent wie im Planer',async()=>{
 const s=await page({optimizer:{evEvccLoadpoint:1,evCars:[{loadpoint:2,evTargetMode:'km',evConsumptionKwhPer100km:18,evMaxSocPct:85,evWeeklyDepartures:week({targetValue:200})}]}});await s.click('Mehr Angaben');
 assert.ok(s.hints().includes('leer = 72 % zur Abfahrt'),s.hints().join(' | '))});
test('Tagesziel in km ohne Verbrauch: nicht berechenbar wie im Planer, keine Prozentzahl',async()=>{
 const s=await page({optimizer:{evEvccLoadpoint:1,evCars:[{loadpoint:2,evTargetMode:'km',evMaxSocPct:85,evWeeklyDepartures:week({targetValue:200})}]}});await s.click('Mehr Angaben');
 assert.ok(!s.hints().some(h=>/% zur Abfahrt|Ziel zur Abfahrt \(/.test(h)),s.hints().join(' | '))});
test('Tagesziel in kWh ohne Akkugröße: Vorgabe 50 kWh wie im Planer',async()=>{
 const s=await page({optimizer:{evEvccLoadpoint:1,evCars:[{loadpoint:4,evTargetMode:'kwh',evMaxSocPct:85,evWeeklyDepartures:week({targetValue:30})}]}});await s.click('Mehr Angaben');
 assert.ok(s.hints().includes('leer = 60 % zur Abfahrt'),s.hints().join(' | '))});
test('evCapacityWh: null überdeckt die Akkugröße aus evcc wie im Planer',async()=>{
 const s=await page({optimizer:{evEvccLoadpoint:1,evCars:[{loadpoint:3,evCapacityWh:null,evTargetMode:'kwh',evMaxSocPct:85,evWeeklyDepartures:week({targetValue:30})}]}});await s.click('Mehr Angaben');
 assert.ok(s.hints().includes('leer = 60 % zur Abfahrt'),s.hints().join(' | '))});
test('leeres minSocPct neben targetValue',async()=>{
 const s=await page({optimizer:{evEvccLoadpoint:1,evCars:[{loadpoint:2,evWeeklyDepartures:week({minSocPct:'',targetValue:60})}]}});await s.click('Mehr Angaben');
 assert.ok(s.hints().includes('leer = 60 % zur Abfahrt'),s.hints().join(' | '))});
(async()=>{let bad=0;for(const[n,f]of T){try{await f();console.log('ok',n)}catch(e){bad++;console.log('ROT',n,'|',e.message.split('\n')[0])}}process.exit(bad?1:0)})();
