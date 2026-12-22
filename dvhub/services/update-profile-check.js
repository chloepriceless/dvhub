// services/update-profile-check.js — git-Box: Kennt der Zielstand das
// eingestellte Herstellerprofil? Für Pakete prüft das dvhub-release.cjs.
//
// Ein Stand kann nur mit einem Profil umgehen, das er kennt: Das sind die
// Profile, deren Datei er mitliefert. Der automatische Rückweg nach einem gescheiterten Update läuft
// nicht hierüber.
import path from 'node:path';

/**
 * Wirft mit code 'profile_unknown', wenn der Wechsel auf `ref` abgelehnt wird.
 * @param {object} p
 * @param {string} p.ref            Ziel (Tag, Commit, origin/main)
 * @param {(args:string[])=>Promise<{stdout:string}>} p.git  git im Repo-Ordner
 * @param {string} p.repoRoot
 * @param {string} p.appDir
 * @param {{broken?:boolean, rawConfig?:object}|null} p.loadedConfig  zuletzt geladene Config
 */
export async function assertTargetKnowsProfile({ ref, git, repoRoot, appDir, loadedConfig }) {
  const unreadable = !loadedConfig || loadedConfig.broken === true;
  const id = unreadable ? null : String(loadedConfig.rawConfig?.manufacturer ?? '').trim().toLowerCase() || 'victron';
  if (id === 'victron') return;
  const dir = [...path.relative(repoRoot, appDir).split(path.sep).filter(Boolean), 'hersteller'].join('/');
  // true = liefert das Profil mit, false = sicher nicht, null = unklar
  const ships = async (rev) => {
    try {
      const { stdout } = await git(['ls-tree', '--name-only', rev, '--', `${dir}/`]);
      const files = String(stdout).split('\n').map((f) => f.trim());
      if (files.includes(`${dir}/${id}.json`)) return true;
      return files.includes(`${dir}/victron.json`) ? false : null;
    } catch { return null; }
  };
  const refuse = (message) => { const e = new Error(message); e.code = 'profile_unknown'; throw e; };
  if (id) {
    const target = await ships(ref);
    if (target === true) return;
    if (target === false && await ships('HEAD') === true) {
      refuse(`profile_unknown: ${ref} kennt das eingestellte Herstellerprofil „${id}“ nicht — Wechsel abgelehnt`);
    }
  }
  // Eigenes Profil oder unklar: nur ein Stand, der den laufenden sicher enthält.
  try { await git(['merge-base', '--is-ancestor', 'HEAD', ref]); } catch {
    refuse(`profile_unknown: Es ist nicht sicher, ob ${ref} das eingestellte Herstellerprofil kennt — Wechsel abgelehnt`);
  }
}
