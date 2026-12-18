import json, sys
c = json.load(open('raw2.json')); lan = json.load(open('lan.json'))
SKIP_LINES = {('routes-api.js', 1768), ('routes-api.js', 1769), ('routes-api.js', 3491), ('routes-api.js', 3581),
              ('routes-api.js', 4462), ('routes/config-routes.js', 115), ('routes-api.js', 3577)}
PKG = [  # längstes Präfix zuerst ausgewertet
 ('/api/status','P15'),('/api/config','P15'),('/api/admin/backfill','P12'),('/api/admin/accuracy-backfill','P13'),('/api/admin','P15'),
 ('/api/setup','P15'),('/api/metrics','P15'),('/api/log','P15'),('/api/keepalive','P15'),('/api/integrations/notification-providers','P16'),
 ('/api/integrations/uptime-kuma','P16'),('/api/integrations/dveos','P09'),('/api/integrations','P15'),('/api/integration/eos','P09'),
 ('/api/integration/emhass','P09'),('/api/integration/evcc/eos','P09'),('/api/integration','P15'),('/api/discovery','P15'),('/api/input','P15'),
 ('/api/schedule','P02'),('/api/control','P02'),('/api/battery/grid-share','P04'),('/api/battery','P02'),('/api/curtailment','P02'),
 ('/api/feed-in-cap','P03'),('/api/p14a','P04'),('/api/meter','P04'),('/api/victron','P05'),('/api/telemetry','P05'),('/api/sungrow','P07'),
 ('/api/devices','P08'),('/api/vehicle-evcc','P08'),('/api/ocpp','P08'),('/api/eos','P09'),('/api/optimizer','P09'),
 ('/api/forecast/inspector/eos','P09'),('/api/forecast/inspector/optimizer-cold','P09'),('/api/forecast','P13'),('/api/ev','P10'),
 ('/api/db','P11'),('/api/storage','P11'),('/api/history','P12'),('/api/pv-strings','P12'),('/api/costs','P12'),('/api/eeg','P12'),
 ('/api/inverter-efficiency','P12'),('/api/epex','P14'),('/api/price','P14'),('/api/tariff-provider','P14'),('/api/luox','P14'),
 ('/api/license','P16'),('/api/support','P16'),('/api/installer','P16'),('/api/vpn','P16'),('/api/notifications','P16'),
 ('/api/datenspende','P16'),('/api/ortsnetz','P16'),('/api/mobile-link','P17'),('/api/family','P17'),('/family','P17'),('/api/eebus','P18'),
 ('/dv/','P18'),('/healthz','P15'),('/health','P15'),('/integrations','P15'),('/api-docs','P15'),('/openapi.json','P15'),('/','P15'),
]
def pkg(path):
    best = None
    for pre, p in PKG:
        if (path == pre or path.startswith(pre if pre.endswith('/') else pre + '/') or (pre != '/' and path.startswith(pre) and pre.endswith('/'))):
            if best is None or len(pre) > len(best[0]): best = (pre, p)
    if path in ('/family.html',): return 'P17'
    if path == '/': return 'P15'
    if best is None: sys.exit('kein Paket: ' + path)
    return best[1]
SAFE = set(lan['safe']); GROUPS = lan['groups']
def lan_group(method, path, match):
    if method != 'GET': return None
    if match == 'prefix' and path in ('/api/devices/', '/api/history/viz/'): return 'integrations' if 'devices' in path else 'history'
    if path in SAFE or path.startswith('/api/devices/') or path.startswith('/api/history/viz/'):
        if path in GROUPS: return GROUPS[path]
        if path.startswith('/api/devices/'): return 'integrations'
        if path.startswith('/api/history/viz/'): return 'history'
        return 'status'
    return None
CUSTOMER_INSTALLER = {'/api/installer/list','/api/installer/confirm','/api/installer/revoke','/api/installer/settings',
                      '/api/installer/client/pair','/api/installer/client/status','/api/installer/client/disconnect'}
def auth(path, x):
    if path in ('/healthz', '/', '/health'): return 'Public'
    if path in ('/api/setup/state', '/api/setup/complete'): return 'Bootstrap'
    if path == '/api/input/push': return 'PushKey'
    if path.startswith('/api/installer'):
        return 'LanOrToken' if path in CUSTOMER_INSTALLER else 'Installer'
    if path in lan['bearer']: return 'TokenOnly'
    if path in ('/api/eos/restart-request', '/api/eos/solution-ready'): return 'Loopback'
    if path in lan['refused']: return 'ServiceAction'
    if x['uiToken']: return 'UiToken'
    return 'LanOrToken'
routes = {}
notes = []
for x in c:
    if (x['file'], x['line']) in SKIP_LINES: continue
    if x['hasInner'] and not x['methods']: continue
    methods = [m for m in x['methods'] if not m.startswith('!')]
    if not methods:
        if any('/api/mobile-link/*' == a for a in x['anc']): methods = ['POST']   # nach `if (req.method !== 'POST') return 405`
        elif x['exact'] and x['exact'][0].startswith('/api-docs') or '/openapi.json' in x['exact']: methods = ['GET']
        else: notes.append(('ohne Methode', x['file'], x['line'], x['exact'], x['prefix'])); methods = ['*']
    for p in x['exact']:
        for m in methods:
            routes.setdefault((m, p, 'exact'), []).append(x)
    for p in x['prefix']:
        for m in methods:
            routes.setdefault((m, p, 'prefix'), []).append(x)
out = []
for (m, p, match), xs in sorted(routes.items(), key=lambda k: (k[0][1], k[0][0])):
    pro = sorted({f for x in xs for f in x['pro']})
    a = auth(p, xs[0] if len(xs) == 1 else {**xs[0], 'uiToken': any(y['uiToken'] for y in xs)})
    out.append({'method': m, 'path': p, 'match': match, 'auth': a, 'lanGroup': lan_group(m, p, match), 'pro': pro[0] if len(pro) == 1 else (pro or None),
                'package': pkg(p), 'node': [f"{y['file']}:{y['line']}" for y in xs]})
# Ergänzungen außerhalb der Routen-Dateien
out.append({'method': 'GET', 'path': '/api/mobile-link/ws', 'match': 'exact', 'auth': 'Public', 'lanGroup': None, 'pro': None,
            'package': 'P17', 'node': ['server.js:3086'],
            'note': 'WebSocket-Upgrade (server.js on("upgrade") vor der Auth-Kette), Prüfung im Dienst: Relay-Kryptografie (Ticket + Signatur bzw. Kopplungs-Token), WUNSCH-P17-1'})
# Pro je Ansicht (WUNSCH-P12-4): Node sperrt nur week/month/year/all (HISTORY_PREMIUM_VIEWS), die Sperre steht im Handler.
for o in out:
    if o['method'] == 'GET' and o['path'] in ('/api/history/summary', '/api/history/viz/', '/api/history/export'):
        o['proViews'] = {'feature': o['pro'], 'views': ['week', 'month', 'year', 'all']}
        o['pro'] = None
for o in out:
    if isinstance(o['pro'], list): notes.append(('mehrere Pro-Merkmale', o['path'], o['pro']))
json.dump({'out': out, 'notes': notes}, open('routes-built.json', 'w'), indent=1, ensure_ascii=False)
print(len(out), 'Routen'); [print(n) for n in notes]
from collections import Counter
print(Counter(o['package'] for o in out)); print(Counter(o['auth'] for o in out))
print([ (o['method'],o['path'],o['node']) for o in out if len(o['node'])>1])
