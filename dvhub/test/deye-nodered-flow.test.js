// Fertiger Node-RED-Flow „DVhub ⇄ Deye“ (docs/node-red/dvhub-deye.json): Der Kern läuft so, wie er in der Importdatei
// steht, gegen einen nachgebildeten Deye (fixtures/deye-sim.mjs). Zeit = Sekundentakte, ohne Netzwerk.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { DeyeSim } from './fixtures/deye-sim.mjs';
import { buildVenusTopicMaps } from '../transport-mqtt.js';

const datei = (p) => fileURLToPath(new URL(`../../docs/node-red/${p}`, import.meta.url));
const flow = JSON.parse(fs.readFileSync(datei('dvhub-deye.json'), 'utf8'));
const kern = flow.find((n) => n.name === 'Kern');
const sub = flow.find((n) => n.type === 'subflow');
const lauf = new Function('msg', 'node', 'context', 'env', 'Buffer', 'Date', kern.func);
const W = 'W/dvhub/settings/0/Settings/';
const N = 'N/dvhub/';
const SET = 'settings/0/Settings/';

class Anlage {
  constructor(sim, env = {}, speicher = {}) {
    this.sim = sim instanceof DeyeSim ? sim : new DeyeSim(sim);
    this.env = { ...Object.fromEntries(sub.env.map((e) => [e.name, e.value])), DEYE_IP: '10.0.0.5', STEUERN: true, ...env };
    this.speicher = speicher; // datei / broker überleben den Neustart
    this.uhr = this.uhr ?? 1.8e12; // Systemuhr in ms
    this.dvhub = null; this.netzAn = true; this.stueckeln = false; this.antworten = true;
    this.start();
  }

  start() {
    this.ctx = undefined; this.n = {}; this.status = null; this.meldungen = []; this.resets = 0; this.tcp = 0; this.s = 0;
    this.ein({ topic: 'start' });
    if (this.speicher.broker) this.ein({ topic: 'dvhub-deye/dvhub/merker', payload: this.speicher.broker, retain: true });
  }

  ein(msg) {
    const out = lauf(
      msg, {},
      // Wie ein Kontextspeicher auf Platte: Der Zustand muss reines JSON sein.
      { get: () => (this.ctx === undefined ? undefined : JSON.parse(this.ctx)), set: (k, v) => { this.ctx = JSON.stringify(v); } },
      { get: (k) => this.env[k] }, Buffer, { now: () => this.uhr },
    );
    for (const m of out[1]) {
      if (m.topic === 'dvhub-deye/dvhub/merker') { assert.equal(m.retain, true); this.speicher.broker = m.payload; } else {
        assert.equal(m.retain, false);
        this.n[m.topic.replace(N, '')] = JSON.parse(m.payload).value;
      }
    }
    for (const m of out[3]) this.speicher.datei = m.payload;
    for (const m of out[4]) this.status = m.payload;
    for (const m of out[5]) this.meldungen.push(m.payload);
    for (const m of out[6]) if (this.speicher.datei) this.ein({ topic: 'datei-gelesen', filename: m.filename, payload: this.speicher.datei });
    for (const m of out[0]) {
      if (m.reset) { this.resets += 1; continue; }
      this.tcp += 1;
      if (!this.netzAn) { this.ein({ topic: 'tcp-fehler' }); continue; }
      const a = this.sim.rahmen(m.payload);
      if (!this.antworten) { this.alt = a; continue; }
      if (this.stueckeln) for (const b of a) this.ein({ topic: 'tcp', payload: Buffer.from([b]) });
      else this.ein({ topic: 'tcp', payload: a });
    }
    return out;
  }

  schreibe(pfad, value, rest = {}) { this.ein({ topic: W + pfad, payload: JSON.stringify({ value }), ...rest }); }
  sperre(an) { this.schreibe('CGwacs/OvervoltageFeedIn', an ? 0 : 1); this.schreibe('CGwacs/PreventFeedback', an ? 1 : 0); }

  /** n Sekunden; DVhub schreibt den Sollwert alle 5 s und das Lebenszeichen alle 30 s. */
  sek(n, jede) {
    for (let i = 0; i < n; i++) {
      this.s += 1; this.uhr += 1000;
      this.sim.schritt();
      if (this.dvhub !== null) {
        if (this.s % 5 === 0) this.schreibe('CGwacs/AcPowerSetPoint', this.dvhub);
        if (this.s % 30 === 1) this.ein({ topic: 'R/dvhub/keepalive', payload: '' });
      }
      if (!this.aus && this.s % (this.tickJede || 1) === 0) this.ein({ topic: 'tick' });
      if (jede) jede(this);
    }
    return this;
  }

  steuere(soll) { this.dvhub = soll; return this; }
  get reg() { return (a) => this.sim.r.get(a); }
  get schrieb() { return this.sim.schreibzugriffe; }
}

const nah = (ist, soll, tol, was) => assert.ok(Math.abs(ist - soll) <= tol, `${was}: ${Math.round(ist)} statt ${soll} ± ${tol}`);

test('Importdatei: aus kern.js gebaut, nur eingebaute Bausteine, ohne Zugangsdaten, Steuern ab Werk aus', () => {
  execFileSync(process.execPath, [datei('src/bauen.mjs'), '--pruefen']);
  const eingebaut = ['subflow', 'tab', 'comment', 'debug', 'inject', 'function', 'change', 'catch', 'tcp request', 'mqtt in', 'mqtt out', 'mqtt-broker', 'file', 'file in'];
  for (const n of flow) assert.ok(eingebaut.includes(n.type) || n.type === `subflow:${sub.id}`, n.type);
  assert.deepEqual(kern.libs, []);
  assert.equal(new Set(flow.map((n) => n.id)).size, flow.length);
  const ids = new Set(flow.map((n) => n.id));
  for (const n of flow) for (const z of (n.wires || []).flat()) assert.ok(ids.has(typeof z === 'string' ? z : z.id));
  assert.equal(flow.some((n) => n.credentials), false);
  const feld = (name) => sub.env.find((e) => e.name === name);
  assert.equal(feld('STEUERN').value, 'false');
  assert.equal(feld('DEYE_IP').value, '');
  assert.equal(feld('MQTT_PASS').type, 'cred');
  assert.equal('value' in feld('MQTT_PASS'), false);
  assert.equal(kern.outputs, kern.wires.length);
});

test('Vertrag: Der Flow kennt jedes Lese- und Schreib-Topic, das DVhub nutzt', () => {
  const { READ_TOPICS, WRITE_TOPICS } = buildVenusTopicMaps('dvhub');
  const a = new Anlage({}).steuere(0).sek(40);
  // Nur auf Victron-Geräten vorhanden, in DVhub reine Zusatzanzeige.
  const ohne = ['activeSocLimitPct', 'acInputLimitA'];
  for (const [k, t] of Object.entries(READ_TOPICS)) if (!ohne.includes(k)) assert.ok(t.replace(N, '') in a.n, `${k}: ${t}`);
  for (const [k, t] of Object.entries(WRITE_TOPICS)) {
    const wert = { feedExcessDcPv: 0, dontFeedExcessAcPv: 1 }[k] ?? 30;
    a.dvhub = null;
    a.ein({ topic: t, payload: JSON.stringify({ value: wert }) });
    a.sek(10);
    assert.equal(a.n[t.replace('W/dvhub/', '')], wert, k);
  }
});

test('Nur Anzeige: Werte und Vorzeichen stimmen, es wird nie etwas geschrieben', () => {
  const a = new Anlage({ pv: 3000, last: 1200, rauschen: true }, { STEUERN: false }).steuere(-3000);
  a.sperre(true);
  a.sek(60);
  nah(a.n['system/0/Dc/Battery/Power'], 1800, 20, 'Laden positiv');
  assert.equal(a.n['system/0/Dc/Pv/Power'], 3000);
  assert.equal(a.n['system/0/Dc/Battery/Soc'], 50);
  assert.equal(['L1', 'L2', 'L3'].reduce((s, l) => s + a.n[`system/0/Ac/Consumption/${l}/Power`], 0), 1200);
  assert.equal(a.n[`${SET}CGwacs/AcPowerSetPoint`], null, 'nicht umgesetzt heißt: keine Rückmeldung');
  assert.equal(a.n[`${SET}CGwacs/PreventFeedback`], null);
  assert.equal(a.schrieb.length, 0);
  assert.match(a.status.text, /Nur Anzeige/);
  assert.match(a.status.text, /EINSPEISESPERRE NICHT AKTIV/);
  // Netzbezug positiv: Akku leer, keine PV
  const b = new Anlage({ soc: 0, last: 900 }, { STEUERN: false }).sek(20);
  nah(['L1', 'L2', 'L3'].reduce((s, l) => s + b.n[`system/0/Ac/Grid/${l}/Power`], 0), 900, 5, 'Bezug positiv');
});

test('Lebenszeichen liefert alle Werte, eine Nachforderung genau einen', () => {
  const a = new Anlage({}).steuere(0).sek(30);
  assert.ok(a.ein({ topic: 'R/dvhub/keepalive', payload: '' })[1].length >= 18);
  const eins = a.ein({ topic: 'R/dvhub/system/0/Dc/Battery/Soc', payload: '' })[1];
  assert.deepEqual(eins.map((m) => m.topic), [`${N}system/0/Dc/Battery/Soc`]);
});

test('Einschalten: 1100=0 → Vorgaben → 1101 → 1100=1, danach wird erst bei zählendem Watchdog geregelt', () => {
  const a = new Anlage({}).steuere(-2000);
  a.sek(40);
  const erste = a.schrieb.findIndex((x) => x.a === 1100 && x.v === 1);
  const start = a.schrieb.slice(0, erste + 1);
  assert.deepEqual([start[0].a, start[0].v], [1100, 0]);
  assert.deepEqual(start.slice(-2).map((x) => [x.a, x.v]), [[1101, 30], [1100, 1]]);
  assert.equal(start.find((x) => x.a === 1109).v, 0, 'bis zur Prüfung neutral');
  const herz = a.schrieb.slice(erste + 1).find((x) => x.a === 1101);
  assert.ok(herz.n > a.schrieb[erste].n);
  assert.match(a.status.text, /^Steuert: Sollwert -2000 W/);
});

test('Geschrieben wird nur in 1100–1115, nie 1107/1108 und nie eine gespeicherte Einstellung', () => {
  const a = new Anlage({ pv: 5000 }).steuere(-3000).sek(60);
  a.sperre(true); a.sek(60); a.steuere(4000).sek(60); a.sperre(false); a.steuere(null).sek(150);
  assert.ok(a.schrieb.length > 50);
  const erlaubt = new Set([1100, 1101, 1104, 1105, 1106, 1109, 1110, 1111, 1115]);
  assert.deepEqual([...new Set(a.schrieb.map((x) => x.a))].filter((x) => !erlaubt.has(x)), []);
  assert.ok(a.schrieb.every((x) => x.a !== 1101 || x.v === 30), 'Watchdog nie aus (65535)');
  assert.ok(a.schrieb.every((x) => x.a !== 1115 || x.v === 999));
});

test('Regelt auf den Sollwert, auch bei Last- und PV-Sprüngen und trägen Messwerten', () => {
  for (const verzug of [0, 1, 2, 3, 4]) {
    const a = new Anlage({ last: 800, pv: 1200, verzug, soc: 60 }).steuere(-2000).sek(70);
    nah(a.sim.netz, -2000, 80, `einspeisen, Verzug ${verzug}`);
    nah(a.sim.akku, 1600, 80, 'Beispiel aus der Anleitung');
    a.sim.last = 3800; a.sek(60); nah(a.sim.netz, -2000, 80, `Lastsprung, Verzug ${verzug}`);
    a.steuere(0).sek(60); nah(a.sim.netz, 0, 80, `null, Verzug ${verzug}`);
    a.sim.pv = 7000; a.sek(60); nah(a.sim.netz, 0, 80, `PV-Sprung, Verzug ${verzug}`);
    a.sim.pv = 0; a.sim.last = 500; a.steuere(5000).sek(70); nah(a.sim.netz, 5000, 80, `Netzladen, Verzug ${verzug}`);
    nah(a.sim.akku, -4500, 100, 'Laden');
    // Schwingt nicht: über eine Minute ruhig
    let min = Infinity; let max = -Infinity;
    a.sek(60, (x) => { min = Math.min(min, x.sim.netz); max = Math.max(max, x.sim.netz); });
    assert.ok(max - min < 150, `schwingt bei Verzug ${verzug}: ${Math.round(max - min)} W`);
  }
});

test('Schießt bei Sollwert- und Lastsprüngen nicht über, auch mit bis zu 4 s alten Messwerten', () => {
  for (const verzug of [0, 1, 2, 3, 4]) {
    for (const [von, nach] of [[0, -3000], [-3000, 0], [0, 5000], [4000, -4000]]) {
      const a = new Anlage({ last: 800, pv: 1200, soc: 60, verzug }).steuere(von).sek(90);
      const weg = Math.sign(nach - von);
      let ueber = 0;
      a.steuere(nach).sek(60, (x) => { ueber = Math.max(ueber, (x.sim.netz - nach) * weg); });
      assert.ok(ueber <= 200, `${von} → ${nach} W, Verzug ${verzug}: ${Math.round(ueber)} W drüber`);
      nah(a.sim.netz, nach, 80, `${von} → ${nach} W, Verzug ${verzug}`);
    }
    const b = new Anlage({ last: 800, soc: 60, verzug }).steuere(0).sek(90);
    let tief = 0;
    b.sim.last = 3800; b.sek(60, (x) => { tief = Math.min(tief, x.sim.netz); });
    assert.ok(tief >= -200, `Lastsprung, Verzug ${verzug}: ${Math.round(tief)} W`);
  }
});

test('Netz- und Akkuwert verschieden alt, Wandlungsverluste und Messfehler: Regelung bleibt ruhig und genau', () => {
  const lagen = [{ zusatzNetz: 2 }, { verzug: 0, zusatzNetz: 4 }, { zusatzAkku: 2 }, { verzug: 0, zusatzAkku: 4 }, { verzug: 2, wirkung: 0.9, versatzAkku: 150 }];
  for (const lage of lagen) {
    const a = new Anlage({ last: 800, pv: 1200, soc: 60, ...lage }).steuere(0).sek(90);
    let tief = 0;
    a.steuere(-3000).sek(90, (x) => { tief = Math.min(tief, x.sim.netz); });
    assert.ok(tief >= -3250, `Sprung ${JSON.stringify(lage)}: ${Math.round(tief)} W`);
    nah(a.sim.netz, -3000, 60, JSON.stringify(lage));
    a.sim.last = 3800; tief = 0;
    a.sek(90, (x) => { tief = Math.min(tief, x.sim.netz); });
    assert.ok(tief >= -3350, `Last ${JSON.stringify(lage)}: ${Math.round(tief)} W`);
    nah(a.sim.netz, -3000, 60, `Last ${JSON.stringify(lage)}`);
  }
});

test('Ständig wechselnder Sollwert: Der Regler gleicht Laständerungen trotzdem aus', () => {
  const a = new Anlage({ last: 800, soc: 60, verzug: 2 }).steuere(0).sek(90);
  const wechsle = (x) => { if (x.s % 5 === 0) x.dvhub = x.dvhub === 0 ? -300 : 0; };
  a.sek(60, wechsle);
  a.sim.last = 3000; a.sek(30, wechsle);
  let summe = 0;
  a.sek(60, (x) => { wechsle(x); summe += x.sim.netz; });
  nah(summe / 60, -150, 100, 'Mittel');
});

test('Grenzen: eigene Deckel, Entladesperre, Ladestrom und Einspeisegrenze', () => {
  const a = new Anlage({ last: 500, soc: 60 }, { MAX_ENTLADEN_W: '3000', MAX_LADEN_W: '2500', MAX_EINSPEISUNG_W: '2000' }).steuere(-9000);
  a.sek(60, (x) => assert.ok(x.sim.akku <= 3010));
  nah(a.sim.netz, -2000, 80, 'Einspeisegrenze');
  a.steuere(9000).sek(60, (x) => assert.ok(x.sim.akku >= -2510));
  nah(a.sim.akku, -2500, 40, 'Ladedeckel');
  a.schreibe('SystemSetup/MaxChargeCurrent', 20); a.sek(30); nah(a.sim.akku, -1050, 40, '20 A × 52,5 V');
  a.schreibe('SystemSetup/MaxChargeCurrent', -1);
  a.steuere(0).sek(40); nah(a.sim.akku, 500, 60, 'deckt das Haus');
  a.schreibe('CGwacs/MaxDischargePower', 0); a.sek(12); nah(a.sim.akku, 0, 5, 'Entladen gesperrt');
  a.sek(60, (x) => assert.ok(x.sim.akku <= 5));
  a.schreibe('CGwacs/MaxDischargePower', 300); a.sek(30); nah(a.sim.akku, 300, 15, 'Entladedeckel');
});

test('Untergrenze: die höhere zählt, der Deye bekommt sie zusätzlich, erst 2 % darüber geht es weiter', () => {
  const a = new Anlage({ last: 2000, soc: 30.9, kwh: 5 }, { MIN_SOC: '20' }).steuere(0);
  a.schreibe('CGwacs/BatteryLife/MinimumSocLimit', 29);
  assert.equal(a.n[`${SET}CGwacs/BatteryLife/MinimumSocLimit`] ?? null, null, 'vor der Steuerung keine Rückmeldung');
  a.sek(40);
  assert.equal(a.reg(1110), 290); assert.equal(a.reg(1105), 5);
  assert.equal(a.n[`${SET}CGwacs/BatteryLife/MinimumSocLimit`], 29);
  a.sek(400);
  assert.ok(a.sim.soc > 28.5, `nie darunter: ${a.sim.soc}`);
  nah(a.sim.akku, 0, 5, 'steht');
  a.sim.soc = 30.5; a.sek(20); nah(a.sim.akku, 0, 5, 'bleibt stehen (Abstand)');
  a.sim.soc = 31.5; a.sek(30); assert.ok(a.sim.akku > 1500);
  a.schreibe('CGwacs/BatteryLife/MinimumSocLimit', 5); a.sek(10);
  assert.equal(a.n[`${SET}CGwacs/BatteryLife/MinimumSocLimit`], 20, 'nie unter die eigene Grenze');
});

test('DVhub weg oder im Not-Halt: nach 90 s regelt der Deye selbst, danach wird nicht mehr geschrieben', () => {
  const a = new Anlage({ last: 600 }).steuere(-4000).sek(60);
  assert.equal(a.sim.fernAn, true);
  // Not-Halt: Das Lebenszeichen läuft weiter, nur der Sollwert bleibt aus.
  a.dvhub = null;
  for (let i = 0; i < 4; i++) { a.ein({ topic: 'R/dvhub/keepalive', payload: '' }); a.sek(24); }
  assert.equal(a.sim.fernAn, false);
  nah(a.sim.netz, 0, 30, 'Eigenverbrauch');
  assert.equal(a.n[`${SET}CGwacs/AcPowerSetPoint`], null);
  const bisher = a.schrieb.length;
  a.sek(300);
  assert.equal(a.schrieb.length, bisher);
  a.steuere(-1000).sek(60); nah(a.sim.netz, -1000, 80, 'kommt von selbst zurück');
});

test('Node-RED fällt aus: Der Watchdog im Deye beendet die Steuerung nach 30 s', () => {
  const a = new Anlage({ last: 600 }).steuere(-4000).sek(60);
  a.aus = true; a.dvhub = null;
  a.sek(27); assert.equal(a.sim.fernAn, true);
  a.sek(5); assert.equal(a.sim.fernAn, false);
  // Neustart während der Fernsteuerung: erst auslaufen lassen, dann neu beginnen
  const b = new Anlage({ last: 600 }).steuere(-1000).sek(60);
  b.start(); b.sek(90);
  assert.match(b.status.text, /^Steuert/);
  nah(b.sim.netz, -1000, 80, 'nach Neustart');
});

test('Rechner schläft oder Node-RED hängt: Danach gilt kein alter Befehl mehr', () => {
  for (const pause of [95, 600]) {
    const a = new Anlage({ last: 600, soc: 60 }).steuere(-4000).sek(60);
    nah(a.sim.netz, -4000, 80, 'vorher');
    a.dvhub = null;
    for (let i = 0; i < pause; i++) { a.sim.schritt(); a.uhr += 1000; }
    assert.equal(a.sim.fernAn, false, 'der Watchdog im Deye hat beendet');
    const bisher = a.schrieb.length;
    a.sek(120, (x) => assert.equal(x.sim.fernAn, false, `wieder an nach ${pause} s Pause`));
    assert.ok(a.schrieb.slice(bisher).every((x) => x.a === 1100 && x.v === 0));
    a.steuere(-1000).sek(60); nah(a.sim.netz, -1000, 80, 'mit neuem Befehl geht es weiter');
  }
  // Eine aktive Sperre gilt nach der Pause weiter.
  const b = new Anlage({ soc: 100, pv: 8000, last: 700 }).steuere(-40);
  b.sperre(true); b.sek(60); b.dvhub = null;
  for (let i = 0; i < 600; i++) { b.sim.schritt(); b.uhr += 1000; }
  b.sek(60); nah(b.sim.netz, 0, 60, 'Sperre');
});

test('Nach dem Schlafen kommt zuerst eine alte Antwort: Der abgelaufene Auftrag wird nicht fortgesetzt', () => {
  // Bei jedem Schreibbefehl des Einschaltens und des Regelns einmal einschlafen, bevor die Antwort ankommt
  for (let stelle = 1; stelle <= 10; stelle++) {
    const a = new Anlage({ last: 600, soc: 60 }).steuere(-3000);
    const rahmen = a.sim.rahmen;
    let n = 0; let alt = null;
    a.sim.rahmen = function (b) {
      const r = rahmen.call(this, b);
      if (b[7] === 16) { n += 1; if (n === stelle) { alt = r; a.antworten = false; } }
      return r;
    };
    for (let i = 0; !alt && i < 300; i++) a.sek(1);
    assert.ok(alt, `Schreibbefehl ${stelle} kam nie`);
    a.sim.rahmen = rahmen; a.dvhub = null;
    for (let i = 0; i < 600; i++) { a.sim.schritt(); a.uhr += 1000; }
    a.antworten = true;
    const bisher = a.schrieb.length;
    a.ein({ topic: 'tcp', payload: alt });
    assert.equal(a.schrieb.length, bisher, `Schreibbefehl ${stelle}: danach wurde noch geschrieben`);
    a.sek(60);
    assert.equal(a.sim.fernAn, false, `Schreibbefehl ${stelle}`);
  }
});

test('Überlastetes Node-RED: Auch mit langsamem Takt laufen alte Befehle rechtzeitig ab', () => {
  for (const jede of [2, 3, 4, 5]) {
    const a = new Anlage({ last: 600, soc: 60 }).steuere(-2000);
    a.tickJede = jede;
    a.sek(120); nah(a.sim.netz, -2000, 100, `regelt, Takt alle ${jede} s`);
    a.dvhub = null; a.sek(110);
    assert.equal(a.sim.fernAn, false, `Takt alle ${jede} s: noch an`);
  }
});

test('Verstellte Systemuhr: Alte Befehle werden dadurch nicht wieder gültig', () => {
  for (const sprung of [-3600e3, 3600e3]) {
    const a = new Anlage({ last: 600, soc: 60 }).steuere(-2000).sek(60);
    a.uhr += sprung;
    a.sek(60); nah(a.sim.netz, -2000, 80, 'regelt weiter');
    a.dvhub = null; a.uhr += sprung; a.sek(100);
    assert.equal(a.sim.fernAn, false, `Uhr um ${sprung / 1000} s verstellt`);
  }
  // Steht die Uhr nach einem Neustart noch falsch (alt), wird ein neuer Befehl trotzdem gemerkt.
  const b = new Anlage({}).sek(5);
  b.sperre(true); b.uhr -= 1e10; b.sek(1); b.sperre(false); b.sek(5);
  assert.equal(JSON.parse(b.speicher.datei).d.sperreAc, 0);
});

test('Deye antwortet nicht: kein Auffrischen, kein verspäteter Befehl, Werte werden „unbekannt“', () => {
  const a = new Anlage({ last: 600 }).steuere(-3000).sek(60);
  a.antworten = false;
  const vorher = a.schrieb.length;
  a.sek(40);
  assert.equal(a.schrieb.length, vorher, 'ohne frische Messwerte kein Schreiben');
  assert.ok(a.resets >= 3, 'Verbindung samt Warteschlange verworfen');
  assert.equal(a.sim.fernAn, false);
  assert.equal(a.n['system/0/Dc/Battery/Soc'], null);
  assert.equal(a.n['system/0/Ac/Grid/L1/Power'], null);
  assert.match(a.status.text, /antwortet nicht/);
  // Eine alte Antwort, die jetzt erst kommt, zählt nicht.
  const alt = a.alt; a.antworten = true;
  a.ein({ topic: 'tcp', payload: alt });
  a.sek(90); assert.match(a.status.text, /^Steuert/);
});

test('Eine alte Antwort zählt auch dann nicht, wenn gerade dieselbe Frage offen ist', () => {
  const a = new Anlage({}, { STEUERN: false });
  a.antworten = false;
  a.sek(4); const alt = Buffer.from(a.alt);
  const bisher = a.tcp;
  for (let i = 0; a.tcp === bisher && i < 60; i++) a.sek(1);
  assert.equal(a.tcp, bisher + 1);
  assert.notEqual(alt.readUInt16BE(0), a.alt.readUInt16BE(0));
  assert.deepEqual(alt.subarray(7), a.alt.subarray(7), 'gleiche Frage, gleicher Inhalt');
  a.ein({ topic: 'tcp', payload: alt });
  assert.equal(a.tcp, bisher + 1, 'alte Antwort: es geht nicht weiter');
  a.ein({ topic: 'tcp', payload: a.alt });
  assert.equal(a.tcp, bisher + 2, 'richtige Antwort: nächste Frage');
});

test('Akku schafft die Vorgabe nicht: Der Regler zieht sich nicht auf', () => {
  const a = new Anlage({ last: 8000, bmsEntladen: 2000 }).steuere(0).sek(180);
  nah(a.sim.akku, 2000, 10, 'mehr gibt das BMS nicht her');
  assert.ok(a.reg(1109) <= 250, `Vorgabe bleibt nahe am Istwert: ${a.reg(1109)} (250 = 3000 W)`);
  const vorher = a.sim.energieAus;
  a.sim.last = 500; a.sek(60);
  nah(a.sim.netz, 0, 60, 'eingeregelt');
  assert.ok(a.sim.energieAus - vorher < 10, `${(a.sim.energieAus - vorher).toFixed(1)} Wh aus dem Akku eingespeist`);
});

test('Verbindung abgelehnt, Antwort in Einzelbytes, Müll statt Modbus', () => {
  const a = new Anlage({}).steuere(0);
  a.netzAn = false; a.sek(30); assert.match(a.status.text, /Keine Verbindung/);
  a.netzAn = true; a.stueckeln = true; a.sek(60); assert.match(a.status.text, /^Steuert/);
  a.stueckeln = false; a.antworten = false;
  const resets = a.resets;
  for (let i = 0; i < 8 && a.resets === resets; i++) { a.sek(1); a.ein({ topic: 'tcp', payload: Buffer.from('HTTP/1.1 400 Bad Request\r\n') }); }
  assert.ok(a.resets > resets);
});

test('Watchdog zählt nicht: keine Steuerung, Fernsteuerung wieder aus, neuer Versuch erst nach 10 Minuten', () => {
  const a = new Anlage({ wacheGeht: false }).steuere(-5000);
  a.sek(60);
  assert.equal(a.sim.fernAn, false);
  assert.ok(a.schrieb.every((x) => x.a !== 1109 || x.v === 0), 'nie eine echte Leistung vorgegeben');
  assert.equal(a.schrieb.filter((x) => x.a === 1101).length, 1, 'während der Prüfung wird nicht aufgefrischt');
  assert.match(a.status.text, /Watchdog/);
  assert.ok(a.meldungen.some((m) => /Watchdog/.test(m)));
  assert.equal(a.n[`${SET}CGwacs/AcPowerSetPoint`], null);
  const bisher = a.schrieb.length;
  a.sek(400); assert.equal(a.schrieb.length, bisher);
  a.sim.wacheGeht = true; a.sek(300); assert.match(a.status.text, /^Steuert/);
});

test('Watchdog bleibt später stehen: Steuerung aus', () => {
  const a = new Anlage({}).steuere(-1000).sek(60);
  a.sim.wacheZaehlt = false; a.sim.wacheGeht = false;
  a.sek(60);
  assert.equal(a.sim.fernAn, false);
  assert.match(a.status.text, /stehen geblieben/);
});

test('Akku läuft entgegen der Vorgabe: Steuerung sofort und dauerhaft aus', () => {
  const a = new Anlage({ gedreht: true, last: 600 }).steuere(-4000);
  let dauer = 0;
  a.sek(120, (x) => { if (x.sim.fernAn && Math.abs(x.sim.akku) > 500) dauer += 1; });
  assert.equal(a.sim.fernAn, false);
  assert.match(a.status.text, /entgegen der Vorgabe/);
  assert.ok(dauer <= 30, `${dauer} s`);
  const bisher = a.schrieb.length;
  a.sek(1300); assert.equal(a.schrieb.length, bisher);
  // Bei jeder Verzögerung und in beide Richtungen, ohne dass die Vorgabe dabei das Vorzeichen wechselt
  for (const verzug of [0, 1, 2, 3, 4]) {
    for (const soll of [-4000, -1800, 6000]) {
      const b = new Anlage({ gedreht: true, last: 600, verzug, soc: 60 }).steuere(soll);
      let sek = 0; const zeichen = new Set();
      b.sek(150, (x) => {
        const v = x.reg(1109) > 32767 ? x.reg(1109) - 65536 : x.reg(1109);
        if (x.sim.fernAn && x.reg(1104) === 1 && Math.abs(v) > 60) { sek += 1; zeichen.add(Math.sign(v)); }
      });
      assert.match(b.status.text, /entgegen der Vorgabe/, `Verzug ${verzug}, ${soll} W`);
      assert.equal(zeichen.size, 1, `Verzug ${verzug}, ${soll} W: Vorzeichen wechselt`);
      assert.ok(sek <= 30, `Verzug ${verzug}, ${soll} W: ${sek} s`);
    }
  }
});

test('Stromausfall beim Netzladen: Steuerung aus, danach kommt sie von selbst zurück', () => {
  const a = new Anlage({ last: 2500, soc: 60 }).steuere(6000).sek(90);
  assert.ok(a.sim.akku < -3000);
  // Inselbetrieb: Der Akku versorgt das Haus, das Netz steht auf 0, die Fernsteuerung wirkt nicht.
  const schritt = a.sim.schritt;
  a.sim.schritt = function () {
    schritt.call(this);
    this.akku = this.last;
    for (const r of [616, 617, 618, 622, 623, 624]) this.r.set(r, 0);
    this.r.set(590, this.last);
  };
  a.sek(120);
  assert.doesNotMatch(a.status.text, /entgegen/);
  assert.equal(a.sim.fernAn, false);
  a.sim.schritt = schritt; a.sek(120);
  assert.match(a.status.text, /^Steuert/);
  nah(a.sim.netz, 6000, 80, 'lädt wieder');
});

test('Nicht steuerbar: HP3 (nur Anzeige, 10-W-Werte), LP1, alte Firmware, ohne Netzmessung', () => {
  const hp3 = new Anlage({ typ: 0x0601, pv: 8000, last: 3000, nenn: 20000 }).steuere(-1000).sek(60);
  nah(hp3.n['system/0/Dc/Battery/Power'], 5000, 30, 'HP3 in 10 W');
  assert.equal(hp3.n['system/0/Dc/Pv/Power'], 8000);
  const lp1 = new Anlage({ typ: 0x0300 }).steuere(-1000).sek(60);
  assert.equal(lp1.n['system/0/Dc/Battery/Soc'], null);
  assert.match(lp1.status.text, /LP1/);
  const alt = new Anlage({ fern: false, soc: 50.9 }).steuere(-1000).sek(60);
  assert.equal(alt.n['system/0/Dc/Battery/Soc'], 50);
  assert.match(alt.status.text, /Firmware/);
  const alt2 = new Anlage({}); alt2.sim.r.set(1100, 0x0500); alt2.steuere(-1000).sek(60);
  assert.match(alt2.status.text, /Firmware/);
  const ohne = new Anlage({ ct: false, soc: 80.9 }).steuere(-1000).sek(60);
  assert.equal(ohne.n['system/0/Ac/Grid/L1/Power'], null, 'ohne CT kein erfundenes 0 W');
  assert.equal(ohne.n['system/0/Dc/Battery/Soc'], 80);
  assert.match(ohne.status.text, /Netzmessung/);
  for (const x of [hp3, lp1, alt, alt2, ohne]) assert.equal(x.schrieb.length, 0);
});

test('Ruhige Werte sind kein Ausfall: Ein gleichbleibender Netzwert stört die Steuerung nicht', () => {
  for (const soll of [-2000, 1500, -40]) {
    // Ein Lastwechsel zum Start: Genau 0/0/0 von Anfang an gilt absichtlich als fehlender CT.
    const a = new Anlage({ last: 800, soc: 60, kwh: 1000, rauschen: false }).steuere(soll).sek(5);
    a.sim.last = 1500; a.sek(70);
    nah(a.sim.netz, soll, 60, 'geregelt');
    a.sek(600, (x) => assert.ok(x.sim.fernAn && x.n['system/0/Ac/Grid/L1/Power'] !== null, `${soll} W, Sekunde ${x.s}`));
  }
});

test('Einspeisesperre genau auf 0 W: Das ist Erfolg und kein toter CT', () => {
  const faelle = [
    ['Akku voll', { soc: 100, pv: 8000, last: 700 }, -1, -40],
    ['Entladen gesperrt, Akku nimmt alles auf', { soc: 40, pv: 4000, last: 700, kwh: 1000 }, 0, 0],
    ['Last wandert langsam, der Deye gleicht genau aus', { soc: 60, pv: 1000, last: 700, kwh: 1000, totband: 30 }, -1, 0],
    ['Entladen gesperrt, kleine Netzwerte werden als 0 gemeldet', { soc: 40, pv: 4000, last: 700, kwh: 1000, totband: 60 }, 0, 0],
  ];
  for (const [name, sim, deckel, soll] of faelle) {
    const a = new Anlage({ rauschen: false, ...sim }).steuere(soll).sek(5);
    a.sim.last = 1500; a.sek(5); a.sim.last = sim.last;
    a.schreibe('CGwacs/MaxDischargePower', deckel);
    a.sperre(true); a.sek(60);
    const vorher = a.sim.energieAus;
    a.sek(900, (x) => {
      if (name.startsWith('Last')) x.sim.last += x.s % 800 < 400 ? 5 : -5;
      assert.ok(x.sim.fernAn, `${name}: Fernsteuerung aus bei ${x.s} s (${x.status.text})`);
    });
    assert.ok(a.sim.energieAus - vorher < 10, `${name}: ${(a.sim.energieAus - vorher).toFixed(1)} Wh`);
  }
});

test('Sperre im Modus Akku: Auch lange genau 0 W heben sie nicht auf', () => {
  const a = new Anlage({ rauschen: false, soc: 40, pv: 0, last: 700, kwh: 1000, totband: 80 }).steuere(0).sek(5);
  a.sim.last = 1500; a.sek(5); a.sim.last = 700; // Netzmessung zeigt, dass sie lebt
  a.schreibe('CGwacs/MaxDischargePower', 0);
  a.sperre(true); a.sek(60);
  for (let i = 0; i < 400; i++) { a.sim.pv += 5; a.sek(1); }
  assert.equal(a.reg(1104), 1, 'Modus Akku');
  let nullen = 0;
  a.sek(600, (x) => {
    if (x.n['system/0/Ac/Grid/L1/Power'] === 0) nullen += 1;
    assert.ok(x.sim.fernAn, `aus bei ${x.s} s: ${x.status.text}`);
  });
  assert.ok(nullen > 550, `der Netzwert stand auf 0 (${nullen} s)`);
});

test('Sperre, Entladesperre und langsam steigende PV bei genau 0 W: bleibt an, auch wenn die PV wieder wegfällt', () => {
  for (const [rampe, totband, soll] of [[2, 80, -40], [1, 40, -40], [4, 80, 0], [2, 150, -40], [2, 150, 90]]) {
    const a = new Anlage({ rauschen: false, soc: 60, pv: 0, last: 700, kwh: 1000, totband }).steuere(soll).sek(5);
    a.sim.last = 1500; a.sek(5); a.sim.last = 700;
    a.schreibe('CGwacs/MaxDischargePower', 0);
    a.sperre(true); a.sek(60);
    for (let i = 0; i < 1200; i++) { a.sim.pv += rampe; a.sek(1, (x) => assert.ok(x.sim.fernAn, `${rampe} W/s, ${totband} W: aus bei ${x.s} s: ${x.status.text}`)); }
    a.sim.pv = 0; a.sek(30);
    a.sek(300, (x) => assert.ok(x.sim.fernAn && x.sim.akku <= 20, `${rampe} W/s: entlädt ${Math.round(x.sim.akku)} W`));
  }
});

test('Dasselbe mit langsam sinkendem Verbrauch statt steigender PV', () => {
  for (const [rampe, totband] of [[2, 80], [1, 40], [4, 80], [2, 150], [3, 150]]) {
    const a = new Anlage({ rauschen: false, soc: 60, pv: 0, last: 4000, kwh: 1000, totband }).steuere(0).sek(5);
    a.sim.last = 4800; a.sek(5); a.sim.last = 4000;
    a.schreibe('CGwacs/MaxDischargePower', 0);
    a.sperre(true); a.sek(60);
    for (let i = 0; i < 380; i++) { a.sim.pv += 10; a.sek(1); } // langsam auf 3800 W, ohne dass der Schutz anspringt
    assert.equal(a.reg(1104), 1, 'Modus Akku');
    for (let i = 0; i < 900; i++) { a.sim.last -= rampe; a.sek(1, (x) => assert.ok(x.sim.fernAn, `${rampe} W/s, ${totband} W: aus bei ${x.s} s: ${x.status.text}`)); }
  }
});

test('Regelt der Deye selbst, sind lange Nullen und ein arbeitender Akku normal', () => {
  const a = new Anlage({ rauschen: false, soc: 60, pv: 0, last: 700, kwh: 1000, totband: 80 }).sek(5);
  a.sim.last = 1500; a.sek(10);
  for (let i = 0; i < 600; i++) { a.sim.last += 3; a.sek(1); }
  assert.equal(a.n['system/0/Ac/Grid/L1/Power'], 0);
  a.steuere(-1500).sek(40);
  assert.match(a.status.text, /^Steuert/, 'die Steuerung startet sofort, wenn DVhub etwas vorgibt');
  // Genauso, wenn der Deye dauerhaft einen kleinen Bezug hält
  const b = new Anlage({ rauschen: false, soc: 60, pv: 0, last: 700, kwh: 1000, nativ: 21, verzug: 0 });
  for (let i = 0; i < 300; i++) { if (i % 60 === 0) b.sim.akku = b.sim.last - 21; b.sim.last += 10; b.sim.akku += 10; b.sek(1); }
  assert.notEqual(b.n['system/0/Ac/Grid/L1/Power'], null);
  b.steuere(-1500).sek(40);
  assert.match(b.status.text, /^Steuert/);
});

test('Tote Netzmessung bei kleinem Sollwert: wird erkannt, neuer Versuch nach 10 Minuten', () => {
  const a = new Anlage({ last: 700, soc: 60, kwh: 1000 }).steuere(-40).sek(60);
  a.sim.ct = false;
  let hoechst = 0;
  a.sek(240, (x) => { hoechst = Math.max(hoechst, x.sim.akku); });
  assert.equal(a.sim.fernAn, false);
  assert.ok(hoechst < 1300, `Akku lief bis ${Math.round(hoechst)} W`);
  assert.match(a.status.text, /Netzmessung/);
  let an = 0;
  a.sek(1800, (x) => { if (x.sim.fernAn) an += 1; hoechst = Math.max(hoechst, x.sim.akku); });
  assert.ok(an > 0 && an < 1000, `${an} s an`);
  assert.ok(hoechst < 1700, `Akku lief bis ${Math.round(hoechst)} W`);
  a.sim.ct = true; a.sek(60);
  assert.match(a.status.text, /^Steuert/);
  // Genau 0 W als Ziel und alles ruhig: nach 5 Minuten lieber den Deye selbst regeln lassen
  const b = new Anlage({ last: 700, soc: 60, kwh: 1000 }).steuere(0).sek(60);
  b.sim.ct = false; b.sek(420);
  assert.equal(b.sim.fernAn, false);
});

test('Verbindung weg bei aktiver Sperre: Die Warnung erscheint', () => {
  const a = new Anlage({ soc: 100, pv: 8000, last: 700 }).steuere(-40);
  a.sperre(true); a.sek(60);
  assert.doesNotMatch(a.status.text, /NICHT AKTIV/);
  a.netzAn = false; a.sek(60);
  assert.ok(a.sim.netz < -7000);
  assert.match(a.status.text, /^EINSPEISESPERRE NICHT AKTIV/);
  assert.match(a.status.text, /Keine Verbindung/);
  assert.equal(a.status.fill, 'red');
});

test('Entladesperre am Abend, Sonne am Morgen: Der Trimm hat sich nicht aufgezogen', () => {
  const a = new Anlage({ soc: 50, pv: 0, last: 300, kwh: 1000 }).steuere(0);
  a.schreibe('CGwacs/MaxDischargePower', 0);
  a.sek(600); // 300 W Bezug, der Akku darf nicht helfen
  nah(a.sim.netz, 300, 10, 'Bezug');
  a.sim.pv = 2300; a.sek(36); // Sprung ist ausgeregelt, ein aufgezogener Trimm wirkte noch minutenlang
  let aus = 0;
  a.sek(6, (x) => { aus = Math.min(aus, x.sim.netz); });
  assert.ok(aus > -80, `speist ${Math.round(-aus)} W ein, statt zu laden`);
});

test('Nur der Netzwert bleibt stehen: Der Akku darf nicht davonlaufen', () => {
  for (const [soll, rest] of [[0, 500], [-2000, 0], [3000, -100]]) {
    const a = new Anlage({ last: 600, soc: 60 }).steuere(0).sek(60);
    const schritt = a.sim.schritt;
    a.sim.schritt = function () { schritt.call(this); for (const r of [622, 623, 624]) this.r.set(r, r === 622 ? rest & 0xffff : 0); };
    a.steuere(soll);
    let viel = 0;
    a.sek(90, (x) => { if (x.sim.fernAn && Math.abs(x.sim.akku - 600) > 2500) viel += 1; });
    assert.equal(a.sim.fernAn, false, `${soll} W bei stehendem Netzwert ${rest} W`);
    assert.ok(viel <= 40, `${viel} s mit viel Leistung`);
    assert.equal(a.n['system/0/Ac/Grid/L1/Power'], null);
  }
});

test('Netzmessung fällt im Betrieb aus: Steuerung aus', () => {
  for (const art of ['null', 'eingefroren']) {
    const a = new Anlage({ last: 600 }).steuere(-2000).sek(60);
    if (art === 'null') a.sim.ct = false; else { a.sim.schritt = function () { if (this.fernAn && this.wacheZaehlt) this.r.set(1101, this.r.get(1101) - 1); this.n += 1; }; }
    a.sek(art === 'null' ? 45 : 110);
    assert.notEqual(a.sim.r.get(1100), 1, art);
  }
});

test('Andere Steuerung hält den Deye: nicht dazwischenfunken', () => {
  const a = new Anlage({});
  a.sim.r.set(1101, 65535); a.sim.r.set(1100, 1);
  a.steuere(-2000).sek(120);
  assert.equal(a.schrieb.length, 0);
  assert.match(a.status.text, /andere Steuerung/);
});

test('Deye verlässt die Fernsteuerung: neu starten, bei Dauerproblem aufgeben', () => {
  const a = new Anlage({ last: 600 }).steuere(-1000).sek(60);
  a.sim.r.set(1100, 0); a.sek(40);
  assert.match(a.status.text, /^Steuert/);
  for (let i = 0; i < 6; i++) { a.sim.r.set(1100, 0); a.sek(30); }
  assert.match(a.status.text, /immer wieder/);
});

test('Einspeisesperre: voller Akku und viel PV → keine Einspeisung, danach wieder frei', () => {
  const a = new Anlage({ soc: 100, pv: 8000, last: 700 }).steuere(-40).sek(60);
  assert.ok(a.sim.netz < -7000, 'ohne Sperre fließt der Überschuss ins Netz');
  a.sperre(true); a.sek(10);
  const vorher = a.sim.energieAus;
  a.sek(300);
  assert.ok(a.sim.energieAus - vorher < 5, `eingespeist trotz Sperre: ${(a.sim.energieAus - vorher).toFixed(1)} Wh`);
  assert.match(a.status.text, /Einspeisung gesperrt/);
  assert.equal(a.n[`${SET}CGwacs/PreventFeedback`], 1);
  // PV weg: Der Akku versorgt das Haus
  a.sim.pv = 0; a.sek(30); nah(a.sim.netz, 0, 60, 'Eigenverbrauch');
  a.sim.pv = 8000; a.sek(30);
  a.sperre(false); a.sek(40);
  assert.ok(a.sim.netz < -7000, 'wieder frei');
  assert.ok(a.sim.akku < 100);
});

test('Einspeisesperre mit Deckeln: Entladesperre, leerer Akku, Ladedeckel, Netzladen', () => {
  const faelle = [
    ['Entladen gesperrt, Akku voll', { soc: 100, pv: 6000 }, {}, -40, 0],
    ['Untergrenze erreicht', { soc: 9, pv: 6000 }, {}, -40, -1],
    ['Ladedeckel 2 kW', { soc: 50, pv: 9000 }, { MAX_LADEN_W: '2000' }, -40, -1],
    ['Netzladen gewünscht, Akku voll', { soc: 100, pv: 6000 }, {}, 4000, -1],
    ['großer Einspeise-Sollwert', { soc: 80, pv: 2000 }, {}, -8000, -1],
  ];
  for (const [name, sim, env, soll, deckel] of faelle) {
    const a = new Anlage({ last: 700, ...sim }, env).steuere(soll);
    a.schreibe('CGwacs/MaxDischargePower', deckel);
    a.sperre(true); a.sek(50);
    const vorher = a.sim.energieAus;
    a.sek(600);
    assert.ok(a.sim.energieAus - vorher < 10, `${name}: ${(a.sim.energieAus - vorher).toFixed(1)} Wh eingespeist`);
    // Abends: Entladeverbot und Untergrenze gelten auch während der Sperre
    if (deckel === 0 || sim.soc < 10) {
      a.sim.soc = Math.min(a.sim.soc, sim.soc); a.sim.pv = 0; a.sek(20);
      a.sek(600, (x) => assert.ok(x.sim.akku <= 20, `${name}: entlädt mit ${Math.round(x.sim.akku)} W`));
    }
  }
});

test('Sperre endet im Schutz: Der Akku speist dabei nie ins Netz ein', () => {
  const a = new Anlage({ soc: 100, pv: 6000, last: 700 }).steuere(4000);
  a.sperre(true); a.sek(90);
  assert.equal(a.reg(1104), 2, 'Schutz greift');
  a.steuere(-40); a.sim.pv = 1000;
  a.sperre(false);
  a.sek(120, (x) => assert.ok(x.sim.akku <= 900, `Akku entlädt ${Math.round(x.sim.akku)} W`));
});

test('Einspeisegrenze: PV-Überschuss wird gedeckelt, der Akku füllt die Grenze danach nicht auf', () => {
  const a = new Anlage({ soc: 100, pv: 11000, last: 700 }, { MAX_EINSPEISUNG_W: '6000' }).steuere(-40).sek(90);
  nah(a.sim.netz, -6000, 150, 'gedeckelt');
  a.sim.pv = 3000;
  a.sek(20); // höchstens kurz
  const vorher = a.sim.soc;
  a.sek(300);
  assert.ok(vorher - a.sim.soc < 1.5, 'kein Dauer-Entladen ins Netz');
});

test('DVhub fällt während der Sperre aus: Die Sperre bleibt, Zwangsvorgaben fallen weg', () => {
  const a = new Anlage({ soc: 100, pv: 8000, last: 700 }).steuere(3000);
  a.sperre(true); a.sek(60);
  a.dvhub = null; a.sek(120);
  const vorher = a.sim.energieAus;
  a.sek(1800);
  assert.ok(a.sim.energieAus - vorher < 10);
  assert.match(a.status.text, /Sperre bleibt/);
});

test('DVhub fällt während der Sperre aus: Entladesperre und Ladedeckel gelten weiter, auch nach einem Neustart', () => {
  const speicher = {};
  const a = new Anlage({ soc: 60, last: 4000 }, {}, speicher).steuere(-40);
  a.schreibe('CGwacs/MaxDischargePower', 0); a.schreibe('SystemSetup/MaxChargeCurrent', 20);
  a.sperre(true); a.sek(60);
  a.dvhub = null; a.sek(120);
  a.sek(300, (x) => assert.ok(x.sim.akku <= 20, `entlädt mit ${Math.round(x.sim.akku)} W`));
  assert.equal(a.n[`${SET}CGwacs/MaxDischargePower`], 0);
  a.sim.pv = 4800; a.sek(40);
  nah(a.sim.akku, -800, 60, 'lädt den Überschuss unter dem Ladedeckel (20 A, 1050 W)');
  a.sim.last = 1000; a.sek(30);
  const vorher = a.sim.energieAus;
  a.sim.pv = 500; a.sim.last = 2000; a.sek(60);
  assert.equal(a.reg(1104), 1, 'wieder Modus Akku');
  // PV steigt langsam: Sonst greift der Schutz vor Einspeisung, bevor der Ladedeckel erreicht ist.
  a.sim.last = 600; a.sim.pv = 600; a.sek(60);
  a.sek(180, (x) => {
    x.sim.pv += 8;
    const p = x.reg(1109) > 32767 ? x.reg(1109) - 65536 : x.reg(1109);
    if (x.reg(1104) === 1) assert.ok(p >= -88, `Ladedeckel gilt ohne DVhub weiter: ${p} (−88 = 1050 W)`);
  });
  assert.ok(a.sim.energieAus - vorher < 20, 'mehr Überschuss als der Ladedeckel: trotzdem keine Einspeisung');
  const b = new Anlage({ soc: 60, last: 4000 }, {}, speicher); b.sek(90);
  b.sek(120, (x) => assert.ok(x.sim.akku <= 20));
});

test('Watchdog-Prüfung: Der Akku ruht dabei immer, auch bei aktiver Sperre', () => {
  const a = new Anlage({ soc: 9, last: 4000, bmsEntladen: 10000, wacheGeht: false }).steuere(-40);
  a.schreibe('CGwacs/MaxDischargePower', 0); a.sperre(true);
  let an = 0;
  a.sek(60, (x) => { an = x.sim.fernAn ? an + 1 : 0; if (an > 6) assert.ok(Math.abs(x.sim.akku) < 20, `${Math.round(x.sim.akku)} W während der Prüfung`); });
  assert.ok(a.schrieb.some((x) => x.a === 1100 && x.v === 1), 'die Prüfung lief');
  assert.ok(a.schrieb.every((x) => x.a !== 1104 || x.v === 1), 'immer Modus Akku');
});

test('Bestätigt wird erst, was beim Deye angekommen ist', () => {
  const a = new Anlage({ last: 2000, soc: 60 }).steuere(0).sek(60);
  const pfad = `${SET}CGwacs/MaxDischargePower`;
  assert.equal(a.n[pfad], -1);
  a.antworten = false; a.sek(1);
  a.schreibe('CGwacs/MaxDischargePower', 0);
  a.schreibe('CGwacs/AcPowerSetPoint', -1500);
  assert.equal(a.n[pfad], -1, 'noch nicht umgesetzt');
  assert.equal(a.n[`${SET}CGwacs/AcPowerSetPoint`], 0);
  a.ein({ topic: 'R/dvhub/keepalive', payload: '' });
  assert.equal(a.n[pfad], -1);
  a.dvhub = null; a.sek(20);
  assert.equal(a.n[pfad], null, 'unbekannt, sobald keine frischen Werte mehr da sind');
  a.antworten = true; a.steuere(0).sek(90);
  assert.equal(a.n[pfad], 0);
  nah(a.sim.akku, 0, 10, 'jetzt umgesetzt');
  // Lesen klappt, Schreiben nicht: Der neue Wert darf nie als umgesetzt gelten.
  const pdu = a.sim.pdu;
  a.sim.pdu = function (p) { return p[0] === 16 ? Buffer.from([0x90, 4]) : pdu.call(this, p); };
  a.schreibe('CGwacs/MaxDischargePower', 700);
  a.sek(12, (x) => assert.notEqual(x.n[pfad], 700));
  a.sim.pdu = pdu; a.sek(60);
  assert.equal(a.n[pfad], 700);
  // Regelt der Deye selbst, gilt kein Deckel – also auch keine Rückmeldung.
  a.dvhub = null; a.sek(120);
  assert.equal(a.sim.fernAn, false);
  assert.equal(a.n[pfad], null);
});

test('Neustart: Sperre und Deckel bleiben, aus Datei oder vom Broker; der Sollwert nicht', () => {
  for (const quelle of ['datei', 'broker']) {
    const speicher = {};
    const a = new Anlage({ soc: 100, pv: 8000, last: 700 }, {}, speicher).steuere(-40).sek(40);
    a.sperre(true); a.schreibe('CGwacs/MaxDischargePower', 1234); a.sek(40);
    const b = new Anlage({ soc: 100, pv: 8000, last: 700 }, {}, { [quelle]: speicher[quelle] });
    b.sek(60);
    assert.match(b.status.text, /Einspeisung gesperrt, DVhub fehlt/, quelle);
    assert.equal(b.n[`${SET}CGwacs/MaxDischargePower`], 1234);
    assert.equal(b.n[`${SET}CGwacs/AcPowerSetPoint`], null);
    nah(b.sim.netz, 0, 60, 'Sperre wirkt');
  }
});

test('Neustart: Ein neuer Befehl vor dem Wiederherstellen löscht die gemerkte Sperre nicht', () => {
  const speicher = {};
  const a = new Anlage({}, {}, speicher).sek(10);
  a.sperre(true); a.sek(5);
  const gemerkt = speicher.broker;
  const b = new Anlage({ soc: 100, pv: 8000, last: 700 }, {}, {});
  b.schreibe('CGwacs/BatteryLife/MinimumSocLimit', 15);
  b.ein({ topic: 'dvhub-deye/dvhub/merker', payload: gemerkt, retain: true });
  b.sek(60);
  assert.match(b.status.text, /Einspeisung gesperrt/);
  assert.equal(b.n[`${SET}CGwacs/BatteryLife/MinimumSocLimit`], 15);
  // Auch der zusammengeführte Stand ist gespeichert, in beiden Kopien
  for (const quelle of ['datei', 'broker']) {
    const c2 = new Anlage({ soc: 100, pv: 8000, last: 700 }, {}, { [quelle]: b.speicher[quelle] }).sek(60);
    assert.match(c2.status.text, /Einspeisung gesperrt/, `nach noch einem Neustart (${quelle})`);
  }
  // Eine ältere Datei verdrängt nie den neueren Stand auf dem Broker, und die Datei wird nachgezogen
  const alteDatei = JSON.stringify({ d: { einspeisenDc: 1, sperreAc: 0 }, ts: { einspeisenDc: 1000, sperreAc: 1000 } });
  const e = new Anlage({ soc: 100, pv: 8000, last: 700 }, {}, { datei: alteDatei, broker: gemerkt }).sek(60);
  assert.match(e.status.text, /Einspeisung gesperrt/);
  assert.equal(JSON.parse(e.speicher.datei).d.sperreAc, 1);
  assert.equal(JSON.parse(e.speicher.broker).d.sperreAc, 1);
  // Der frühe Befehl darf den Stand auf dem Broker nicht überschreiben, bevor er gelesen ist
  const f = new Anlage({ soc: 100, pv: 8000, last: 700 }, {}, {});
  f.speicher.broker = gemerkt;
  f.schreibe('CGwacs/BatteryLife/MinimumSocLimit', 15);
  f.ein({ topic: 'dvhub-deye/dvhub/merker', payload: f.speicher.broker, retain: true });
  f.sek(60);
  assert.match(f.status.text, /Einspeisung gesperrt/);
  // Der Broker ist erst spät erreichbar: Die Datei wird trotzdem nachgezogen
  const h = new Anlage({}, {}, { datei: alteDatei }).sek(60);
  h.ein({ topic: 'dvhub-deye/dvhub/merker', payload: gemerkt, retain: true });
  h.sek(5);
  assert.equal(JSON.parse(h.speicher.datei).d.sperreAc, 1);
  // Datei: Entladesperre. DVhub bestätigt sie nach dem Start (gleicher Wert). Ein Stand vom Broker, der neuer ist als
  // die Datei, aber älter als dieser Befehl, darf sie nicht aufheben.
  const sperrDatei = JSON.stringify({ d: { maxEntladen: 0 }, ts: { maxEntladen: 1000 } });
  const i = new Anlage({ soc: 60, last: 3000 }, {}, { datei: sperrDatei }).steuere(0).sek(5);
  i.schreibe('CGwacs/MaxDischargePower', 0);
  i.ein({ topic: 'dvhub-deye/dvhub/merker', payload: JSON.stringify({ d: { maxEntladen: -1 }, ts: { maxEntladen: 2000 } }), retain: true });
  i.sek(60);
  assert.equal(i.n[`${SET}CGwacs/MaxDischargePower`], 0);
  nah(i.sim.akku, 0, 10, 'Entladen bleibt gesperrt');
  // Derselbe Wert noch einmal schreibt die Datei nicht bei jedem Befehl neu
  i.speicher.datei = 'unverändert';
  for (let k = 0; k < 10; k++) { i.schreibe('CGwacs/MaxDischargePower', 0); i.sek(5); }
  assert.equal(i.speicher.datei, 'unverändert');
  // Umgekehrt: Ist die Datei neuer, gewinnt sie, und der Broker wird nachgezogen
  const alterBroker = alteDatei;
  const e2 = new Anlage({ soc: 100, pv: 8000, last: 700 }, {}, { datei: gemerkt, broker: alterBroker }).sek(60);
  assert.match(e2.status.text, /Einspeisung gesperrt/);
  assert.equal(JSON.parse(e2.speicher.broker).d.sperreAc, 1);
  // Leerer Broker: bekommt den Stand aus der Datei
  const g = new Anlage({}, {}, { datei: gemerkt }).sek(40);
  assert.equal(JSON.parse(g.speicher.broker).d.sperreAc, 1);
  // Umgekehrt: Eine neue Freigabe wird von einer alten Sperre nicht überschrieben
  const c = new Anlage({}, {}, {}).sek(1);
  c.uhr += 3600e3; // die Freigabe ist neuer als die gemerkte Sperre
  c.sek(1);
  c.sperre(false);
  c.ein({ topic: 'dvhub-deye/dvhub/merker', payload: gemerkt, retain: true });
  c.steuere(0).sek(60);
  assert.doesNotMatch(c.status.text, /gesperrt/);
});

test('Abgelehnte Schreibbefehle gelten nie als falsche Richtung', () => {
  for (const [von, nach] of [[4000, -4000], [-4000, 4000]]) {
    const a = new Anlage({ last: 600, soc: 60 }).steuere(von).sek(60);
    const pdu = a.sim.pdu;
    // Nur die Leistungsvorgabe kommt nicht an, der Watchdog schon: Der Deye folgt weiter dem alten Befehl.
    a.sim.pdu = function (p) { return p[0] === 16 && p.readUInt16BE(1) !== 1101 ? Buffer.from([0x90, 4]) : pdu.call(this, p); };
    a.steuere(nach).sek(27);
    a.sim.pdu = pdu; a.sek(90);
    assert.match(a.status.text, /^Steuert/);
    nah(a.sim.netz, nach, 80, `${von} → ${nach}`);
  }
});

test('Einspeisegrenze: Kann der Akku wieder laden, gilt nach höchstens 10 Minuten wieder der Sollwert', () => {
  const a = new Anlage({ soc: 50, kwh: 1000, pv: 8000, last: 700, bmsLaden: 0 }, { MAX_EINSPEISUNG_W: '6000' }).steuere(-40).sek(120);
  nah(a.sim.netz, -6000, 150, 'gedeckelt');
  a.sim.bmsLaden = 10000; a.sek(700);
  nah(a.sim.netz, -40, 80, 'lädt wieder den ganzen Überschuss');
  // Nimmt der Akku nur wenig an, bleibt die Grenze eingehalten, bis auf einen kurzen Versuch alle 10 Minuten
  const b = new Anlage({ soc: 50, kwh: 1000, pv: 9500, last: 700, bmsLaden: 1000 }, { MAX_EINSPEISUNG_W: '6000' }).steuere(-40).sek(120);
  let drueber = 0;
  b.sek(1800, (x) => { if (x.sim.netz < -6200) drueber += 1; });
  assert.ok(drueber <= 45, `${drueber} s über der Grenze in 30 Minuten`);
  // Bei einer Einspeisesperre gibt es keinen solchen Versuch
  const c = new Anlage({ soc: 50, kwh: 1000, pv: 9500, last: 700, bmsLaden: 1000 }).steuere(-40);
  c.schreibe('CGwacs/MaxDischargePower', 0); c.sperre(true); c.sek(60);
  const vorher = c.sim.energieAus;
  c.sek(1800);
  assert.ok(c.sim.energieAus - vorher < 5, `${(c.sim.energieAus - vorher).toFixed(1)} Wh trotz Sperre`);
});

test('Einspeiseschutz: Auch eine kleine Entladung senkt den Ladestand höchstens um rund 1 %', () => {
  for (const [name, sim, deckel] of [['Untergrenze', { soc: 9.9 }, -1], ['Entladesperre', { soc: 60.9 }, 0]]) {
    for (const mehr of [40, 90]) {
      const a = new Anlage({ kwh: 2, pv: 6000, last: 700, bmsLaden: 0, ...sim }).steuere(-40);
      a.schreibe('CGwacs/MaxDischargePower', deckel);
      a.sperre(true); a.sek(60);
      assert.equal(a.reg(1104), 2, `${name}: Schutz greift`);
      const start = a.sim.soc;
      a.sim.pv = 700 - mehr; // der Deye holt den Rest aus dem Akku
      a.sek(7200);
      assert.ok(start - a.sim.soc < 1.2, `${name}, ${mehr} W: ${(start - a.sim.soc).toFixed(1)} % entladen`);
      assert.ok(a.sim.akku <= 5, `${name}: am Ende ${Math.round(a.sim.akku)} W`);
    }
  }
});

test('Einspeisegrenze: Der Akku speist danach nicht dauerhaft mit kleiner Leistung ein', () => {
  const a = new Anlage({ soc: 100, kwh: 2, pv: 9500, last: 700 }, { MAX_EINSPEISUNG_W: '6000' }).steuere(-40).sek(120);
  nah(a.sim.netz, -6000, 150, 'Schutz greift');
  a.sim.pv = 6650; // 50 W fehlen bis zur Grenze, der Deye holt sie aus dem Akku
  const start = a.sim.soc;
  a.sek(7200);
  assert.ok(start - a.sim.soc < 1.2, `${(start - a.sim.soc).toFixed(1)} % ins Netz entladen`);
  assert.ok(a.sim.akku <= 5);
});

test('Einspeisesperre: Ein kleiner Messfehler des Akkuwerts hebt sie nie auf', () => {
  for (const versatzAkku of [-60, 20, 60, 90]) {
    for (const deckel of [0, -1]) {
      const a = new Anlage({ soc: 100, pv: 6000, last: 700, versatzAkku }).steuere(-40);
      a.schreibe('CGwacs/MaxDischargePower', deckel);
      a.sperre(true); a.sek(60);
      const vorher = a.sim.energieAus;
      a.sek(1800);
      assert.ok(a.sim.energieAus - vorher < 5, `${versatzAkku} W, Deckel ${deckel}: ${(a.sim.energieAus - vorher).toFixed(1)} Wh`);
    }
  }
});

test('Gleichmäßige PV-Rampe ohne Messrauschen: Der Akku folgt der PV, also lebt die Netzmessung', () => {
  for (const [soll, rampe, verzug] of [[-2000, 20, 0], [-40, 20, 0], [-40, 10, 2], [1500, 15, 1]]) {
    const a = new Anlage({ rauschen: false, soc: 50, kwh: 1000, pv: 0, last: 700, verzug }).steuere(soll).sek(5);
    a.sim.last = 1500; a.sek(5); a.sim.last = 700; a.sek(60);
    for (let i = 0; i < 400; i++) { a.sim.pv += rampe; a.sek(1, (x) => assert.ok(x.sim.fernAn, `${soll} W, ${rampe} W/s: aus bei ${x.s} s`)); }
  }
});

test('Akku lädt PV weg und das Netz steht genau auf 0: Das ist kein Stillstand', () => {
  for (const rampe of [2, 5, 8]) {
    const a = new Anlage({ rauschen: false, soc: 40, kwh: 1000, pv: 0, last: 700, totband: 80 }).steuere(0).sek(5);
    a.sim.last = 1500; a.sek(5); a.sim.last = 700; a.sek(60);
    for (let i = 0; i < 1000; i++) { a.sim.pv += rampe; a.sek(1, (x) => assert.ok(x.sim.fernAn, `${rampe} W/s: aus bei ${x.s} s: ${x.status.text}`)); }
  }
});

test('CT fällt nach einer PV-Änderung aus, Netz steht auf genau 0: Der Akku läuft nicht davon, nach gut 5 Minuten ist die Steuerung aus', () => {
  for (const soll of [0, -20, 25]) for (const totband of [0, 80]) {
    for (const [rampe, ziel, laden] of [[5, 2550, 1800], [10, 3000, 10000], [2, 1400, 10000], [-3, 300, 10000]]) {
      const fall = `Ziel ${soll} W, Totband ${totband} W, ${rampe} W/s bis ${ziel} W, Laden höchstens ${laden} W`;
      const a = new Anlage({ rauschen: false, soc: 40, kwh: 1000, pv: rampe < 0 ? 3000 : 0, last: 700, totband, bmsLaden: laden }).steuere(soll).sek(5);
      a.sim.last = 1500; a.sek(5); a.sim.last = 700; a.sek(60);
      for (let i = 0; a.sim.pv !== ziel && i < 2000; i++) { a.sim.pv = rampe > 0 ? Math.min(ziel, a.sim.pv + rampe) : Math.max(ziel, a.sim.pv + rampe); a.sek(1); }
      assert.equal(a.sim.pv, ziel);
      assert.equal(a.sim.fernAn, true, `${fall}: schon vorher aus`);
      a.sek(20);
      a.sim.ct = false;
      let weit = 0;
      a.sek(420, (x) => { if (x.sim.fernAn) weit = Math.max(weit, Math.abs(x.sim.netz - soll)); });
      assert.equal(a.sim.fernAn, false, `${fall}: ${a.status.text}`);
      assert.ok(weit < 600, `${fall}: Netz ${Math.round(weit)} W daneben`);
    }
  }
});

test('Tote Netzmessung bei Ziel 0 und schwankendem Akkuwert: Die Steuerung geht trotzdem aus', () => {
  for (const [minus, plus] of [[-27, 33], [-90, 90], [-200, 150]]) for (const soll of [0, -20, 25]) {
    const a = new Anlage({ soc: 60, kwh: 1000, pv: 0, last: 700 }).steuere(soll).sek(60);
    assert.equal(a.sim.fernAn, true, `Ziel ${soll} W: startet nicht, ${a.status.text}`);
    a.sim.ct = false; a.sek(5); a.sim.last = 200;
    for (let i = 0; i < 420; i++) { a.sim.versatzAkku = Math.floor(i / 3) % 2 ? plus : minus; a.sek(1); }
    assert.equal(a.sim.fernAn, false, `Ziel ${soll} W, Akkuwert ${minus}/+${plus} W: ${a.status.text}`);
  }
});

test('Schreibbefehle kommen nicht an: Die Sperre wird nicht als aktiv angezeigt', () => {
  const a = new Anlage({ soc: 100, pv: 8000, last: 700 }).steuere(-40).sek(60);
  assert.match(a.status.text, /^Steuert/);
  const pdu = a.sim.pdu;
  a.sim.pdu = function (p) { return p[0] === 16 && p.readUInt16BE(1) !== 1101 ? Buffer.from([0x90, 4]) : pdu.call(this, p); };
  a.sperre(true); a.sek(5);
  a.sek(30, (x) => { if (x.sim.netz < -1000) assert.match(x.status.text, /^EINSPEISESPERRE NICHT AKTIV/); });
  assert.equal(a.status.fill, 'red');
  a.sek(60);
  assert.match(a.status.text, /Schreibbefehle kommen beim Deye nicht an/);
  a.sim.pdu = pdu; a.sek(30);
  assert.match(a.status.text, /^Steuert: Einspeisung gesperrt/, 'sofort wieder da, keine 10 Minuten Pause');
  assert.equal(a.status.fill, 'green');
});

test('Nur ein Teil der Schreibbefehle kommt an: Die alte Rückmeldung gilt nicht weiter', () => {
  const a = new Anlage({ last: 600, soc: 60 }).steuere(-40);
  a.schreibe('CGwacs/MaxDischargePower', 0);
  a.sek(60);
  const pfad = `${SET}CGwacs/MaxDischargePower`;
  assert.equal(a.n[pfad], 0);
  const pdu = a.sim.pdu;
  a.sim.pdu = function (p) { return p[0] === 16 && p.readUInt16BE(1) === 1104 ? Buffer.from([0x90, 4]) : pdu.call(this, p); };
  a.schreibe('CGwacs/MaxDischargePower', -1);
  a.steuere(-3000);
  a.sek(6);
  a.sek(18, (x) => { if (x.sim.fernAn && x.sim.akku > 100) assert.equal(x.n[pfad], null, `${Math.round(x.sim.akku)} W, gemeldet ${x.n[pfad]}`); });
  a.sim.pdu = pdu; a.sek(90);
  assert.equal(a.n[pfad], -1);
  nah(a.sim.netz, -3000, 80, 'danach normal');
});

test('Nachgehende Uhr nach dem Neustart: Was DVhub seit dem Start gesendet hat, gilt immer', () => {
  const alt = JSON.stringify({ d: { maxEntladen: -1, einspeisenDc: 1, sperreAc: 0 }, ts: { maxEntladen: 9e12, einspeisenDc: 9e12, sperreAc: 9e12 } });
  const a = new Anlage({ soc: 60, pv: 0, last: 2000 }).steuere(0).sek(5);
  a.schreibe('CGwacs/MaxDischargePower', 0); a.sperre(true);
  a.ein({ topic: 'dvhub-deye/dvhub/merker', payload: alt, retain: true });
  a.sek(60);
  assert.match(a.status.text, /Einspeisung gesperrt/);
  nah(a.sim.akku, 0, 10, 'Entladen gesperrt');
  for (const quelle of ['datei', 'broker']) {
    const b = new Anlage({ soc: 60, last: 2000 }, {}, { [quelle]: a.speicher[quelle] }).sek(60);
    assert.match(b.status.text, /Einspeisung gesperrt/, `nach dem nächsten Neustart (${quelle})`);
  }
});

test('Falsche Richtung bleibt auch nach einem Neustart gesperrt, bis das Steuern bewusst aus- und eingeschaltet wird', () => {
  for (const quelle of ['datei', 'broker']) {
    const a = new Anlage({ gedreht: true, last: 600, soc: 60 }).steuere(-4000).sek(120);
    assert.match(a.status.text, /entgegen der Vorgabe/);
    const b = new Anlage({ gedreht: true, last: 600, soc: 60 }, {}, { [quelle]: a.speicher[quelle] }).steuere(-4000).sek(200);
    assert.match(b.status.text, /entgegen der Vorgabe/, quelle);
    assert.equal(b.schrieb.length, 0, quelle);
    const aus = new Anlage({ last: 600, soc: 60 }, { STEUERN: false }, { [quelle]: a.speicher[quelle] }).sek(60);
    assert.equal(aus.schrieb.length, 0);
    const c = new Anlage({ last: 600, soc: 60 }, {}, { [quelle]: aus.speicher[quelle] }).steuere(-1000).sek(90);
    assert.match(c.status.text, /^Steuert/, `nach dem Aus- und Einschalten (${quelle})`);
  }
});

test('Verliert der Broker seine Kopie, bekommt er sie nach spätestens 10 Minuten wieder', () => {
  const a = new Anlage({}).steuere(0).sek(5);
  a.sperre(true); a.sek(60);
  a.speicher.broker = undefined; a.speicher.datei = 'unverändert';
  a.sek(610);
  assert.equal(JSON.parse(a.speicher.broker).d.sperreAc, 1);
  assert.equal(a.speicher.datei, 'unverändert', 'die Datei wird dabei nicht neu geschrieben');
});

test('Alte, kaputte und unsinnige Nachrichten werden nicht ausgeführt', () => {
  const soll = `${W}CGwacs/AcPowerSetPoint`;
  const nachrichten = [
    [{ topic: soll, payload: '{"value":-9000}', retain: true }, 'alter Sollwert'],
    [{ topic: `${W}CGwacs/PreventFeedback`, payload: '{"value":1}', retain: true }, 'alte Sperre'],
    [{ topic: `${W}CGwacs/MaxDischargePower`, payload: '{"value":0}', retain: true }, 'alte Entladesperre'],
    [{ topic: soll, payload: 'unavailable' }, 'Text'],
    [{ topic: soll, payload: '{"value":null}' }, 'null'],
    [{ topic: soll, payload: '{"value":"-5000"}' }, 'Zahl als Text'],
    [{ topic: soll, payload: '{"value":1e9}' }, 'zu groß'],
    [{ topic: soll, payload: '' }, 'leer'],
    [{ topic: `${W}CGwacs/BatteryLife/MinimumSocLimit`, payload: '{"value":500}' }, 'SoC 500 %'],
    [{ topic: `${W}CGwacs/PreventFeedback`, payload: '{"value":7}' }, 'Sperre 7'],
    [{ topic: 'W/andere/settings/0/Settings/CGwacs/AcPowerSetPoint', payload: '{"value":-5000}' }, 'andere Anlage'],
    [{ topic: 'dvhub-deye/dvhub/merker', payload: '{kaputt', retain: true }, 'kaputter Merker'],
    [{ topic: 'dvhub-deye/dvhub/merker', payload: '{"d":{"sperreAc":9},"ts":{"sperreAc":9e15}}', retain: true }, 'unsinniger Merker'],
    [{ topic: 'datei-gelesen', payload: '' }, 'leere Datei'],
  ];
  for (const [msg, name] of nachrichten) {
    const a = new Anlage({ last: 600, soc: 60 }).steuere(0).sek(60);
    a.dvhub = null; // DVhub schweigt kurz, sonst überdeckt sein nächster Sollwert einen falsch ausgeführten
    a.ein(msg);
    a.sek(20);
    assert.equal(a.n[`${SET}CGwacs/AcPowerSetPoint`], 0, name);
    assert.equal(a.n[`${SET}CGwacs/PreventFeedback`], 0, name);
    assert.equal(a.n[`${SET}CGwacs/MaxDischargePower`], -1, name);
    assert.equal(a.n[`${SET}CGwacs/BatteryLife/MinimumSocLimit`], 10, name);
    nah(a.sim.netz, 0, 60, name);
  }
});

test('Formular: fehlende oder falsche Einträge werden verständlich gemeldet', () => {
  const ohne = new Anlage({}, { DEYE_IP: '' }).sek(10);
  assert.equal(ohne.tcp, 0);
  assert.equal(ohne.status.text, 'Deye-Adresse eintragen');
  const leer = new Anlage({}, { DEYE_IP: ' 10.0.0.5 ', DEYE_PORT: '', MIN_SOC: ' 15 ', MAX_LADEN_W: '', PORTAL_ID: ' dvhub ' }).steuere(0).sek(60);
  assert.match(leer.status.text, /^Steuert/);
  for (const [feld, wert, name] of [['MAX_LADEN_W', '5000 W', 'Max. Laden'], ['MAX_ENTLADEN_W', '5.000', 'Max. Entladen'],
    ['MAX_EINSPEISUNG_W', '-1', 'Max. Einspeisen'], ['MIN_SOC', '20 %', 'Untergrenze'], ['MIN_SOC', '200', 'Untergrenze'], ['DEYE_PORT', '502x', 'Deye-Port']]) {
    const a = new Anlage({}, { [feld]: wert }).steuere(-2000).sek(60);
    assert.equal(a.schrieb.length, 0, `${feld}=${wert}`);
    assert.ok(a.status.fill === 'red' && a.status.text.includes(name), `${feld}=${wert}: ${a.status.text}`);
  }
  const ohneDvhub = new Anlage({}).sek(120);
  assert.match(ohneDvhub.status.text, /DVhub meldet sich nicht/);
  assert.equal(ohneDvhub.schrieb.length, 0);
});
