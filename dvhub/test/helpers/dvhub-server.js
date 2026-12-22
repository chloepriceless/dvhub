// test/helpers/dvhub-server.js — ein echtes DVhub (server.js) für E2E-Tests starten, nur auf localhost erreichbar.
// Jeder Test, der server.js startet, nimmt diesen Helfer (test/e2e-nur-localhost.test.js prüft das).

import { spawn } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HELPERS = path.dirname(fileURLToPath(import.meta.url));
export const DVHUB_DIR = path.resolve(HELPERS, '..', '..');
export const PRELOAD = path.join(HELPERS, 'nur-localhost.cjs');

/**
 * Umgebung, mit der ein Node-Prozess und seine Kindprozesse nur auf localhost lauschen. Vorhandene NODE_OPTIONS bleiben
 * erhalten; der Pfad steht in Anführungszeichen (Leerzeichen im Ordnernamen).
 */
export function localhostOnlyEnv(env = process.env) {
  const preload = `--require ${JSON.stringify(PRELOAD)}`;
  const options = String(env.NODE_OPTIONS || '').trim();
  return {
    ...env,
    NODE_OPTIONS: options.includes(preload) ? options : [preload, options].filter(Boolean).join(' '),
    DVHUB_TEST_NUR_LOCALHOST: '1',
  };
}

/** Wie spawn(process.execPath, ['server.js'], { cwd: DVHUB_DIR, env, stdio }), nur mit dem Preload. */
export function spawnDvhub({ env = process.env, stdio } = {}) {
  return spawn(process.execPath, ['server.js'], { cwd: DVHUB_DIR, env: localhostOnlyEnv(env), stdio });
}
