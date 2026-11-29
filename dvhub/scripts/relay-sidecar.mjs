#!/usr/bin/env node
// scripts/relay-sidecar.mjs — schreibt Dateien in support/ (services/relay-sidecar.js).
//
// Aufrufer: support-provision.sh, docker-entrypoint.sh und DVhub selbst
// (services/support-tunnel.js), unter Linux immer über
//   flock -n <support-ordner> node relay-sidecar.mjs …
// (BusyBox kennt kein -w; die Aufrufer wiederholen bei belegter Sperre, Exit 1.)
// Die Sperre liegt auf dem ORDNER: keine Sperrdatei (geht auch bei voller
// Platte), und der Kernel gibt sie nach einem Absturz von selbst frei. Dieses
// Programm erbt sie — sie gilt, bis es fertig ist.
//
//   ensure <relay.json> <host> <port> <user>   Relay-Angaben sicherstellen
//   ports  <relay.json> <shellPort> <webPort>  zugeteilte Ports übernehmen
//   put    <datei> <rechte, z. B. 600>         Inhalt von stdin
//
// Ausgabe: eine Zeile JSON, nur feste Codes, keine Pfade. Exit 0 = in Ordnung,
// 3 = nicht geschrieben, 2 = falscher Aufruf.
import fs from 'node:fs';
import { assignRelayFilePorts, ensureRelayFile, putFileIfChanged } from '../services/relay-sidecar.js';

const [cmd, file, ...args] = process.argv.slice(2);
let result;
try {
  if (cmd === 'ensure' && file && args.length === 3) {
    result = ensureRelayFile(file, { host: args[0], port: Number(args[1]), user: args[2] });
  } else if (cmd === 'ports' && file && args.length === 2) {
    result = assignRelayFilePorts(file, { shellPort: args[0], webPort: args[1] });
  } else if (cmd === 'put' && file && args.length === 1 && /^[0-7]{3}$/.test(args[0])) {
    result = putFileIfChanged(file, fs.readFileSync(0, 'utf8'), parseInt(args[0], 8));
  } else {
    process.stderr.write('Aufruf: relay-sidecar.mjs ensure|ports|put …\n');
    process.exit(2);
  }
} catch {
  result = { ok: false, error: 'helper_failed', detail: 'unknown' };
}
process.stdout.write(`${JSON.stringify(result)}\n`);
process.exitCode = result.ok ? 0 : 3;
