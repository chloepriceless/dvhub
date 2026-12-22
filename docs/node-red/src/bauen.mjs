// Baut docs/node-red/dvhub-deye.json aus kern.js: node docs/node-red/src/bauen.mjs [--pruefen]
// Nur eingebaute Node-RED-Bausteine, keine Zusatzpakete. Feste IDs, damit ein neuer Import den alten Flow ersetzen kann.
import fs from 'node:fs';
import { fileURLToPath } from 'node:url';

const hier = new URL('.', import.meta.url);
const ziel = fileURLToPath(new URL('../dvhub-deye.json', hier));

const SUB = 'dvhubdeye0000sub';
const id = (n) => `dvhubdeye000${n}`;
const beide = (t) => ({ de: t, 'en-US': t });
// Textfelder statt Zahlenfelder: Ein leeres Zahlenfeld gäbe Node-RED als 0 weiter, nicht als „leer“.
const feld = (name, label, value = '') => ({
  name, type: 'str', value, ui: { label: beide(label), type: 'input', opts: { types: ['str'] } },
});

const env = [
  feld('DEYE_IP', 'Deye-IP-Adresse'),
  feld('DEYE_PORT', 'Deye-Port', '502'),
  feld('DEYE_ID', 'Modbus-ID', '1'),
  {
    name: 'NETZMESSUNG', type: 'str', value: 'auto',
    ui: {
      label: beide('Netzmessung'), type: 'select',
      opts: { opts: [
        { l: beide('wie im Deye eingestellt (Standard)'), v: 'auto' },
        { l: beide('immer externer CT oder Zähler'), v: 'extern' },
      ] },
    },
  },
  {
    name: 'STEUERN', type: 'bool', value: 'false',
    ui: { label: beide('DVhub darf den Akku steuern'), type: 'checkbox' },
  },
  feld('MAX_LADEN_W', 'Max. Laden (W)'),
  feld('MAX_ENTLADEN_W', 'Max. Entladen (W)'),
  feld('MIN_SOC', 'Untergrenze (%)', '10'),
  feld('MAX_EINSPEISUNG_W', 'Max. Einspeisen (W)'),
  feld('MQTT_IP', 'MQTT-Adresse', '127.0.0.1'),
  feld('MQTT_PORT', 'MQTT-Port', '1883'),
  feld('MQTT_USER', 'MQTT-Benutzer'),
  {
    name: 'MQTT_PASS', type: 'cred',
    ui: { label: beide('MQTT-Passwort'), type: 'input', opts: { types: ['cred'] } },
  },
  feld('PORTAL_ID', 'Portal-ID', 'dvhub'),
];

const hilfe = `Verbindet einen 3-phasigen Deye-Hybrid-Wechselrichter über MQTT mit DVhub.

1. Doppelklick auf „DVhub ⇄ Deye“: Deye-IP-Adresse (das RS485-Gateway) und MQTT-Zugang eintragen, „Fertig“, dann „Übernahme“ (Deploy).
2. Unter dem Baustein steht, was gerade passiert. Zuerst ist nur die Anzeige an.
3. Stimmen die Werte, „DVhub darf den Akku steuern“ einschalten.

Beta: noch an keinem echten Deye getestet. Anleitung: docs/DEYE-NODERED-BRIDGE.md im DVhub-Projekt auf GitHub.`;

const kern = fs.readFileSync(new URL('kern.js', hier), 'utf8').trimEnd();
const innen = (n, type, x, y, rest) => ({ id: id(n), type, z: SUB, x, y, ...rest });
const thema = (n, name, x, y, topic) => innen(n, 'change', x, y, {
  name, rules: [{ t: 'set', p: 'topic', pt: 'msg', to: topic, tot: 'str' }],
  action: '', property: '', from: '', to: '', reg: false, wires: [[id('kern0')]],
});
const takt = (n, name, y, topic, repeat, once) => innen(n, 'inject', 130, y, {
  name, props: [{ p: 'topic', vt: 'str' }], repeat, crontab: '', once, onceDelay: '0.1', topic, wires: [[id('kern0')]],
});

const flow = [
  {
    id: SUB, type: 'subflow', name: 'DVhub ⇄ Deye', info: hilfe, category: 'DVhub', color: '#A6BBCF', icon: 'node-red/bridge.svg',
    in: [], out: [{ x: 780, y: 360, wires: [{ id: id('kern0'), port: 5 }] }],
    status: { x: 780, y: 320, wires: [{ id: id('kern0'), port: 4 }] }, env, meta: {},
  },
  takt('start', 'Start', 80, 'start', '', true),
  takt('takt0', 'Sekundentakt', 120, 'tick', '1', false),
  innen('kern0', 'function', 390, 200, {
    name: 'Kern', func: kern, outputs: 7, timeout: 0, noerr: 0, initialize: '', finalize: '', libs: [],
    wires: [[id('tcp00')], [id('mqout')], [id('mqin0')], [id('datw0')], [], [], [id('datr0')]],
  }),
  innen('tcp00', 'tcp request', 640, 80, {
    name: 'Deye (Modbus TCP)', server: '', port: '', out: 'sit', ret: 'buffer', splitc: ' ', newline: '', trim: false, tls: '',
    wires: [[id('kern0')]],
  }),
  innen('mqout', 'mqtt out', 630, 120, {
    name: 'an DVhub', topic: '', qos: '', retain: '', respTopic: '', contentType: '', userProps: '', correl: '', expiry: '',
    broker: id('brok0'), wires: [],
  }),
  innen('mqin0', 'mqtt in', 630, 160, {
    name: 'von DVhub', topic: '', qos: '0', datatype: 'utf8', broker: id('brok0'), nl: false, rap: true, rh: 0, inputs: 1,
    wires: [[id('kern0')]],
  }),
  innen('datw0', 'file', 630, 200, {
    name: 'Vorgaben merken', filename: 'filename', filenameType: 'msg', appendNewline: false, createDir: false,
    overwriteFile: 'true', encoding: 'utf8', wires: [[]],
  }),
  innen('datr0', 'file in', 630, 240, {
    name: 'Vorgaben lesen', filename: 'filename', filenameType: 'msg', format: 'utf8', chunk: false, sendError: false,
    encoding: 'utf8', allProps: false, wires: [[id('setr0')]],
  }),
  thema('setr0', 'gelesen', 830, 240, 'datei-gelesen'),
  innen('cattc', 'catch', 130, 320, { name: 'Verbindungsfehler', scope: [id('tcp00')], uncaught: false, wires: [[id('settc')]] }),
  thema('settc', 'melden', 330, 320, 'tcp-fehler'),
  // Fehlende Merkdatei (erster Start) oder gesperrter Ordner: Es bleibt die Kopie auf dem MQTT-Broker.
  innen('catda', 'catch', 130, 360, { name: 'ohne Merkdatei weiter', scope: [id('datw0'), id('datr0')], uncaught: false, wires: [[]] }),
  {
    id: id('brok0'), type: 'mqtt-broker', z: SUB, name: 'DVhub-MQTT', broker: '127.0.0.1', port: '1883', clientid: '',
    autoConnect: false, usetls: false, protocolVersion: '4', keepalive: '30', cleansession: true, autoUnsubscribe: true,
    birthTopic: '', birthQos: '0', birthRetain: 'false', birthPayload: '', birthMsg: {},
    closeTopic: '', closeQos: '0', closeRetain: 'false', closePayload: '', closeMsg: {},
    willTopic: '', willQos: '0', willRetain: 'false', willPayload: '', willMsg: {}, userProps: '', sessionExpiry: '',
  },
  { id: id('tab00'), type: 'tab', label: 'DVhub ⇄ Deye', disabled: false, info: hilfe },
  {
    id: id('info0'), type: 'comment', z: id('tab00'), name: 'Auf „DVhub ⇄ Deye“ doppelklicken, Daten eintragen, „Fertig“, dann „Übernahme“ (Deploy)',
    info: hilfe, x: 390, y: 80, wires: [],
  },
  { id: id('inst0'), type: `subflow:${SUB}`, z: id('tab00'), name: '', x: 180, y: 140, env: [], wires: [[id('debug')]] },
  {
    id: id('debug'), type: 'debug', z: id('tab00'), name: 'Meldungen', active: true, tosidebar: true, console: false,
    tostatus: false, complete: 'payload', targetType: 'msg', statusVal: '', statusType: 'auto', x: 430, y: 140, wires: [],
  },
];

const inhalt = `${JSON.stringify(flow, null, 2)}\n`;
if (process.argv.includes('--pruefen')) {
  if (fs.readFileSync(ziel, 'utf8') !== inhalt) { console.error('dvhub-deye.json passt nicht zu kern.js – neu bauen'); process.exit(1); }
} else fs.writeFileSync(ziel, inhalt);
