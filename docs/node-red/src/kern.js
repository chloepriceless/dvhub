// DVhub ⇄ Deye: Kern des fertigen Node-RED-Flows (docs/node-red/dvhub-deye.json).
// Inhalt des Function-Bausteins „Kern“. Nach einer Änderung: node docs/node-red/src/bauen.mjs
//
// Ablauf alle 3 s: Deye lesen → Werte an DVhub → regeln → Vorgabe schreiben → Watchdog auffrischen.
// Geschrieben wird NUR der Fernsteuer-Block 1100–1115, nie eine gespeicherte Einstellung (60–499).
// S.t zählt die vergangenen Sekunden. Kommt der Takt verspätet (Node-RED überlastet, Rechner schläft), zählt die ganze
// Zeit seit dem letzten Takt: Alte Befehle und Messwerte laufen rechtzeitig ab. Wird die Uhr zurückgestellt, zählt der
// Takt als eine Sekunde und macht nichts wieder frisch.

const TAKT = 3;          // s zwischen zwei Durchläufen
const ANTWORT = 4;       // s bis eine Modbus-Antwort als ausgeblieben gilt
const FRISCH = 15;       // s, so lange gelten Deye-Messwerte
const DVHUB = 90;        // s ohne Sollwert: DVhub steuert nicht (mehr)
const WACHE = 30;        // s, Watchdog im Deye (Register 1101)
const FALSCH = 'Der Akku läuft entgegen der Vorgabe';
const PAUSE = 600;       // s bis zum nächsten Versuch nach einer Störung
const LP3 = [0x0500, 0x0005];
const HP3 = [0x0600, 0x0601, 0x0006, 0x0007, 0x0008];
const LP1 = [0x0300, 0x0003];

// Nur ganze Zahlen ohne Punkt, Komma und Einheit. „5000 W“ darf nie still „keine Grenze“ heißen und „5.000“ nie 5 W.
const ZAHLEN = {
  DEYE_PORT: 'Deye-Port', DEYE_ID: 'Modbus-ID', MQTT_PORT: 'MQTT-Port', MIN_SOC: 'Untergrenze (%)',
  MAX_LADEN_W: 'Max. Laden (W)', MAX_ENTLADEN_W: 'Max. Entladen (W)', MAX_EINSPEISUNG_W: 'Max. Einspeisen (W)',
};
const eintrag = (name) => { const v = env.get(name); return v === undefined || v === null ? '' : String(v).trim(); };
const falscherEintrag = Object.keys(ZAHLEN).find((n) => eintrag(n) !== '' && !/^\d{1,6}$/.test(eintrag(n)))
  || (Number(eintrag('MIN_SOC')) > 100 ? 'MIN_SOC' : undefined);
function zahl(name, sonst) {
  return /^\d{1,6}$/.test(eintrag(name)) ? Number(eintrag(name)) : sonst;
}
function text(name, sonst) {
  const v = env.get(name);
  return v === undefined || v === null || String(v).trim() === '' ? sonst : String(v).trim();
}
const klemm = (v, a, b) => Math.min(Math.max(v, a), b);
const s16 = (v) => (v > 32767 ? v - 65536 : v);
const u16 = (v) => Math.round(v) & 0xffff;

const E = {
  host: text('DEYE_IP', ''),
  port: zahl('DEYE_PORT', 502),
  unit: zahl('DEYE_ID', 1),
  portal: text('PORTAL_ID', 'dvhub').replace(/[^A-Za-z0-9_-]/g, ''),
  steuern: env.get('STEUERN') === true || env.get('STEUERN') === 'true',
  minSoc: klemm(zahl('MIN_SOC', 10), 5, 100),
  netz: text('NETZMESSUNG', 'auto') === 'extern' ? 616 : 622,
};

// Einstellungen von DVhub, die einen Neustart überleben (der Sollwert gehört bewusst NICHT dazu).
const MERKEN = {
  'CGwacs/MaxDischargePower': { key: 'maxEntladen', ab: -1, bis: 200000, sonst: -1 },
  'SystemSetup/MaxChargeCurrent': { key: 'ladestrom', ab: -1, bis: 5000, sonst: -1 },
  'CGwacs/BatteryLife/MinimumSocLimit': { key: 'minSoc', ab: 0, bis: 100, sonst: null },
  'CGwacs/OvervoltageFeedIn': { key: 'einspeisenDc', ab: 0, bis: 1, sonst: 1 },
  'CGwacs/PreventFeedback': { key: 'sperreAc', ab: 0, bis: 1, sonst: 0 },
};
// Dazu der Stopp nach „Akku läuft entgegen der Vorgabe“. Er endet erst, wenn jemand das Steuern aus- und einschaltet.
const STOPP = { key: 'stopp', ab: 0, bis: 1, sonst: 0 };
const ALLE = [...Object.values(MERKEN), STOPP];
const SOLLWERT = 'CGwacs/AcPowerSetPoint';
const PFAD = 'settings/0/Settings/';
const MERK_TOPIC = `dvhub-deye/${E.portal}/merker`;

function neu() {
  const d = {}; const ts = {};
  for (const m of ALLE) { d[m.key] = m.sonst; ts[m.key] = 0; }
  return {
    t: 0, uhr: Date.now(), ms: 0, gezaehlt: false, tMerk: 0, lebend: {}, nachgezogen: false, d, ts, soll: null, tSoll: -1e9, tDvhub: -1e9,
    q: [], akt: null, rx: '', tid: 0, tStart: -1e9, tEnde: -1e9, lauf: false, regs: {},
    w: null, tW: -1e9, netzAlt: null, netzGleich: 0, netzLebt: false, netzTot: null, akkuRef: 0, pvRef: 0, bildAlt: '', bildGleich: 0,
    inArbeit: null, umgesetzt: null, speichern: null,
    phase: 'aus', pruef: 0, u: 0, letzterSoll: null, tHerz: -1e9, wacheSteht: 0, eigen: false, raus: [],
    modus: 'akku', schutz: null, nurAkkuBis: -1e9, bedarf: 0, trimm: 0, sanft: 0, tSprung: -1e9, ueber: 0, zurueck: 0, socRef: null, folgtNicht: 0, falsch: 0,
    fremd: 0, socSperre: false, stoerung: null, hinweis: '', verbFehler: 0, schreibFehler: 0, statusAlt: '', meldungAlt: '',
  };
}

let S = context.get('s');
if (!S || msg.topic === 'start') S = neu();

const out = [[], [], [], [], [], [], []]; // TCP, MQTT-Senden, MQTT-Verbindung, Datei schreiben, Status, Meldung, Datei lesen
function mqtt(topic, payload, retain) {
  out[1].push({ topic, payload: JSON.stringify(payload), qos: 0, retain: retain === true });
}
function melde(txt) {
  if (S.meldungAlt === txt) return;
  S.meldungAlt = txt;
  out[5].push({ topic: 'deye', payload: txt });
}

// ── Modbus TCP ───────────────────────────────────────────────────────
// Immer nur EIN Auftrag unterwegs. Bleibt die Antwort aus, wird die Verbindung samt allem, was noch wartet, verworfen.
// So kommt nie ein alter Befehl verspätet am Deye an.
function lies(addr, anzahl, tag) { S.q.push({ fc: 3, addr, anzahl, tag }); }
function schreib(addr, werte, tag) { S.q.push({ fc: 16, addr, werte: werte.map(u16), tag }); }

function naechster() {
  if (S.akt || !S.q.length) return;
  const j = S.q.shift();
  S.tid = (S.tid % 65535) + 1;
  const daten = j.fc === 3
    ? [j.anzahl >> 8, j.anzahl & 255]
    : [0, j.werte.length, j.werte.length * 2].concat(...j.werte.map((v) => [v >> 8, v & 255]));
  const pdu = [j.fc, j.addr >> 8, j.addr & 255, ...daten];
  S.akt = { ...j, tid: S.tid, t: S.t };
  out[0].push({
    topic: 'tcp', host: E.host, port: E.port,
    payload: Buffer.from([S.tid >> 8, S.tid & 255, 0, 0, 0, pdu.length + 1, E.unit, ...pdu]),
  });
}

function abbruch(grund, trennen) {
  // Mitten im Schreiben: Was davon angekommen ist, ist unbekannt. Dann gilt auch die alte Rückmeldung nicht mehr.
  if ((S.akt && S.akt.fc === 16) || S.q.some((j) => j.fc === 16)) {
    S.umgesetzt = null;
    S.schreibFehler += 1;
    if (S.phase === 'pruefen') S.phase = 'aus'; // Einschalten unvollständig: gleich neu, der Watchdog ist nicht schuld
  }
  S.akt = null; S.q = []; S.rx = ''; S.lauf = false; S.regs = {}; S.tEnde = S.t;
  S.verbFehler += 1;
  S.hinweis = grund;
  if (trennen) out[0].push({ reset: true });
}

function empfang(buf) {
  if (!S.akt) { S.rx = ''; return; }
  let b = Buffer.concat([Buffer.from(S.rx, 'hex'), buf]);
  while (b.length >= 8) {
    const len = b.readUInt16BE(4);
    if (b.readUInt16BE(2) !== 0 || len < 3 || len > 254) { abbruch('Antwort ist kein Modbus TCP – Modus des Gateways prüfen', true); return; }
    if (b.length < 6 + len) break;
    const r = b.subarray(0, 6 + len);
    b = b.subarray(6 + len);
    S.rx = b.toString('hex');
    if (S.akt && r.readUInt16BE(0) === S.akt.tid && r[6] === E.unit) antwort(r.subarray(7));
    if (!S.akt) return;
  }
  S.rx = b.toString('hex');
}

function antwort(pdu) {
  const j = S.akt;
  if (pdu[0] === (j.fc | 0x80)) {
    // Ältere Firmware kennt den Fernsteuer-Block nicht: anzeigen ja, steuern nein.
    if (j.tag === 'fern') { S.akt = null; S.regs.fern = null; weiter(j); return; }
    abbruch(`Deye lehnt Register ${j.addr} ab (Code ${pdu[1]})`, false);
    return;
  }
  const ok = pdu[0] === j.fc && (j.fc === 3
    ? pdu[1] === j.anzahl * 2 && pdu.length === 2 + j.anzahl * 2
    : pdu.length === 5 && pdu.readUInt16BE(1) === j.addr && pdu.readUInt16BE(3) === j.werte.length);
  if (!ok) { abbruch('Antwort passt nicht zur Anfrage', true); return; }
  S.akt = null;
  if (j.fc === 3) {
    const r = [];
    for (let i = 0; i < j.anzahl; i++) r.push(pdu.readUInt16BE(2 + i * 2));
    S.regs[j.tag] = r;
  }
  weiter(j);
}

function weiter(j) {
  if (j.tag === 'herz') {
    S.tHerz = S.t;
    S.umgesetzt = S.inArbeit;
    sendeWerte(PFAD);
  }
  if (j.tag === 'herz' || j.tag === 'an' || j.tag === 'aus') S.schreibFehler = 0;
  if (j.tag === 'fern') auswerten();
  if (!S.q.length) { S.lauf = false; S.tEnde = S.t; }
}

function durchlauf() {
  S.lauf = true; S.tStart = S.t;
  S.regs = {};
  // Typ und Nennleistung jedes Mal mitlesen: Nach einem Gerätetausch gilt nie die alte Zuordnung.
  lies(0, 1, 'typ');
  lies(20, 2, 'nenn');
  lies(586, 40, 'a');
  lies(650, 26, 'b');
  lies(1100, 16, 'fern');
}

// ── Messwerte ────────────────────────────────────────────────────────
function auswerten() {
  const { typ, nenn, a, b, fern } = S.regs;
  if (!typ || !nenn || !a || !b) { abbruch('Messwerte unvollständig', false); return; }
  S.verbFehler = 0; S.hinweis = '';
  const art = LP3.includes(typ[0]) ? 'LP3' : HP3.includes(typ[0]) ? 'HP3' : LP1.includes(typ[0]) ? 'LP1' : '?';
  const f = art === 'HP3' ? 10 : 1;
  const A = (r) => a[r - 586];
  const B = (r) => b[r - 650];
  const netz = [0, 1, 2].map((i) => s16(A(E.netz + i)));
  const nennW = Math.round((nenn[0] + nenn[1] * 65536) / 10);

  // Nach einer toten Netzmessung darf nicht geregelt werden, der Akku liefe sonst davon. Geprüft wird nur, solange
  // dieser Flow regelt (Modus „akku“). Regelt der Deye, darf das Netz beliebig lange genau auf 0 stehen.
  //  a) Netz steht auf einem Wert ungleich 0, der Akku ändert sich deutlich → tot.
  //  b) Netz steht auf genau 0/0/0, Ziel ist nicht 0, der Akku ändert sich deutlich → tot. Bei Ziel 0 ist das normal:
  //     Manche Geräte melden kleine Netzwerte als 0, und der Akku folgt langsam der PV.
  //  c) Netz steht 5 Minuten auf genau 0/0/0: Das kann echt sein oder eine tote Messung. Ohne Einspeisesperre lieber den
  //     Deye regeln lassen. Bei einem Ziel um 0 hält der Regler dabei die Vorgabe (unten), eine lebende Messung zeigt
  //     die nächste Änderung also bald. Der Akkuwert zählt hier nicht mit, er schwankt an manchen Geräten.
  //  d) Netz auf 0/0/0, obwohl DVhub deutlich mehr will, und der Akku reagiert nicht (z. B. Stromausfall): Ohne
  //     Einspeisesperre Steuerung aus. Im Inselbetrieb wirkt sie sowieso nicht.
  // Wieder gut ist sie, sobald sich der Wert ändert, oder auf Probe nach 10 Minuten. Nur wer noch nie etwas anderes als
  // 0/0/0 gemeldet hat (kein CT angeschlossen), bleibt ohne Steuerung.
  const key = netz.join('/');
  const null3 = key === '0/0/0';
  const akkuJetzt = s16(A(590)) * f;
  const pvJetzt = (B(672) + B(673) + B(674) + B(675)) * f;
  if (key !== S.netzAlt || !(S.phase === 'an' && S.modus === 'akku')) {
    if (key !== S.netzAlt) { S.netzLebt = !null3 || S.netzAlt !== null; S.netzTot = null; }
    S.netzGleich = 0; S.netzAlt = key; S.akkuRef = akkuJetzt; S.pvRef = pvJetzt;
  } else S.netzGleich += 1;
  // Nur der Teil der Akkuänderung, den die PV nicht erklärt. Die Hauslast taugt dafür nicht: Der Deye berechnet sie
  // selbst aus dem Netzwert.
  const weg = Math.abs(akkuJetzt - S.akkuRef + pvJetzt - S.pvRef);
  if ((S.netzGleich >= 3 && weg > 300 && (!null3 || Math.abs(S.letzterSoll || 0) > 25))
    || (S.netzGleich >= 100 && null3 && !gesperrt())
    || (S.netzGleich >= 5 && null3 && Math.abs(S.letzterSoll || 0) > 100 && S.folgtNicht >= 4 && !gesperrt())) {
    S.netzLebt = false; S.netzTot = S.t;
  }
  if (S.netzTot !== null && S.t - S.netzTot >= PAUSE) { S.netzLebt = true; S.netzTot = null; }

  // Netzspannung und Frequenz schwanken immer. Ist der ganze Block 20 Durchläufe gleich, stehen die Messwerte.
  const bild = a.join(',');
  S.bildGleich = bild === S.bildAlt ? S.bildGleich + 1 : 0;
  S.bildAlt = bild;

  S.w = {
    art, typ: typ[0],
    nenn: nennW >= 3000 && nennW <= 100000 ? nennW : 0,
    volt: A(587) * (art === 'HP3' ? 0.1 : 0.01),
    soc: A(588) <= 100 ? A(588) : null,
    akku: akkuJetzt, // + = Entladen (Deye)
    netz, netzSumme: netz[0] + netz[1] + netz[2],
    pv: pvJetzt,
    last: [650, 651, 652].map((r) => Math.max(0, s16(B(r)))),
    fern,
  };
  S.tW = S.t;
  if (art === 'LP1' || art === '?') { S.w = null; S.hinweis = art === 'LP1' ? '1-phasiger Deye (LP1) wird nicht unterstützt' : `Unbekanntes Gerät (Typ ${typ[0]})`; }
  if (S.bildGleich >= 20) { S.w = null; S.hinweis = 'Die Messwerte vom Deye stehen still'; }
  regeln();
  sendeWerte();
}

const frisch = () => S.w !== null && S.t - S.tW <= FRISCH;
const dvhubSteuert = () => S.soll !== null && S.t - S.tSoll <= DVHUB;
const gesperrt = () => S.d.einspeisenDc === 0 || S.d.sperreAc === 1;
const untergrenze = () => Math.max(E.minSoc, S.d.minSoc === null ? 0 : S.d.minSoc);

function werte() {
  const w = frisch() ? S.w : null;
  const n = w && S.netzLebt ? w.netz : [null, null, null];
  const v = {
    'system/0/Dc/Battery/Soc': w ? w.soc : null,
    'system/0/Dc/Battery/Power': w ? -w.akku : null, // DVhub: + = Laden
    'system/0/Dc/Pv/Power': w ? w.pv : null,
  };
  for (let i = 0; i < 3; i++) {
    v[`system/0/Ac/Grid/L${i + 1}/Power`] = n[i];
    v[`system/0/Ac/Consumption/L${i + 1}/Power`] = w ? w.last[i] : null;
    v[`system/0/Ac/PvOnGrid/L${i + 1}/Power`] = w ? 0 : null;
  }
  // Zurückgemeldet wird nur, was der Deye nachweislich bekommen hat (alle Schreibbefehle eines Durchlaufs bestätigt)
  // und solange die Fernsteuerung läuft. Sonst „kein Wert“.
  const u = S.phase === 'an' && frisch() ? S.umgesetzt : null;
  v[PFAD + SOLLWERT] = u ? u.soll : null;
  for (const [pfad, m] of Object.entries(MERKEN)) v[PFAD + pfad] = u ? u[m.key] : null;
  return v;
}
function sendeWerte(nur) {
  for (const [pfad, value] of Object.entries(werte())) {
    if (!nur || nur === pfad || (nur === PFAD && pfad.startsWith(PFAD))) mqtt(`N/${E.portal}/${pfad}`, { value });
  }
}

// ── Regelung ─────────────────────────────────────────────────────────
function steuerbar() {
  if (falscherEintrag) return `„${ZAHLEN[falscherEintrag]}“ nur als ganze Zahl eintragen, z. B. 5000`;
  if (!frisch()) return 'keine frischen Messwerte vom Deye';
  if (S.w.art !== 'LP3') return 'Steuern ist nur für 3-phasige Niedervolt-Geräte (LP3) freigegeben';
  if (!S.w.nenn) return 'Nennleistung nicht lesbar';
  if (S.w.soc === null) return 'Ladestand nicht lesbar';
  if (!S.w.fern || ![0, 1, 0xffff].includes(S.w.fern[0])) return 'Firmware ohne Fernsteuerung (Register 1100)';
  if (!S.netzLebt) return 'Netzmessung liefert keine Werte (CT oder Zähler prüfen)';
  return '';
}

function stoere(grund, dauer) {
  S.stoerung = { grund, bis: dauer ? S.t + dauer : null };
  melde(`Steuerung aus: ${grund}`);
  ausschalten();
}

function ausschalten() {
  S.q = S.q.filter((j) => j.fc !== 16);
  if (S.eigen) schreib(1100, [0], 'aus');
  if (S.phase !== 'aus') { S.phase = 'aus'; S.letzterSoll = null; }
  S.umgesetzt = null;
}

// Reihenfolge am SUN-12K getestet (ha-solarman #978, 23.11.2026): 1100=0 → 1101 → 1100=1, sonst zählt der Watchdog nicht.
function einschalten() {
  S.phase = 'pruefen'; S.pruef = 0; S.eigen = true; S.wacheSteht = 0;
  S.modus = 'akku'; S.umgesetzt = null;
  S.u = 0; S.letzterSoll = null; S.schutz = null; S.nurAkkuBis = -1e9; S.tSprung = -1e9; S.ueber = 0; S.zurueck = 0; S.folgtNicht = 0; S.falsch = 0;
  schreib(1100, [0]);
  schreib(1109, [0, untergrenze() * 10, 0]);
  // Bis der Watchdog geprüft ist, ruht der Akku – auch bei Sperre. Im Netz-Modus würde er ohne Untergrenze entladen.
  schreib(1104, [1, 2, 0]);
  schreib(1115, [999]); // 1000 und mehr regelt die PV auf 0
  schreib(1101, [WACHE]);
  schreib(1100, [1], 'an');
}

function regeln() {
  if (!E.steuern) return; // Nur Anzeige: nie schreiben
  if (S.d.stopp === 1 && !S.stoerung) S.stoerung = { grund: FALSCH, bis: null };
  if (S.stoerung && S.stoerung.bis !== null && S.t >= S.stoerung.bis) { S.stoerung = null; S.raus = []; }
  const fern = S.w && S.w.fern;
  if (fern && fern[0] !== 1 && S.phase === 'aus') S.eigen = false;
  const hindernis = steuerbar();
  if (S.stoerung || hindernis || (!dvhubSteuert() && !gesperrt())) { ausschalten(); return; }
  if (S.t < 5) return; // erst die gemerkten Vorgaben abwarten

  if (S.phase === 'aus') {
    if (S.eigen) { schreib(1100, [0], 'aus'); return; }
    // Nach einem Node-RED-Neustart läuft unser alter Watchdog noch aus. Bleibt 1100 an, steuert jemand anderes.
    if (fern[0] === 1) {
      S.fremd += 1;
      if (S.fremd * TAKT > WACHE + 15) { S.fremd = 0; stoere('Eine andere Steuerung hält den Deye im Fernsteuer-Modus', PAUSE); }
      return;
    }
    S.fremd = 0;
    einschalten();
    return;
  }

  if (S.phase === 'pruefen') {
    // Erst freigeben, wenn der Watchdog im Deye nachweislich rückwärts zählt.
    if (fern[0] === 1 && fern[1] > 0 && fern[1] < WACHE) S.phase = 'an';
    else {
      S.pruef += 1;
      if (S.pruef >= 5) stoere('Der Watchdog im Deye zählt nicht – Firmware prüfen', PAUSE);
      return;
    }
  }

  if (fern[0] !== 1) {
    S.raus = S.raus.filter((t) => S.t - t < PAUSE).concat(S.t);
    S.phase = 'aus'; S.eigen = false;
    if (S.raus.length > 5) stoere('Der Deye verlässt den Fernsteuer-Modus immer wieder', PAUSE);
    return;
  }
  if (fern[1] >= WACHE && S.t - S.tHerz >= 2) S.wacheSteht += 1;
  else if (fern[1] < WACHE) S.wacheSteht = 0;
  if (S.wacheSteht >= 5) { stoere('Der Watchdog im Deye ist stehen geblieben', PAUSE); return; }

  const w = S.w;
  const sperre = gesperrt();
  const lebt = dvhubSteuert();
  // Ohne Eintrag keine Grenze: Weitere PV-Anlagen im Haus dürfen mehr einspeisen, als der Deye leistet.
  const einspeiseGrenze = sperre ? 0 : Math.max(0, zahl('MAX_EINSPEISUNG_W', Infinity));
  const soll = Math.max(lebt ? S.soll : 0, -einspeiseGrenze);

  const ug = untergrenze();
  S.socSperre = w.soc <= ug || (S.socSperre && w.soc < ug + 2);
  // Die Deckel gelten auch, wenn DVhub während einer Sperre ausfällt. Nur der Sollwert verfällt.
  const deckel = S.d.maxEntladen >= 0 ? S.d.maxEntladen : w.nenn;
  const maxEntladen = S.socSperre ? 0 : Math.min(klemm(zahl('MAX_ENTLADEN_W', w.nenn), 0, w.nenn), deckel);
  const strom = S.d.ladestrom >= 0 ? S.d.ladestrom * w.volt : w.nenn;
  const maxLaden = Math.min(klemm(zahl('MAX_LADEN_W', w.nenn), 0, w.nenn), strom);

  // Falsche Richtung: Der Deye tut das Gegenteil der Vorgabe → sofort raus, kein neuer Versuch.
  // Bei 0/0/0 (z. B. Stromausfall) zählt das nicht: Im Inselbetrieb gilt die Fernsteuerung nicht.
  // Verglichen wird mit der Vorgabe, die wirklich im Deye steht. Ein nicht angekommener Befehl zählt nicht.
  const steht = fern[4] === 1 ? (s16(fern[9]) * w.nenn) / 1000 : 0;
  if (S.modus !== 'akku' || Math.abs(steht) <= 1000 || w.akku * Math.sign(steht) >= -500) S.falsch = 0;
  else if (S.netzAlt !== '0/0/0') S.falsch += 1;
  if (S.falsch >= 5) {
    S.d.stopp = 1; S.lebend.stopp = true; merke('stopp');
    stoere(FALSCH, null);
    return;
  }

  // Modus „netz“: Der Deye hält die Netzgrenze selbst und drosselt dafür auch die PV. Er kennt dabei weder
  // Untergrenze noch Entlade- oder Ladedeckel. Deshalb nur
  //  a) als Einspeisesperre, solange der Akku entladen darf und kein Netzladen gewünscht ist, und
  //  b) als Schutz (S.schutz), wenn im Modus „akku“ trotz allem zu viel eingespeist wird.
  // Hält der Akku dabei seine Deckel nicht ein, geht es zurück in den Modus „akku“. Nur das Laden über dem
  // Ladedeckel bleibt im Schutz erlaubt: Sonst würde trotz Sperre eingespeist (im Deye begrenzen BMS und Ladestrom).
  const sperreDarf = sperre && soll <= 100 && maxEntladen > 0;
  if (S.modus === 'netz') {
    const entladenBis = sperreDarf ? maxEntladen : 0;
    const zuViel = w.akku > entladenBis + 100 || (!S.schutz && -w.akku > maxLaden + 100);
    S.zurueck = zuViel ? S.zurueck + 1 : 0;
    // Kleine Entladung unter 100 W trotz Verbot: Nur der sinkende Ladestand beweist sie. Auf den Wattwert ist dafür kein
    // Verlass: Ein kleiner Messfehler würde die Einspeisesperre immer wieder kurz aufheben.
    if (entladenBis > 0 || S.socRef === null || w.soc > S.socRef) S.socRef = w.soc;
    const gesunken = entladenBis === 0 && w.soc < S.socRef;
    const anlassWeg = S.schutz
      ? S.schutz.sperre !== sperre || Math.abs(S.schutz.soll - soll) > 100
        // Lädt der Akku wieder, höchstens alle 10 Minuten den Sollwert neu versuchen. Bei einer Sperre nie: Nimmt der
        // Akku doch zu wenig an, würde dabei kurz eingespeist.
        || (!sperre && w.akku < -100 && S.t - S.schutz.seit >= 600)
      : !sperreDarf;
    if (anlassWeg || S.zurueck >= 2 || gesunken) {
      if (S.zurueck >= 2 || gesunken) S.nurAkkuBis = S.t + 300;
      S.modus = 'akku'; S.schutz = null; S.u = w.akku; S.letzterSoll = null;
      S.ueber = 0; S.zurueck = 0; S.socRef = null; S.folgtNicht = 0;
    }
  } else {
    S.ueber = w.netzSumme < -(einspeiseGrenze + 100) ? S.ueber + 1 : 0;
  }
  if (S.modus === 'akku') {
    const voll = S.u <= -(maxLaden - 100) || S.folgtNicht >= 4;
    if (sperreDarf && S.t >= S.nurAkkuBis) {
      S.modus = 'netz'; S.schutz = null; S.zurueck = 0; S.socRef = w.soc;
    } else if ((S.ueber >= 2 && (sperre || voll)) || S.ueber >= 5) {
      S.modus = 'netz'; S.schutz = { soll, sperre, seit: S.t }; S.zurueck = 0; S.socRef = w.soc;
    }
  }

  let ziel;
  if (S.modus === 'netz') {
    S.u = w.akku; S.letzterSoll = null;
    ziel = { 1104: 2, 1105: 2, 1106: 0, 1109: 0, 1110: ug * 10, 1111: -Math.min(1200, Math.floor((einspeiseGrenze * 1000) / w.nenn)) };
  } else {
    // u = gewünschte Akkuleistung, + = Entladen. Netz + Akku aus demselben Messblock ist der Bedarf des Hauses ohne
    // Akku (Verbrauch − PV). Er hängt nicht davon ab, was der Akku gerade tut: Alte Messwerte schaukeln nichts auf,
    // ein neuer Sollwert wirkt sofort und genau. Der Trimm gleicht nur kleine, bleibende Abweichungen aus.
    const bedarf = w.netzSumme + w.akku;
    if (S.letzterSoll === null) { S.bedarf = bedarf; S.trimm = 0; S.sanft = 0; }
    else if (Math.abs(S.letzterSoll - soll) > 100 && S.t - S.tSprung >= 30) {
      // Falls Netz- und Akkuwert verschieden alt sind: nach einem Sprung kurz sanfter nachführen. Höchstens alle 30 s,
      // sonst käme der Regler bei ständig neuen Sollwerten nicht mehr hinterher.
      S.sanft = 3; S.tSprung = S.t;
    }
    S.letzterSoll = soll;
    S.folgtNicht = Math.abs(w.akku - S.u) > Math.max(500, w.nenn * 0.05) ? S.folgtNicht + 1 : 0;
    const fehler = w.netzSumme - soll;
    S.bedarf += (S.sanft > 0 ? 0.05 : 0.35) * (bedarf - S.bedarf);
    if (S.sanft > 0) S.sanft -= 1;
    else if (S.folgtNicht === 0 && Math.abs(fehler) > 25 && Math.abs(fehler) < 400) {
      // Hängt die Vorgabe schon an einem Deckel, nicht weiter in diese Richtung trimmen. Sonst fehlt der Trimm später
      // in der anderen Richtung und der Akku lädt zum Beispiel zu wenig.
      const roh = S.bedarf - soll + S.trimm;
      if (!(roh >= maxEntladen && fehler > 0) && !(roh <= -maxLaden && fehler < 0)) S.trimm = klemm(S.trimm + 0.05 * fehler, -300, 300);
    }
    // Netz steht auf genau 0/0/0 und das Ziel ist fast 0: passt schon, Vorgabe halten und Trimm abbauen. Sonst käme in
    // jedem Durchlauf derselbe Rest dazu, und bei toter Netzmessung liefe der Akku immer weiter. Lebt sie, ändert sich
    // der Wert bald wieder. Steht alles still, greift Regel c.
    if (S.netzGleich >= 2 && S.netzAlt === '0/0/0' && Math.abs(soll) <= 25 && S.folgtNicht === 0) { S.trimm *= 0.8; S.bedarf = S.u + soll - S.trimm; }
    S.u = S.bedarf - soll + S.trimm;
    // Akku kann nicht (BMS, voll, leer): Vorgabe nahe am Istwert halten, sonst springt er später auf volle Leistung.
    // Nicht, wenn er entgegen läuft: Das würde die Vorgabe umdrehen und die Prüfung oben täuschen.
    if (S.folgtNicht >= 4 && S.falsch === 0) S.u = klemm(S.u, w.akku - 1000, w.akku + 1000);
    S.u = klemm(S.u, -maxLaden, maxEntladen);
    const p = Math.trunc((S.u * 1000) / w.nenn);
    // Beim Entladen zusätzlich die Untergrenze im Deye selbst (1105 = 5, 1110).
    ziel = { 1104: 1, 1105: p > 0 ? 5 : 2, 1106: 0, 1109: p, 1110: ug * 10, 1111: 0 };
  }
  const anders = (von, bis) => {
    for (let r = von; r <= bis; r++) if (fern[r - 1100] !== u16(ziel[r])) return true;
    return false;
  };
  if (anders(1109, 1111)) schreib(1109, [ziel[1109], ziel[1110], ziel[1111]]);
  if (anders(1104, 1106)) schreib(1104, [ziel[1104], ziel[1105], ziel[1106]]);
  if (fern[15] !== 999) schreib(1115, [999]);
  S.inArbeit = { ...S.d, minSoc: ug, soll: lebt ? S.soll : null };
  // Zuletzt: Nur wenn alles davor geklappt hat, bleibt die Fernsteuerung an.
  schreib(1101, [WACHE], 'herz');
}

// ── DVhub (MQTT) ─────────────────────────────────────────────────────
// Jeder Wert trägt seine eigene Zeit: Ein neuer Befehl kurz nach dem Start verdrängt nie eine andere gemerkte Vorgabe.
// Was seit dem Start neu kam (S.lebend), gilt immer – auch wenn die Uhr nach dem Neustart nachgeht.
function uebernimm(inhalt, vomBroker) {
  let o;
  try { o = typeof inhalt === 'object' && !Buffer.isBuffer(inhalt) ? inhalt : JSON.parse(String(inhalt)); } catch (e) { return; }
  if (!o || !o.d || !o.ts) return;
  let anders = false;
  for (const m of ALLE) {
    const v = o.d[m.key]; const ts = Number(o.ts[m.key]) || 0;
    if (ts !== S.ts[m.key]) anders = true;
    if (typeof v === 'number' && v >= m.ab && v <= m.bis && ts > S.ts[m.key] && !S.lebend[m.key]) { S.d[m.key] = v; S.ts[m.key] = ts; }
  }
  // Der Broker kennt einen anderen Stand als wir: den zusammengeführten in beide Kopien schreiben. Nach der Datei
  // allein nicht – sie kann älter sein als der Stand auf dem Broker.
  if (vomBroker && anders) S.speichern = S.t + 2;
}
// Kurz verzögert (2 s): Direkt nach dem Start soll erst der gemerkte Stand ankommen, dann wird alles zusammen gespeichert.
function merke(key) {
  S.ts[key] = Math.max(Date.now(), S.ts[key] + 1);
  if (S.speichern === null) S.speichern = S.t + 2;
}
function anBroker() {
  S.tMerk = S.t;
  const inhalt = JSON.stringify({ d: S.d, ts: S.ts });
  out[1].push({ topic: MERK_TOPIC, payload: inhalt, qos: 1, retain: true });
  return inhalt;
}
function speichere() {
  S.speichern = null;
  out[3].push({ topic: 'datei', filename: `dvhub-deye-${E.portal}.json`, payload: anBroker() });
}

function vonDvhub() {
  const topic = String(msg.topic);
  const inhalt = Buffer.isBuffer(msg.payload) ? msg.payload.toString() : msg.payload;
  if (topic === MERK_TOPIC) { uebernimm(inhalt, true); return; }
  if (msg.retain) return; // alte, vom Broker wiederholte Befehle nie ausführen
  if (topic.startsWith(`R/${E.portal}/`)) {
    S.tDvhub = S.t;
    const pfad = topic.slice(E.portal.length + 3);
    sendeWerte(pfad === 'keepalive' ? undefined : pfad);
    return;
  }
  if (!topic.startsWith(`W/${E.portal}/${PFAD}`)) return;
  let wert;
  try { wert = typeof inhalt === 'string' ? JSON.parse(inhalt) : inhalt; } catch (e) { return; }
  if (wert && typeof wert === 'object') wert = wert.value;
  if (typeof wert !== 'number' || !Number.isFinite(wert)) return;
  S.tDvhub = S.t;
  const pfad = topic.slice(`W/${E.portal}/${PFAD}`.length);
  if (pfad === SOLLWERT) {
    if (Math.abs(wert) > 200000) return;
    S.soll = wert; S.tSoll = S.t;
  } else {
    const m = MERKEN[pfad];
    if (!m || wert < m.ab || wert > m.bis) return;
    // Der erste Befehl nach dem Start zählt auch mit gleichem Wert als neu. Sonst könnte ein älterer Stand vom Broker
    // ihn danach verdrängen. Wiederholungen werden nicht jedes Mal gespeichert.
    if (S.d[m.key] !== wert || !S.lebend[m.key]) { S.d[m.key] = wert; S.lebend[m.key] = true; merke(m.key); }
  }
}

// ── Status unter dem Baustein ────────────────────────────────────────
function status() {
  let fill = 'green'; let shape = 'dot'; let t;
  const w = frisch() ? S.w : null;
  const netz = w ? `Netz ${w.netzSumme} W, Akku ${w.soc} %` : '';
  const u = S.phase === 'an' && frisch() ? S.umgesetzt : null;
  if (!E.host) { fill = 'red'; t = 'Deye-Adresse eintragen'; }
  else if (!E.portal) { fill = 'red'; t = 'Portal-ID ungültig'; }
  else if (falscherEintrag) { fill = 'red'; t = `Steuerung aus: ${steuerbar()}`; }
  else if (!w) { fill = 'red'; shape = 'ring'; t = S.hinweis || 'Warte auf den Deye'; }
  else if (S.stoerung && E.steuern) { fill = 'red'; t = `Steuerung aus: ${S.stoerung.grund}`; }
  else if (S.t - S.tDvhub > DVHUB && S.phase !== 'an') { fill = 'yellow'; shape = 'ring'; t = `DVhub meldet sich nicht (MQTT prüfen) – ${netz}`; }
  else if (!E.steuern) { fill = 'blue'; t = `Nur Anzeige – ${netz}`; }
  else if (steuerbar()) { fill = 'red'; t = `Steuern nicht möglich: ${steuerbar()}`; }
  else if (S.schreibFehler >= 2) { fill = 'red'; t = `Schreibbefehle kommen beim Deye nicht an – ${netz}`; }
  else if (S.phase === 'pruefen') { fill = 'yellow'; t = `Prüfe den Watchdog im Deye – ${netz}`; }
  else if (S.phase === 'an' && !u) { fill = 'yellow'; t = `Vorgabe vom Deye noch nicht bestätigt – ${netz}`; }
  else if (S.phase === 'an') {
    const s = dvhubSteuert() ? `Sollwert ${S.soll} W` : 'DVhub fehlt, Sperre bleibt';
    t = `Steuert: ${gesperrt() ? 'Einspeisung gesperrt, ' : ''}${s} – ${netz}`;
  } else { fill = 'blue'; shape = 'ring'; t = `Deye regelt selbst (DVhub gibt nichts vor) – ${netz}`; }
  // Vor jeder Anzeige: Die Sperre gilt erst als aktiv, wenn der Deye sie bestätigt hat.
  if (gesperrt() && !(u && (u.einspeisenDc === 0 || u.sperreAc === 1))) {
    fill = 'red';
    t = `EINSPEISESPERRE NICHT AKTIV – ${t.replace('Steuert: Einspeisung gesperrt, ', 'Sperre wird übertragen, ')}`;
  }
  const jetzt = JSON.stringify([fill, shape, t]);
  if (jetzt === S.statusAlt) return;
  S.statusAlt = jetzt;
  out[4].push({ payload: { fill, shape, text: t } });
  if (fill === 'red') melde(t);
  else if (S.meldungAlt) { S.meldungAlt = ''; }
}

// ── Eingänge ─────────────────────────────────────────────────────────
// Zuerst bei JEDER Nachricht die vergangene Zeit zählen und einen abgelaufenen Auftrag verwerfen. Sonst könnte nach dem
// Schlafen eine alte Antwort vor dem ersten Takt ankommen und den alten Auftrag fortsetzen.
{
  const jetzt = Date.now();
  if (jetzt > S.uhr) { S.ms += jetzt - S.uhr; S.gezaehlt = true; }
  S.uhr = jetzt;
  if (msg.topic === 'tick') {
    if (!S.gezaehlt) S.ms += 1000; // Uhr steht oder wurde zurückgestellt: Der Takt zählt als eine Sekunde
    S.gezaehlt = false;
  }
  S.t += Math.floor(S.ms / 1000);
  S.ms %= 1000;
  if (S.akt && S.t - S.akt.t >= ANTWORT) abbruch('Deye antwortet nicht (Adresse, Port und Modbus-ID prüfen)', true);
}
if (msg.topic === 'start') {
  if (E.portal) {
    out[2].push({
      action: 'connect',
      broker: {
        broker: text('MQTT_IP', '127.0.0.1'), port: zahl('MQTT_PORT', 1883), force: true,
        clientid: `dvhub-deye-${E.portal}-${Math.random().toString(16).slice(2, 8)}`,
        username: text('MQTT_USER', ''), password: text('MQTT_PASS', ''),
      },
    });
    out[2].push({ action: 'subscribe', topic: [MERK_TOPIC, `R/${E.portal}/#`, `W/${E.portal}/#`].map((x) => ({ topic: x, qos: 0 })) });
    out[6].push({ topic: 'lesen', filename: `dvhub-deye-${E.portal}.json` });
  }
} else if (msg.topic === 'tick') {
  // Nach 30 s einmal nachziehen, falls der Broker leer war (neu aufgesetzt, ohne Speicher neu gestartet).
  if (S.t >= 30 && !S.nachgezogen) {
    S.nachgezogen = true;
    if (Object.values(S.ts).some((x) => x > 0)) S.speichern = S.t;
  }
  // Im Modus „Nur Anzeige“ gestartet: Damit ist ein gespeicherter Stopp bewusst zurückgenommen.
  if (!E.steuern && S.d.stopp === 1) { S.d.stopp = 0; S.lebend.stopp = true; merke('stopp'); }
  if (S.speichern !== null && S.t >= S.speichern) speichere();
  // Der Broker kann seine Kopie verlieren (Neustart ohne Speicher): alle 10 Minuten erneuern, ohne die Datei zu schreiben.
  else if (S.nachgezogen && S.t - S.tMerk >= 600 && Object.values(S.ts).some((x) => x > 0)) anBroker();
  if (E.host && E.portal && !S.lauf && S.t - S.tStart >= TAKT && S.t - S.tEnde >= 2) durchlauf();
  if (S.w && !frisch()) { S.w = null; sendeWerte(); }
} else if (msg.topic === 'tcp-fehler') {
  if (S.lauf) abbruch('Keine Verbindung zum Deye (Adresse und Port prüfen)', true);
} else if (msg.topic === 'datei-gelesen') {
  uebernimm(msg.payload);
} else if (msg.topic === 'tcp') {
  if (Buffer.isBuffer(msg.payload)) empfang(msg.payload);
} else {
  vonDvhub();
}
naechster();
status();
context.set('s', S);
return out;
