// Verhalten von ui-1.1/reserve.js beim Speichern, mit nachgebautem Dreiwege-Abgleich (config_base_merge.rs).
// Aufruf: node scripts/test-ui-reserve.js
const fs=require('fs'),vm=require('vm'),assert=require('assert');
function E(t){return{set value(v){this._v=String(v)},get value(){return this._v||''},tag:t,children:[],dataset:{},listeners:{},hidden:false,disabled:false,checked:false,validity:{badInput:false},appendChild(c){this.children.push(c);return c},replaceChildren(...c){this.children=c},addEventListener(n,f){this.listeners[n]=f},focus(){}}}
const J=x=>JSON.parse(JSON.stringify(x)),same=(a,b)=>JSON.stringify(a)===JSON.stringify(b),O=x=>x&&typeof x==='object'&&!Array.isArray(x);
function merge(i,b,c,k){if(same(i,b))return c;if(!(O(i)&&O(b)&&O(c))){if(!same(c,b)&&!same(c,i))k.push(1);return i}const o={};for(const n of new Set([...Object.keys(c),...Object.keys(b),...Object.keys(i)])){const v=merge(i[n],b[n],c[n],k);if(v!==undefined)o[n]=v}return o}
const wait=()=>new Promise(r=>setTimeout(r,20));
async function page(start){const s={cfg:J(start),posts:[]},els=[],body=E('body');
 const document={readyState:'complete',body:{},createElement:t=>{const e=E(t);els.push(e);return e},querySelector:()=>body,getElementById:()=>null,addEventListener(){}};
 const checks=[];s.checks=checks;
 const ctx={document,window:{DVhubBuildWatch:{registerUnsavedCheck:f=>checks.push(f)}},MutationObserver:class{constructor(f){s.mutate=f}observe(){}},requestAnimationFrame:f=>f(),JSON,Number,Array,Error,Promise,fetch:async(p,o)=>{if(!o)return{ok:true,json:async()=>({config:J(s.cfg)})};const b=JSON.parse(o.body),k=[];const m=merge(b.config,b.base,s.cfg,k);s.posts.push(b);if(k.length)return{ok:false,status:409,json:async()=>({ok:false,error:'config_conflict'})};s.cfg=m;return{ok:true,json:async()=>({ok:true,config:J(m)})}}};
 vm.createContext(ctx);vm.runInContext(fs.readFileSync(require('path').join(__dirname,'../ui-1.1/reserve.js'),'utf8'),ctx);await wait();
 s.sel=els.find(e=>e.tag==='select');s.inp=els.find(e=>e.tag==='input');s.price=els.filter(e=>e.tag==='input')[1];s.field=els.find(e=>e.children.includes(s.price));s.st=els.find(e=>e.tag==='p');
 s.set=async(e,v)=>{e.value=v;e.listeners.change();await wait()};
 s.els=els;s.logic=ctx.window.DVhubReserve;
 s.btn=t=>els.find(e=>e.tag==='button'&&e.textContent===t);
 s.click=async t=>{const b=s.btn(t);if(!b.disabled)b.listeners.click();await wait()};
 s.tbody=els.find(e=>e.tag==='tbody');
 s.cell=(i,k)=>{const f=x=>x.dataset&&x.dataset.i===String(i)&&x.dataset.k===k?x:(x.children||[]).map(f).find(Boolean);return f(s.tbody)};
 s.month=m=>els.find(e=>e.dataset.month===String(m));
 s.quick=k=>els.filter(e=>e.tag==='input'&&!e.dataset.k&&!e.dataset.month).slice(2)[{pct:0,start:1,end:2,from:3,to:4}[k]];
 return s}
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
// ── Zeitfenster (eosReserveWindows) ──
test('Logik: Fenster prüfen und so speichern, wie der Server sie annimmt',async()=>{
 const s=await page({});const L=s.logic;
 assert.deepStrictEqual(J(L.checkWindow({start:'06:00',end:'22:00',month:'3',value:'10',dayOfWeek:6,date:''})),[]);
 for(const w of [{start:'25:00',end:'00:00'},{start:'06:00'},{start:'00:00',end:'00:00',month:13},{start:'00:00',end:'00:00',value:101},{start:'00:00',end:'00:00',value:'viel'},{start:'00:00',end:'00:00',date:'2027-02-30'},{start:'00:00',end:'00:00',dayOfWeek:7},'x'])
  assert(L.checkWindow(w).length>0,JSON.stringify(w));
 assert.deepStrictEqual(J(L.serializeWindow({start:' 06:00',end:'22:00',month:'3',value:'10,5',dayOfWeek:'sunday',date:'',x:1})),{start:'06:00',end:'22:00',month:3,value:10.5,dayOfWeek:6,x:1});
 assert.deepStrictEqual(J(L.serializeWindow({start:'06:00',end:'22:00',month:null,value:'',dayOfWeek:null})),{start:'06:00',end:'22:00'});
});
test('Logik: Monate und Tage als Fenster, mit Vorrang an der richtigen Stelle',async()=>{
 const s=await page({});const L=s.logic;
 assert.deepStrictEqual(J(L.monthWindows([10,3],30,'00:00','00:00')),[{start:'00:00',end:'00:00',month:3,value:30},{start:'00:00',end:'00:00',month:10,value:30}]);
 const feb=L.dateWindows('2027-02-20','2027-02-28',20);
 assert.equal(feb.length,9);assert.deepStrictEqual(J(feb[0]),{start:'00:00',end:'00:00',date:'2027-02-20',value:20});assert.equal(feb[8].date,'2027-02-28');
 assert.equal(L.dateWindows('2027-02-28','2027-02-20',20),null);
 assert.equal(L.dateWindows('2027-01-01','2027-03-31',20),null,'höchstens 62 Tage');
 assert.equal(L.dateWindows('2027-02-30','2027-03-02',20),null);
 const list=[{start:'00:00',end:'00:00',date:'2027-02-25'},{start:'00:00',end:'00:00',month:1},{start:'06:00',end:'22:00'}];
 assert.equal(L.insertIndex(list,'month'),2);assert.equal(L.insertIndex(list,'date'),0);assert.equal(L.insertIndex([],'month'),0);
});
test('Schnelleingabe Monate → Prozent legt je Monat ein Fenster vor dem allgemeinen an',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'}]}});
 assert.equal(s.tbody.children.length,1);
 for(let m=3;m<=9;m++)s.month(m).checked=true;
 s.quick('pct').value='10';
 await s.click('Monate anlegen');
 assert.equal(s.tbody.children.length,8);assert.equal(s.posts.length,0,'erst mit „Fenster speichern“');
 await s.click('Fenster speichern');
 const w=s.cfg.optimizer.eosReserveWindows;
 assert.equal(w.length,8);
 assert.deepStrictEqual(w[0],{start:'00:00',end:'00:00',month:3,value:10});
 assert.deepStrictEqual(w[6],{start:'00:00',end:'00:00',month:9,value:10});
 assert.deepStrictEqual(w[7],{start:'06:00',end:'22:00'});
 assert.equal(s.cfg.optimizer.eosReserveSocPct,40);
});
test('Prozent und Monat je Fenster bearbeiten, Reihenfolge ändern, löschen',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'},{start:'00:00',end:'00:00',month:10,value:30}]}});
 await s.set(s.cell(1,'value'),'35');
 const sel=s.cell(0,'month');sel.value='11';sel.listeners.change();await wait();
 // Zeile 1 (Oktober) nach oben.
 const up=s.tbody.children[1].children.at(-1).children[0];up.listeners.click();await wait();
 await s.click('Fenster speichern');
 assert.deepStrictEqual(s.cfg.optimizer.eosReserveWindows,[{start:'00:00',end:'00:00',month:10,value:35},{start:'06:00',end:'22:00',month:11}]);
 const del=s.tbody.children[0].children.at(-1).children[2];del.listeners.click();await wait();
 s.tbody.children[0].children.at(-1).children[2].listeners.click();await wait();
 await s.click('Fenster speichern');
 assert(!('eosReserveWindows' in s.cfg.optimizer),'keine Fenster → Feld weg (Standard 6–22 Uhr)');
});
test('fehlerhaftes Fenster sperrt das Speichern',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'}]}});
 await s.set(s.cell(0,'date'),'2027-02-30');
 assert(s.btn('Fenster speichern').disabled);
 s.btn('Fenster speichern').listeners.click();await wait();
 assert.equal(s.posts.length,0);
 assert.equal(s.tbody.children[0].className,'is-error');
 await s.set(s.cell(0,'value'),'120');
 assert.match(s.tbody.children[0].title,/Prozent/);
});
test('Schnelleingabe bei leerer Liste behält die Vorgabe 6–22 Uhr für die übrigen Monate (Opus 18.12.)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:30}});
 s.month(11).checked=true;s.month(12).checked=true;s.quick('pct').value='50';
 await s.click('Monate anlegen');await s.click('Fenster speichern');
 const w=s.cfg.optimizer.eosReserveWindows;
 assert.equal(w.length,3);assert.equal(w[0].month,11);assert.equal(w[1].month,12);
 assert.deepStrictEqual(w[2],{start:'06:00',end:'22:00'});
});
test('Monatsfenster kommen unter reine Wochentagsfenster (Opus 18.12.)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:30,eosReserveWindows:[{start:'00:00',end:'00:00',dayOfWeek:5,value:60},{start:'06:00',end:'22:00'}]}});
 s.month(12).checked=true;s.quick('pct').value='40';
 await s.click('Monate anlegen');await s.click('Fenster speichern');
 const w=s.cfg.optimizer.eosReserveWindows;
 assert.equal(w.length,3);assert.equal(w[0].dayOfWeek,5);assert.equal(w[1].month,12);assert.deepStrictEqual(w[2],{start:'06:00',end:'22:00'});
});
test('abgelaufene Datumsfenster räumt die Schnelleingabe weg (Opus 18.12.)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:30,eosReserveWindows:[{start:'00:00',end:'00:00',date:'2020-01-01',value:50},{start:'06:00',end:'22:00'}]}});
 s.month(1).checked=true;s.quick('pct').value='40';
 await s.click('Monate anlegen');await s.click('Fenster speichern');
 const w=s.cfg.optimizer.eosReserveWindows;
 assert.ok(!w.some(x=>x.date==='2020-01-01'),'altes Datum bleibt');assert.equal(w.length,2);
});
test('abgelehnte Schnelleingabe lässt die Tabelle am selben Entwurf (Codex 18.12.)',async()=>{
 const ws=[{start:'00:00',end:'00:00',date:'2020-01-01',value:50}];for(let m=1;m<=3;m++)ws.push({start:'00:00',end:'00:00',month:m,value:30});
 const s=await page({optimizer:{eosReserveSocPct:30,eosReserveWindows:ws}});
 s.quick('pct').value='20';s.quick('from').value='2027-01-01';s.quick('to').value='2027-03-03';
 await s.click('Tage anlegen');
 // Nach der Ablehnung: Februar (Zeile 2) auf 45 % setzen und speichern – es muss der Februar sein, nicht der März.
 await s.set(s.cell(2,'value'),'45');
 await s.click('Fenster speichern');
 const w=s.cfg.optimizer.eosReserveWindows;
 assert.equal(w.find(x=>x.month===2).value,45);assert.equal(w.find(x=>x.month===3).value,30);
});
test('Datumsfenster von gestern (über Mitternacht) bleibt, nur ältere gehen (Codex 18.12.)',async()=>{
 const d=new Date(Date.now()-86400000),y=d.getFullYear()+'-'+String(d.getMonth()+1).padStart(2,'0')+'-'+String(d.getDate()).padStart(2,'0');
 const s=await page({optimizer:{eosReserveSocPct:30,eosReserveWindows:[{start:'22:00',end:'06:00',date:y,value:50},{start:'06:00',end:'22:00'}]}});
 s.month(1).checked=true;s.quick('pct').value='40';await s.click('Monate anlegen');await s.click('Fenster speichern');
 assert.ok(s.cfg.optimizer.eosReserveWindows.some(x=>x.date===y));
});
test('Liste nur aus alten Tagen bekommt kein 6–22-Uhr-Fenster (Codex 18.12.)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:30,eosReserveWindows:[{start:'00:00',end:'00:00',date:'2020-01-01',value:50}]}});
 s.month(1).checked=true;s.quick('pct').value='40';await s.click('Monate anlegen');await s.click('Fenster speichern');
 assert.deepStrictEqual(s.cfg.optimizer.eosReserveWindows,[{start:'00:00',end:'00:00',month:1,value:40}]);
});
test('Zeitraum → Prozent: Tagesfenster ganz oben',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'00:00',end:'00:00',month:2,value:40}]}});
 s.quick('pct').value='20';s.quick('from').value='2027-02-25';s.quick('to').value='2027-02-28';
 await s.click('Tage anlegen');await s.click('Fenster speichern');
 const w=s.cfg.optimizer.eosReserveWindows;
 assert.equal(w.length,5);assert.equal(w[0].date,'2027-02-25');assert.equal(w[3].date,'2027-02-28');assert.deepStrictEqual(w[4],{start:'00:00',end:'00:00',month:2,value:40});
});
test('ungespeicherte Fenster überstehen das Speichern der Höhe',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 await s.click('+ Fenster');
 await s.set(s.inp,'45');
 assert.equal(s.cfg.optimizer.eosReserveSocPct,45);assert(!('eosReserveWindows' in s.cfg.optimizer));
 assert.equal(s.tbody.children.length,1);assert(!s.btn('Fenster speichern').disabled);
 await s.click('Fenster speichern');
 assert.deepStrictEqual(s.cfg.optimizer.eosReserveWindows,[{start:'06:00',end:'22:00'}]);
});
test('Zeitfenster nur sichtbar, wenn die Reserve an ist',async()=>{
 const s=await page({});const box=s.els.find(e=>e.className==='ma-rw');
 assert(box.hidden);await s.set(s.sel,'soft');assert(!box.hidden);
});
// ── Codex Runde 1 ──
test('ungespeicherte Fenster behalten ihren Abgleichsstand: fremde Änderung am selben Feld ist ein Konflikt',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'}]}});
 await s.set(s.cell(0,'value'),'35');
 s.cfg.optimizer.eosReserveWindows=[{start:'05:00',end:'22:00'}];
 await s.set(s.inp,'45');
 assert.equal(s.cfg.optimizer.eosReserveSocPct,45);
 assert.equal(s.cell(0,'value').value,'35','Entwurf bleibt');
 await s.click('Fenster speichern');
 assert.deepStrictEqual(J(s.cfg.optimizer.eosReserveWindows),[{start:'05:00',end:'22:00'}],'nichts überschrieben');
 assert.match(s.st.textContent,/anderswo geändert/);
});
test('während des Speicherns ist der Editor gesperrt',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 await s.click('+ Fenster');
 s.btn('Fenster speichern').listeners.click();
 assert(s.btn('+ Fenster').disabled,'Hinzufügen gesperrt');
 assert(s.cell(0,'start').disabled,'Zellen gesperrt');
 await wait();
 assert(!s.btn('+ Fenster').disabled);
 assert.deepStrictEqual(J(s.cfg.optimizer.eosReserveWindows),[{start:'06:00',end:'22:00'}]);
});
test('ungültige Eingabe im Feld (badInput) sperrt das Speichern',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'00:00',end:'00:00',date:'2027-02-25',value:20}]}});
 const d=s.cell(0,'date');d.validity={badInput:true};await s.set(d,'');
 assert(s.btn('Fenster speichern').disabled);
 assert.equal(s.tbody.children[0].className,'is-error');
});
test('ohne gespeicherte Höhe lassen sich keine Fenster speichern',async()=>{
 const s=await page({});
 await s.set(s.sel,'soft');
 await s.click('+ Fenster');
 s.btn('Fenster speichern').listeners.click();await wait();
 assert.equal(s.posts.length,0);
 assert.match(s.els.filter(e=>e.className&&String(e.className).startsWith('ma-hint')).map(e=>e.textContent).join('|'),/Höhe der Reserve/);
});
test('Ändern einer Zelle baut die Tabelle nicht neu (Knöpfe bleiben bedienbar)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'},{start:'00:00',end:'00:00',month:1}]}});
 const row=s.tbody.children[1];
 await s.set(s.cell(1,'value'),'30');
 assert.strictEqual(s.tbody.children[1],row);
});
test('Uhrzeiten wie 7:00 werden als 07:00 angezeigt und gespeichert',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'7:00',end:' 22:00'}]}});
 assert.equal(s.cell(0,'start').value,'07:00');
 await s.set(s.cell(0,'value'),'30');await s.click('Fenster speichern');
 assert.deepStrictEqual(J(s.cfg.optimizer.eosReserveWindows),[{start:'07:00',end:'22:00',value:30}]);
});
test('Schnelleingabe prüft die Höchstzahl vor dem Anlegen',async()=>{
 const five=[1,2,3,4,5].map(m=>({start:'00:00',end:'00:00',month:m}));
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:five}});
 s.quick('pct').value='20';s.quick('from').value='2027-01-01';s.quick('to').value='2027-03-03';
 await s.click('Tage anlegen');
 assert.equal(s.tbody.children.length,5);
 assert.match(s.els.filter(e=>e.className&&String(e.className).startsWith('ma-hint')).map(e=>e.textContent).join('|'),/Höchstens 64/);
});
// ── Codex Runde 2 ──
test('Speichern der Höhe sperrt die Fenster, ohne die Tabelle neu zu bauen; danach lassen sie sich speichern',async()=>{
 const s=await page({});
 await s.set(s.sel,'soft');
 await s.click('+ Fenster');
 const row=s.tbody.children[0];
 s.inp.value='40';s.inp.listeners.change();
 assert(s.btn('Fenster speichern').disabled,'Fenster-Speichern wartet auf die Höhe');
 assert(s.cell(0,'start').disabled,'Zellen gesperrt');
 assert.strictEqual(s.tbody.children[0],row,'nicht neu gebaut');
 await wait();
 assert.equal(s.cfg.optimizer.eosReserveSocPct,40);
 assert(!s.cell(0,'start').disabled);
 await s.click('Fenster speichern');
 assert.deepStrictEqual(J(s.cfg.optimizer.eosReserveWindows),[{start:'06:00',end:'22:00'}]);
});
test('Schnelleingabe: unfertige Uhrzeit wird nicht zu Mitternacht',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 s.month(1).checked=true;s.quick('pct').value='40';
 const st=s.quick('start');st.value='';st.validity={badInput:true};
 await s.click('Monate anlegen');
 assert.equal(s.tbody.children.length,0);
});
test('Logik: Datum, Monat und Wochentag müssen zusammenpassen',async()=>{
 const s=await page({});const L=s.logic;
 assert.deepStrictEqual(J(L.checkWindow({start:'00:00',end:'00:00',date:'2027-02-25',month:2,dayOfWeek:3})),[]);
 assert(L.checkWindow({start:'00:00',end:'00:00',date:'2027-02-25',month:3}).length>0);
 assert(L.checkWindow({start:'00:00',end:'00:00',date:'2027-02-25',dayOfWeek:4}).length>0);
});
test('Logik und Hinweis: Fenster ohne Planungsschritt',async()=>{
 const s0=await page({});const L=s0.logic;
 const w={start:'17:15',end:'17:45'};
 assert(L.slotless(w,3600));assert(L.slotless(w,undefined),'Vorgabe 1 h');
 assert(!L.slotless(w,900));assert(!L.slotless(w,1800),'1800 rechnet als 900');
 assert(!L.slotless({start:'23:30',end:'00:30'},3600),'über Mitternacht');
 assert(!L.slotless({start:'00:00',end:'00:00'},3600));
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[w]}});
 assert.match(s.els.filter(e=>e.className&&String(e.className).startsWith('ma-hint')).map(e=>e.textContent).join('|'),/Planungsschritt/);
});
// ── Codex Runde 3 ──
test('Speichern prüft die Felder selbst: unfertiges Datum ohne change sperrt',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'00:00',end:'00:00'}]}});
 await s.click('+ Fenster');
 const d=s.cell(0,'date');d.validity={badInput:true};
 s.btn('Fenster speichern').listeners.click();await wait();
 assert.equal(s.posts.length,0);
 assert.match(s.els.filter(e=>e.className&&String(e.className).startsWith('ma-hint')).map(e=>e.textContent).join('|'),/unvollständig/);
});
test('Hinweis „kein Planungsschritt“ bleibt nach der Schnelleingabe sichtbar',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 s.month(1).checked=true;s.quick('pct').value='40';s.quick('start').value='17:15';s.quick('end').value='17:45';
 await s.click('Monate anlegen');
 assert.equal(s.tbody.children.length,2,'Monatsfenster + Vorgabe 6–22 Uhr');
 assert.match(s.els.filter(e=>e.className&&String(e.className).startsWith('ma-hint')).map(e=>e.textContent).join('|'),/Planungsschritt/);
});
test('ungespeicherter Entwurf meldet sich beim Neuladen-Wächter',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 assert.equal(s.checks.length,1);assert.equal(s.checks[0](),false);
 await s.click('+ Fenster');assert.equal(s.checks[0](),true);
 await s.click('Fenster speichern');assert.equal(s.checks[0](),false);
});
// ── Codex Runde 4 ──
test('unfertige Eingabe übersteht den Neuaufbau der Tabelle',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'00:00',end:'00:00'}]}});
 const d=s.cell(0,'date');d.validity={badInput:true};
 await s.click('+ Fenster');
 assert.equal(s.tbody.children[0].className,'is-error');
 assert(s.btn('Fenster speichern').disabled);
});
test('während eines Speichervorgangs kein zweiter, auch nach Neuzeichnen',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 await s.click('+ Fenster');
 s.btn('Fenster speichern').listeners.click();
 s.inp.value='45';s.inp.listeners.change();
 await wait();
 assert.equal(s.posts.length,1,'nur ein POST');
});
// ── Codex Runde 5 ──
test('Löschen einer Zeile mit unfertiger Eingabe markiert nicht die nächste',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'00:00',end:'00:00',month:1},{start:'06:00',end:'22:00'}]}});
 const d=s.cell(0,'date');d.validity={badInput:true};
 s.tbody.children[0].children.at(-1).children[2].listeners.click();await wait();
 assert.equal(s.tbody.children.length,1);
 assert.equal(s.tbody.children[0].className,'');
 assert(!s.btn('Fenster speichern').disabled);
});
test('Verwerfen übernimmt keine unfertige Eingabe',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'}]}});
 await s.set(s.cell(0,'value'),'30');
 const d=s.cell(0,'date');d.validity={badInput:true};
 await s.click('Verwerfen');
 assert.equal(s.tbody.children[0].className,'');
 assert.equal(s.cell(0,'value').value,'');
});
test('Tippen (input) zählt schon als ungespeicherte Änderung',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'}]}});
 const v=s.cell(0,'value');v.value='30';v.listeners.input();
 assert.equal(s.checks[0](),true);
 assert(!s.btn('Fenster speichern').disabled);
});
test('ein veralteter Ladevorgang überschreibt nicht den gerade gespeicherten Stand',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 const old=J(s.cfg);
 await s.click('+ Fenster');await s.click('Fenster speichern');
 assert.equal(s.cfg.optimizer.eosReserveWindows.length,1);
 s.logic._showLoaded(old,0);
 assert.equal(s.tbody.children.length,1,'alter Stand verworfen');
});
test('Hinweis, wenn der lokale Planer (GENETIC) die Fenster nicht nutzt',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosProxy:{mode:'local-native'}}});
 assert(s.els.some(e=>/OHMRAKEL42/.test(e.textContent||'')&&!e.hidden));
});
// ── Codex Runde 6 ──
test('unfertige Eingabe übersteht das Speichern der Höhe',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'}]}});
 await s.set(s.cell(0,'value'),'30');
 const d=s.cell(0,'date');d.validity={badInput:true};
 await s.set(s.inp,'45');
 assert.equal(s.tbody.children[0].className,'is-error');
});
test('nur der jüngste Ladevorgang zählt',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 s.logic._showLoaded({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'01:00',end:'02:00'}]}},0,-1);
 assert.equal(s.tbody.children.length,0,'überholter Ladevorgang verworfen');
});
test('Ausschalten verwirft einen ungespeicherten Fenster-Entwurf mit Hinweis',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 await s.click('+ Fenster');
 await s.set(s.sel,'off');
 assert.equal(s.checks[0](),false);
 assert.match(s.st.textContent,/Fenster/);
});
// ── Codex Runde 7 ──
test('Ausschalten scheitert: Entwurf und Auswahl bleiben',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40}});
 await s.click('+ Fenster');
 s.cfg.optimizer.eosReserveSocPct=45;
 await s.set(s.sel,'off');
 assert.match(s.st.textContent,/anderswo geändert/);
 assert.equal(s.checks[0](),true,'Entwurf bleibt');
 assert.equal(s.tbody.children.length,1);
 assert.notEqual(s.sel.value,'off','Auswahl zurück');
});
test('erste Änderung als unfertige Eingabe übersteht das Speichern der Höhe',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'}]}});
 const d=s.cell(0,'date');d.validity={badInput:true};
 await s.set(s.inp,'45');
 assert.equal(s.tbody.children[0].className,'is-error');
 assert.equal(s.checks[0](),true);
});
// ── Codex Runde 8 ──
test('Fenster speichern wartet, solange oben eine Änderung nicht gespeichert ist',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:30}});
 s.inp.value='';s.inp.listeners.change();await wait();
 await s.click('+ Fenster');
 s.btn('Fenster speichern').listeners.click();await wait();
 assert(!('eosReserveWindows' in s.cfg.optimizer),'nicht gespeichert');
 assert.match(s.els.filter(e=>e.className&&String(e.className).startsWith('ma-hint')).map(e=>e.textContent).join('|'),/oben/);
});
test('nach gespeichertem Aus kommt eine unfertige Eingabe nicht zurück',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'}]}});
 await s.click('+ Fenster');
 const d=s.cell(0,'date');d.validity={badInput:true};
 await s.set(s.sel,'off');
 assert.equal(s.checks[0](),false);
});
test('Schwelle für gleichmäßiges Netzladen: Zahl, leer = Vorgabe, ungültig ändert nichts',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:50}});
 const eq=s.els.find(e=>e.dataset.equal==='1'),st=s.els.filter(e=>e.tag==='p').pop();
 assert.equal(eq.value,'');
 await s.set(eq,'0.3');assert.strictEqual(s.cfg.optimizer.eosChargeEqualizeCtKwh,0.3);assert.equal(s.cfg.optimizer.eosReserveSocPct,50);
 await s.set(eq,'0');assert.strictEqual(s.cfg.optimizer.eosChargeEqualizeCtKwh,0);
 const n=s.posts.length;
 for(const v of ['-1','6'])await s.set(eq,v);
 assert.equal(s.posts.length,n);assert.match(st.textContent,/0 bis 5/);
 await s.set(eq,'');assert(!('eosChargeEqualizeCtKwh' in s.cfg.optimizer));
 await s.set(s.sel,'off');assert.equal(eq.value,'');
});
test('während ein Teil speichert, sind alle Felder gesperrt (Codex)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:50}});
 const eq=s.els.find(e=>e.dataset.equal==='1');
 s.sel.value='window';s.sel.listeners.change();
 assert(eq.disabled,'Schwelle gesperrt, solange die Reserve speichert');
 await wait();assert(!eq.disabled);
 eq.value='0.2';eq.listeners.change();
 assert(s.sel.disabled&&s.inp.disabled&&s.price.disabled,'Reserve gesperrt, solange die Schwelle speichert');
 await wait();assert(!s.sel.disabled&&!s.inp.disabled&&!s.price.disabled);
 assert.deepStrictEqual(s.cfg.optimizer,{eosReserveSocPct:50,eosReserveMode:'window',eosChargeEqualizeCtKwh:0.2});
});
test('Fenster-Editor speichert: Schwelle gesperrt (Codex Sammelreview)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:40,eosReserveWindows:[{start:'06:00',end:'22:00'}]}});
 const eq=s.els.find(e=>e.dataset.equal==='1');
 for(let m=3;m<=4;m++)s.month(m).checked=true;
 s.quick('pct').value='10';
 await s.click('Monate anlegen');
 s.btn('Fenster speichern').listeners.click();
 assert(eq.disabled,'Schwelle gesperrt, solange die Fenster speichern');
 await wait();assert(!eq.disabled);
});
test('Schwelle speichern lässt eine offene Reserve-Eingabe stehen (Codex Runde 3)',async()=>{
 const s=await page({optimizer:{}});
 const eq=s.els.find(e=>e.dataset.equal==='1');
 await s.set(s.sel,'soft');assert.equal(s.posts.length,0,'ohne Prozent noch nichts gespeichert');
 await s.set(eq,'0.3');
 assert.strictEqual(s.cfg.optimizer.eosChargeEqualizeCtKwh,0.3);
 assert.equal(s.sel.value,'soft','die Auswahl oben bleibt');
 await s.set(s.inp,'35');
 assert.deepStrictEqual(s.cfg.optimizer,{eosChargeEqualizeCtKwh:0.3,eosReserveSocPct:35,eosReserveMode:'soft'});
});
test('Schwelle speichern frischt unberührte Reserve-Felder auf (Codex Runde 4)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:30}});
 const eq=s.els.find(e=>e.dataset.equal==='1');
 s.cfg.optimizer.eosReserveSocPct=45;
 await s.set(eq,'0.3');
 assert.equal(s.inp.value,'45','frischer Stand von anderswo');
 await s.set(s.sel,'window');
 assert.deepStrictEqual(s.cfg.optimizer,{eosReserveSocPct:45,eosChargeEqualizeCtKwh:0.3,eosReserveMode:'window'});
});
test('Neuaufbau der Karte während die Schwelle speichert: Reserve bleibt sichtbar (Codex Runde 5)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:30,eosReserveMode:'soft'}});
 const eq=s.els.find(e=>e.dataset.equal==='1');
 eq.value='0.3';eq.listeners.change();
 s.mutate();
 await wait();
 const sel=s.els.filter(e=>e.tag==='select').filter(e=>e.listeners.change).pop(),pct=s.els.slice(s.els.indexOf(sel)).find(e=>e.tag==='input'&&e.max==='100');
 assert.notStrictEqual(sel,s.sel,'neu aufgebaut');
 assert.equal(sel.value,'soft');assert.equal(pct.value,'30');
 assert.strictEqual(s.cfg.optimizer.eosChargeEqualizeCtKwh,0.3);
});
test('ungültiger Reservewert: Schwelle wird nicht gespeichert, Eingabe bleibt (Codex Runde 5)',async()=>{
 const s=await page({optimizer:{eosReserveSocPct:30,eosReserveMode:'soft',eosReserveValueCtKwh:20}});
 const eq=s.els.find(e=>e.dataset.equal==='1');
 s.price.value='';s.price.validity={badInput:true};
 const n=s.posts.length;
 await s.set(eq,'0.3');
 assert.equal(s.posts.length,n,'nichts gespeichert');
 assert.strictEqual(s.price.validity.badInput,true);
 s.price.validity={badInput:false};s.price.value='20';
 await s.set(s.inp,'35');
 assert.strictEqual(s.cfg.optimizer.eosReserveValueCtKwh,20);
});
test('Hinweis, wann die Schwelle nicht wirkt: Stundenraster und GENETIC (Codex Runde 5)',async()=>{
 const note=s=>s.els.find(e=>e.dataset.equalNote==='1');
 let s=await page({optimizer:{eosOptimizationIntervalSec:900}});
 assert(note(s),'Hinweis vorhanden');assert(note(s).hidden,'15 min: kein Hinweis');
 s=await page({optimizer:{eosOptimizationIntervalSec:1800}});assert(note(s).hidden,'30 min wird zu 15 min');
 s=await page({optimizer:{}});assert(!note(s).hidden);assert.match(note(s).textContent,/15 oder 30 Minuten/);
 s=await page({optimizer:{eosOptimizationIntervalSec:900,eosProxy:{mode:'local-native'}}});assert(!note(s).hidden);assert.match(note(s).textContent,/GENETIC/);
});
test('Hilfetext der Schwelle: wirkt nur mit einem Akku (Koordinator Runde 9)',async()=>{
 const s=await page({optimizer:{eosOptimizationIntervalSec:900}});
 const eq=s.els.find(e=>e.dataset.equal==='1');
 const field=s.els.find(e=>e.children&&e.children.includes(eq));
 assert(field.children.some(c=>/nur mit einem Akku/.test(c.textContent||'')),'Hinweis fehlt');
});
test('Schwelle ist neu und standardmäßig aus, Vorschlag 0,5 ct (Koordinator Runde 10)',async()=>{
 const s=await page({optimizer:{eosOptimizationIntervalSec:900}});
 const eq=s.els.find(e=>e.dataset.equal==='1');
 assert.equal(eq.placeholder,'aus');
 const field=s.els.find(e=>e.children&&e.children.includes(eq));
 assert(field.children.some(c=>/Neu, standardmäßig aus; Vorschlag 0,5 ct/.test(c.textContent||'')),'Hilfetext');
});
(async()=>{let bad=0;for(const[n,f]of T){try{await f();console.log('ok',n)}catch(e){bad++;console.log('ROT',n,'|',e.message.split('\n')[0])}}process.exit(bad?1:0)})();
