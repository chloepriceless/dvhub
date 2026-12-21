// Ersatz für das npm-Modul multicast-dns im Vektor-Generator: sendet nichts ins Netz, spielt je Anfrage die Pakete aus
// globalThis.__mdnsScenario ab (nach der letzten Anfrage, asynchron wie echte Antworten).
import { EventEmitter } from 'node:events';
export default function factory() {
  const b = new EventEmitter();
  let n = 0;
  b.query = (q) => {
    n += 1;
    (globalThis.__mdnsQueries ||= []).push(q);
    const sc = globalThis.__mdnsScenario || {};
    if (n === 1) {
      setTimeout(() => {
        if (sc.error) { b.emit('error', new Error(sc.error)); return; }
        for (const p of sc.packets || []) b.emit('response', p);
      }, 5);
    }
  };
  b.destroy = () => { b.destroyed = true; };
  return b;
}
