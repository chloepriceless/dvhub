// M30: gestellte Uhren für einen Prozess — Wanduhr (Date.now) und Laufzeit seit Systemstart (/proc/uptime, boot_id).
// So prüfen die Tests auf macOS (ohne /proc) und Linux dasselbe. Im Testprozess über setClock(), im Kindprozess (echte
// Skripte) als `node --import` mit M30_WALL_MS, M30_BOOT_MS, M30_BOOT_ID. M30_BOOT_MS=none: /proc nicht lesbar.
import fs from 'node:fs';

const realRead = fs.readFileSync;
const realNow = Date.now;
let boot = null; // null = echtes /proc, { none: true } = nicht lesbar, { bootMs, bootId }
// E3 a: gestellte Prozesse (/proc/<pid>/stat und status). null = echtes /proc; sonst { [pid]: { start, uid } }, ein
// fehlender Eintrag ist ein beendeter Prozess. Im Kindprozess über M30_PROC (JSON).
let procs = null;
const PROC_RE = /^\/proc\/(\d+)\/(stat|status)$/;

fs.readFileSync = function readFileSync(p, ...rest) {
  const m = procs && typeof p === 'string' ? PROC_RE.exec(p) : null;
  if (m) {
    const pr = procs[m[1]];
    if (!pr) throw Object.assign(new Error(`ENOENT: ${p}`), { code: 'ENOENT' });
    // Feld 3 Zustand, Feld 22 Startzeit (wie im Kernel; der Name in Klammern enthält ein Leerzeichen).
    return m[2] === 'stat'
      ? `${m[1]} (node m30) ${pr.state ?? 'S'} ${Array.from({ length: 18 }, () => '0').join(' ')} ${pr.start} 0 0\n`
      : `Name:\tnode\nUid:\t${pr.uid}\t${pr.uid}\t${pr.uid}\t${pr.uid}\n`;
  }
  if (boot && (p === '/proc/uptime' || p === '/proc/sys/kernel/random/boot_id')) {
    if (boot.none) throw Object.assign(new Error(`ENOENT: ${p}`), { code: 'ENOENT' });
    return p === '/proc/uptime' ? `${(boot.bootMs / 1000).toFixed(2)} 0.00\n` : `${boot.bootId}\n`;
  }
  return realRead.call(this, p, ...rest);
};

export function setBoot(b) { boot = b; }
export function setProcs(p) { procs = p; }

if (process.env.M30_BOOT_MS) {
  boot = process.env.M30_BOOT_MS === 'none' ? { none: true } : { bootMs: Number(process.env.M30_BOOT_MS), bootId: process.env.M30_BOOT_ID };
}
if (process.env.M30_PROC) procs = JSON.parse(process.env.M30_PROC);
if (process.env.M30_WALL_MS) {
  const offset = Number(process.env.M30_WALL_MS) - realNow();
  Date.now = () => realNow() + offset;
}
