"""Kürzt die Host-Spur (Hook-Vektoren `createBatteryActuatorHost` @84694cce) für den Rust-Abspieltest.

Aufnahme: tools/node-vectors/hook/run.mjs mit modules.json nur `services/inverter/battery-actuator-host.js`
(+ read-only-guard.js ambient), `--ref 84694cce --nur test/battery-actuator-orphan.test.js,
test/battery-actuators-vendors.test.js,test/solis-battery-actuator.test.js`.

Gekürzt wird nur Doppeltes: `getCfg` liefert je Sitzung genau eine Config (geprüft) → einmal als `cfg`; die Uhr
nur als erster Wert je Ereignis. Alles andere (Lesen, Tor, Meldungen, Ergebnisse) bleibt wörtlich.

Aufruf: python3 -I host-spur-kuerzen.py <vektoren.jsonl> <ausgabe.jsonl>
"""
import json
import sys

src, out = sys.argv[1], sys.argv[2]
rows = []
for line in open(src, encoding='utf-8'):
    v = json.loads(line)
    cfgs = []
    events = []
    for e in v.get('events', []):
        ext = []
        now = mono = None
        for x in e.get('ext', []):
            k = x.get('cb') or x.get('clock') or x.get('call')
            if k == '0.getCfg':
                s = json.dumps(x['result'], sort_keys=True)
                if s not in cfgs:
                    cfgs.append(s)
                continue
            if k == 'Date.now':
                now = x['result'] if now is None else now
                continue
            if k in ('performance.now', '0.monoNow'):
                mono = x['result'] if mono is None else mono
                continue
            ext.append({kk: x[kk] for kk in ('cb', 'call', 'args', 'result', 'throws') if kk in x})
        ev = {kk: e[kk] for kk in ('i', 'm', 'args', 'result', 'throws', 'async') if kk in e}
        ev['now'] = now
        ev['mono'] = mono
        ev['ext'] = ext
        events.append(ev)
    if len(cfgs) > 1:
        raise SystemExit(f"{v['src']}: {len(cfgs)} verschiedene Configs – Kürzung nicht zulässig")
    a0 = dict(v['args'][0])
    rows.append({
        'src': v['src'],
        'cfg': json.loads(cfgs[0]) if cfgs else None,
        'state': a0.get('state'),
        'transport': {k: a0['transport'][k] for k in a0.get('transport', {}) if not isinstance(a0['transport'][k], dict) or '$cb' not in a0['transport'][k]},
        'hasDeviceGate': 'deviceGate' in a0,
        'hasStatePath': 'statePathFor' in a0,
        'events': events,
        'notes': v.get('notes'),
    })
with open(out, 'w', encoding='utf-8') as f:
    for r in rows:
        f.write(json.dumps(r, sort_keys=True, ensure_ascii=False) + '\n')
print(len(rows), 'Sitzungen')
