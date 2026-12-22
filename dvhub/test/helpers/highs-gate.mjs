// Ersatz für `import('highs')` in Tests: der ECHTE HiGHS, aber der Test kann das Laden anhalten oder scheitern lassen
// und sieht jeden solve()-Aufruf. Gesteuert über globalThis.__highsGate = { onLoad, onSolve }.
import { createRequire } from 'node:module';

const realHighs = createRequire(import.meta.url)('highs');

export default async function gatedHighs(...args) {
  await globalThis.__highsGate?.onLoad?.();
  const solver = await realHighs(...args);
  const solve = solver.solve.bind(solver);
  return { ...solver, solve: (lp, ...rest) => { globalThis.__highsGate?.onSolve?.(lp); return solve(lp, ...rest); } };
}
