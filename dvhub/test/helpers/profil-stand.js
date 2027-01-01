// Welche Profildatei ein Test der Node-Engine lädt. Node ist nur noch Vergleichsmaßstab: Wo das ausgelieferte Profil
// inzwischen mehr kann als Node (Fronius: Ablaufzeit beim Zwangsladen), halten diese Tests den Node-Stand aus
// testdata/hersteller fest. Das ausgelieferte Profil prüfen fronius-profile und die Rust-Tests.
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const AUSGELIEFERT = path.join(HERE, '..', '..', 'hersteller');
const NODE_STAND = path.join(HERE, '..', '..', '..', 'testdata', 'hersteller');

export const profilPfad = (name) => path.join(name === 'fronius' ? NODE_STAND : AUSGELIEFERT, `${name}.json`);
