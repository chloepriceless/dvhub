// Spion um HiGHS (Node-Referenz): Pfad zum echten Modul aus HIGHS_REAL (…/node_modules/highs/build/highs.mjs).
import { pathToFileURL } from 'node:url';
const real = await import(pathToFileURL(process.env.HIGHS_REAL).href);
export default async function factory(opts) {
  const s = await real.default(opts);
  return {
    solve(lp, o) {
      const entry = { lp, opts: o ?? null };
      (globalThis.__highsLog ??= []).push(entry);
      const r = s.solve(lp, o);
      entry.status = r.Status;
      entry.objective = r.ObjectiveValue ?? null;
      entry.columns = Object.fromEntries(Object.entries(r.Columns || {}).map(([k, c]) => [k, c.Primal]));
      return r;
    }
  };
}
