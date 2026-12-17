// Einstieg des Golden-Vektor-Hooks: node --import <dieser Pfad> (oder NODE_OPTIONS="--import=…").
//
// Umgebung:
//   DVHUB_VEC_DVHUB      Pflicht: DVhub-Ordner des gepinnten Stands (…/dvhub), relativ dazu stehen die Modul-Kennungen
//   DVHUB_VEC_RAW        Ordner für die Rohdateien je Prozess (ohne: nichts schreiben)
//   DVHUB_VEC_MODULES    Modulliste (Vorgabe: modules.json neben dieser Datei)
//   DVHUB_VEC_SCOPE      `test` (Vorgabe): nur Prozesse, deren Einstieg unter <dvhub>/test/ liegt (Testdateien,
//                        Test-Helfer). Server-/Worker-Prozesse, die Tests selbst starten, bleiben ohne Hook — sonst
//                        starten sie langsamer und reißen knappe Zeitlimits (runtime-process-boundary: 2 s bis bereit).
//                        `alle`: jeder Prozess (Selbstprüfung).
//   DVHUB_VEC_MAX        N: höchstens N reine (und N/4 unreine) Vektoren je Funktion und Prozess (Vorgabe 200)
//   DVHUB_VEC_MAX_BYTES  größte Vektorzeile in Bytes (Vorgabe 262144), DVHUB_VEC_MAX_EVENTS Ereignisse je Sitzung (400)

import fs from 'node:fs';
import { register } from 'node:module';
import path from 'node:path';

function active(dvhubDir) {
  if (process.env.DVHUB_VEC_SCOPE === 'alle') return true;
  const entry = process.argv[1];
  if (!entry) return false;
  try {
    const rel = path.relative(fs.realpathSync(path.join(dvhubDir, 'test')), fs.realpathSync(entry));
    return rel !== '' && !rel.startsWith('..') && !path.isAbsolute(rel);
  } catch {
    return false;
  }
}

const dvhubDir = process.env.DVHUB_VEC_DVHUB;
if (dvhubDir && active(dvhubDir)) {
  const { configureModules, installProbes } = await import('./runtime.mjs');
  const listPath = process.env.DVHUB_VEC_MODULES || new URL('./modules.json', import.meta.url);
  const conf = JSON.parse(fs.readFileSync(listPath, 'utf8'));
  configureModules(conf.modules);
  installProbes();
  register('./loader.mjs', import.meta.url, {
    data: {
      dvhubDir,
      // acorn aus node_modules des DVhub-Stands (Selbstprüfung: anderer Ordner über DVHUB_VEC_ACORN_FROM)
      acornFrom: process.env.DVHUB_VEC_ACORN_FROM || dvhubDir,
      modules: conf.modules.map((m) => m.id),
      // Ausgenommene Exporte werden gar nicht umhüllt: Ihre Identität bleibt die des Originals (mono-clock.js
      // vergleicht monoNow per ===; eine Hülle wäre ein anderes Funktionsobjekt und machte Tests rot).
      exclude: Object.fromEntries(conf.modules.map((m) => [m.id, m.exclude || []])),
      runtimeUrl: new URL('./runtime.mjs', import.meta.url).href,
    },
  });
}
