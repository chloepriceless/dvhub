// services/wallbox/victron-host.js — Mit welchem Herstellerprofil lässt sich die
// Victron-Wallbox steuern?
//
// DVhub spricht sie über das GX an (victron.host). Sie braucht deshalb ein
// Profil, bei dem victron.host ein GX sein kann: Victron, kein Hersteller,
// eigene Profile und bridge-mqtt (Venus-Schema, der Standard-Broker kann ein GX
// sein). Bei den übrigen mitgelieferten Profilen ist sie nicht steuerbar, auch
// bei dvhub-mqtt (Schema „dvhub“: victron.host ist dort nie der Broker).
// Mitgeliefert ist, was in hersteller/.shipped-hashes.json steht; eigene Profile
// im selben Ordner bleiben frei. Neue mitgelieferte zählen von selbst dazu.
import fs from 'node:fs';

const PROFILE_DIR = new URL('../../hersteller/', import.meta.url);

export const VICTRON_WALLBOX_BLOCKED_TEXT = 'Die Victron-Wallbox lässt sich mit diesem Wechselrichter nicht steuern – dafür muss als Hersteller Victron eingestellt sein. DVhub gibt ihr nichts vor, auch keine Leistungsgrenze. Die letzte Vorgabe kann dort noch gelten: Die Box lädt dann vielleicht weiter oder bleibt gedrosselt oder gestoppt. Bitte direkt an der Wallbox prüfen und umstellen.';

// Not-Halt und „Laden stoppen“: nichts gesendet, also kein Erfolg.
export const VICTRON_WALLBOX_UNTOUCHED_TEXT = 'DVhub kann die Victron-Wallbox mit diesem Wechselrichter nicht steuern und hat sie nicht angesprochen. Bitte direkt an der Wallbox prüfen und umstellen.';

/** Mitgelieferte Profile, mit denen sie nicht steuerbar ist; null = Liste fehlt, ist kaputt oder leer. */
export function unsupportedProfileIds(fsImpl = fs) {
  let files = [];
  try {
    files = Object.keys(JSON.parse(fsImpl.readFileSync(new URL('.shipped-hashes.json', PROFILE_DIR), 'utf8')).profiles)
      .filter((f) => f.endsWith('.json'));
  } catch { /* siehe unten */ }
  if (!files.length) return null;
  const ids = new Set();
  for (const f of files) {
    if (f === 'victron.json') continue;
    let v = null; // nicht lesbar: im Zweifel gesperrt
    try { v = JSON.parse(fsImpl.readFileSync(new URL(f, PROFILE_DIR), 'utf8'))?.victron; } catch { /* siehe oben */ }
    if (v?.transport !== 'mqtt' || v.mqtt?.schema === 'dvhub') ids.add(f.slice(0, -5));
  }
  return ids;
}

const UNSUPPORTED = unsupportedProfileIds();

/** false: nur Victron und kein Hersteller sind frei (server.js meldet es im Log). */
export const victronProfileListReadable = UNSUPPORTED !== null;

export function victronWallboxBlocked(cfg, unsupported = UNSUPPORTED) {
  const id = String(cfg?.manufacturer ?? '').trim().toLowerCase();
  if (!id || id === 'victron') return false;
  return unsupported ? unsupported.has(id) : true;
}
