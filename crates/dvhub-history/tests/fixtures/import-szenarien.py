# Erzeugt synthetische Import-Szenarien (keine echten Daten).
import json, math, sys
from datetime import datetime, timezone
def ms(s): return int(datetime.fromisoformat(s.replace('Z','+00:00')).timestamp()*1000)
def series(t0, step_s, n, f, extra=None):
    out=[]
    for i in range(n):
        row=[t0+i*step_s*1000, f(i)]
        if extra: row+=extra(i)
        out.append(row)
    return out
def r3(x): return round(x,3)

def venus_full(t0, step, n):
    return {
      "Pdc": series(t0,step,n,lambda i: r3(1200+300*math.sin(i))),
      "Pac": series(t0,step,n,lambda i: r3(800+50*i)),
      "bs": series(t0,step,n,lambda i: 40+i),
      "tsT": series(t0,step,n,lambda i: 21.5+i*0.1, lambda i:[20+i*0.1, 23+i*0.1]),
      "solar_yield": series(t0,step,n,lambda i: r3(2100+120*i)),
      "consumption": series(t0,step,n,lambda i: r3(1500+80*math.cos(i))),
      "from_to_grid": series(t0,step,n,lambda i: (-1 if i%3==0 else 1)*r3(400+37*i)),
      "ac_loads": series(t0,step,n,lambda i: 999),
      "consumption_input": series(t0,step,n,lambda i: 10*i),
    }
def energy(t0, step, n, codes, scale=1.0):
    return {c: series(t0,step,n,lambda i,k=k: r3(scale*(0.05+0.013*k+0.007*i)*(-1 if c=='Pb' and i%2 else 1))) for k,c in enumerate(codes)}

def stats(records): return {"success": True, "records": records}
def ok(match, body): return {"match": match, "status": 200, "body": body}

S=[]
cfg_ok={"historyImport":{"enabled":True,"vrmPortalId":"123456","vrmToken":"tok-test","provider":"vrm"}}

# A: 15 min, alles mit Ankern
t0=ms("2026-11-10T10:00:00Z")
A={"venus":venus_full(t0,900,8),"consumption":energy(t0,900,8,["Pc","Pb","Gc","Gb","Bc","Bg","Gs"]),"kwh":energy(t0,900,8,["Pc","Pb","Gc","Pg","Bc","Bg"])}
S.append({"name":"import_15min_anker","now":"2026-11-11T08:00:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"importFromConfiguredSource","start":"2026-11-10T10:03:00Z","end":"2026-11-10T11:50:00Z","interval":"15mins"},
  "bounds":{"earliest":None,"latest":None},"missing":[],
  "fetch":[ok("type=venus&",stats(A["venus"])),ok("type=consumption&",stats(A["consumption"])),ok("type=kwh&",stats(A["kwh"]))]})

# B: Stunden, ohne Anker (Ableitung), unregelmäßig, Bereichsende kürzt
t1=ms("2026-11-10T00:00:00Z")
B={"venus":{"Pdc":[[t1+i*3600000+(i%2)*600000, 500+i*10] for i in range(6)],"bs":series(t1,3600,6,lambda i:50-i)},
   "consumption":energy(t1,3600,6,["Pc","Gc","Bc","Gb"],4),
   "kwh":energy(t1,3600,6,["Pb","Pg"],4)}
S.append({"name":"import_stunden_ohne_anker","now":"2026-11-11T08:00:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"importFromConfiguredSource","start":"2026-11-10T00:00:00Z","end":"2026-11-10T04:30:00Z","interval":"hours"},
  "bounds":{"earliest":None,"latest":None},"missing":[],
  "fetch":[ok("type=venus&",stats(B["venus"])),ok("type=consumption&",stats(B["consumption"])),ok("type=kwh&",stats(B["kwh"]))]})

# C: Tage über die Zeitumstellung (lokale Mitternacht), Preis-Nachfüllen mit Lücken
days=[ms("2026-10-23T22:00:00Z"),ms("2026-10-24T22:00:00Z"),ms("2026-10-25T23:00:00Z")]
C={"venus":{"Pac":[[d,300+i] for i,d in enumerate(days)]},"consumption":{"Pc":[[d,5.5+i] for i,d in enumerate(days)],"Gc":[[d,2.25*i] for i,d in enumerate(days)]},"kwh":{}}
hours=[ms("2026-10-24T22:00:00Z")+i*3600000 for i in range(4)]
S.append({"name":"import_tage_dst_mit_preisen","now":"2026-10-27T08:00:00Z","telemetry":cfg_ok,"epex":{"priceApiUrl":"https://preise.example.invalid/"},
  "call":{"fn":"importFromConfiguredSource","start":"2026-10-23T22:00:00Z","end":"2026-10-26T23:00:00Z","interval":"days"},
  "bounds":{"earliest":"2026-10-01T00:00:00.000Z","latest":"2026-10-26T22:45:00.000Z"},
  "missing":["2026-10-24T22:00:00.000Z","2026-10-24T22:15:00.000Z","2026-10-24T23:30:00.000Z","2026-10-25T23:00:00.000Z"],
  "fetch":[ok("type=venus&",stats(C["venus"])),ok("type=consumption&",stats(C["consumption"])),ok("type=kwh&",stats(C["kwh"])),
           ok("preise.example.invalid",{"data":[]}),
           {"match":"energy-charts","status":429,"body":{}},
           ok("energy-charts",{"unix_seconds":[h//1000 for h in hours]+[ms("2026-10-25T23:00:00Z")//1000, ms("2026-10-25T23:15:00Z")//1000],"price":[81.2,None,77.7,"70.1",90,91.5]})]})

# D: Fehler – 503 dreimal (Wiederholung), dann aufgeben
S.append({"name":"import_vrm_503","now":"2026-11-11T08:00:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"importFromConfiguredSource","start":"2026-11-10T10:00:00Z","end":"2026-11-10T11:00:00Z","interval":"15mins"},
  "bounds":{"earliest":None,"latest":None},"missing":[],
  "fetch":[{"match":"type=venus&","status":503,"body":{}}]*3})
S.append({"name":"import_vrm_404","now":"2026-11-11T08:00:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"importFromConfiguredSource","start":"2026-11-10T10:00:00Z","end":"2026-11-10T11:00:00Z"},
  "bounds":{"earliest":None,"latest":None},"missing":[],
  "fetch":[{"match":"type=venus&","status":404,"body":{}}]})
S.append({"name":"import_netzfehler_dann_ok","now":"2026-11-11T08:00:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"importFromConfiguredSource","start":"2026-11-10T10:00:00Z","end":"2026-11-10T10:30:00Z","interval":"15mins"},
  "bounds":{"earliest":None,"latest":None},"missing":[],
  "fetch":[{"match":"type=venus&","fail":{"code":"ECONNRESET","message":"fetch failed"}},ok("type=venus&",stats({"bs":[[ms("2026-11-10T10:00:00Z"),55]]})),ok("type=consumption&",stats({})),ok("type=kwh&",{"records":None})]})
S.append({"name":"import_leer","now":"2026-11-11T08:00:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"importFromConfiguredSource","start":"2026-11-10T10:00:00Z","end":"2026-11-10T10:30:00Z","interval":"weird"},
  "bounds":{"earliest":None,"latest":None},"missing":[],
  "fetch":[ok("type=venus&",stats({})),ok("type=consumption&",stats({})),ok("type=kwh&",stats({}))]})
for name,tel,call in [("pruef_aus",{"historyImport":{"enabled":False,"vrmPortalId":"1","vrmToken":"t"}},{"fn":"importFromConfiguredSource","start":"a","end":"b"}),
                      ("pruef_nicht_bereit",{"historyImport":{"enabled":True,"vrmPortalId":"","vrmToken":"t"}},{"fn":"importFromConfiguredSource","start":"a","end":"b"}),
                      ("pruef_ohne_bereich",cfg_ok,{"fn":"importFromConfiguredSource","start":None,"end":"2026-11-10T10:00:00Z"}),
                      ("pruef_ohne_konfig",{},{"fn":"backfill","mode":"gap"})]:
    S.append({"name":name,"now":"2026-11-11T08:00:00Z","telemetry":tel,"epex":{},"call":call,"bounds":{"earliest":None,"latest":None},"missing":[],"fetch":[]})

# E: importSamples
S.append({"name":"proben","now":"2026-11-11T08:00:00Z","telemetry":{},"epex":{},
  "call":{"fn":"importSamples","provider":"csv","requestedFrom":"2026-11-01T00:00:00Z","requestedTo":None,"sourceAccount":"acc",
          "rows":[{"seriesKey":"pv_total_w","ts":"2026-11-01T00:00:00Z","value":12.5},{"seriesKey":"","ts":1,"value":1},{"seriesKey":"x","ts":None,"value":1},
                  {"seriesKey":"load_power_w","ts":1762000000000,"value":"7","unit":"W","resolutionSeconds":900,"scope":"live","meta":{"a":1}},None,{"seriesKey":"y","ts":0,"value":0,"resolutionSeconds":0,"meta":0}]},
  "bounds":{"earliest":None,"latest":None},"missing":[],"fetch":[]})
S.append({"name":"proben_leer","now":"2026-11-11T08:00:00Z","telemetry":{},"epex":{},
  "call":{"fn":"importSamples","provider":"vrm","rows":[{"seriesKey":"a"}]},"bounds":{"earliest":None,"latest":None},"missing":[],"fetch":[]})

# F: Lücken-Nachimport (7 Tage, 1-Tages-Fenster, Abdeckung, leere Fenster)
gapv=lambda d: stats({"Pdc":[[ms(d),700]]})
fetch=[]
for day in ["2026-11-04","2026-11-05","2026-11-07","2026-11-08","2026-11-09","2026-11-10"]:
    for ty in ["venus","consumption","kwh"]:
        body = stats({}) if day in ("2026-11-05",) or ty!="venus" else gapv(day+"T12:00:00Z")
        fetch.append(ok("type="+ty+"&",body))
S.append({"name":"luecken","now":"2026-11-11T05:30:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"backfill","mode":"gap"},
  "ranges":[{"requestedFrom":"2026-11-05T20:00:00.000Z","requestedTo":"2026-11-07T06:00:00.000Z"},{"requestedFrom":"2026-11-06T00:00:00.000Z","requestedTo":"2026-11-06T12:00:00.000Z"}],
  "bounds":{"earliest":"2026-11-01T00:00:00.000Z","latest":"2026-11-11T05:00:00.000Z"},"missing":[],"fetch":fetch})
S.append({"name":"luecken_alles_abgedeckt","now":"2026-11-11T05:30:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"backfill","mode":"gap"},"ranges":[{"requestedFrom":"2026-11-01T00:00:00.000Z","requestedTo":"2026-11-12T00:00:00.000Z"}],
  "bounds":{"earliest":None,"latest":None},"missing":[],"fetch":[]})
# G: voller Nachimport: 1 Fenster mit Daten, dann 2 leere → Ende
fetch=[]
for w in range(3):
    for ty in ["venus","consumption","kwh"]:
        fetch.append(ok("type="+ty+"&", gapv("2026-11-08T00:00:00Z") if (w==0 and ty=="venus") else stats({})))
S.append({"name":"voll","now":"2026-11-11T05:30:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"backfill","mode":"full","maxLookbackDays":30},
  "bounds":{"earliest":"2026-11-01T00:00:00.000Z","latest":"2026-11-11T05:00:00.000Z"},
  "missing":["2026-10-20T10:00:00.000Z"],"fetch":fetch+[{"match":"energy-charts","status":500,"body":{}}]})
# H: voller Nachimport ohne Daten → Rückfall auf Tage
fetch=[ok("type=",stats({}))]*30
S.append({"name":"voll_rueckfall_tage","now":"2026-11-11T05:30:00Z","telemetry":cfg_ok,"epex":{},
  "call":{"fn":"backfill","mode":"full","maxLookbackDays":10,"chunkDays":5},
  "bounds":{"earliest":None,"latest":None},"missing":[],"fetch":fetch})
# I: Preis-Nachfüllen direkt, zwei Fenster (max 30 Tage), eins scheitert
miss=[f"2025-0{m}-{d:02d}T{h:02d}:00:00.000Z" for m,d,h in [(8,1,0),(8,1,1),(8,2,5)]]+[f"2025-09-{d:02d}T10:00:00.000Z" for d in range(1,4)]
S.append({"name":"preise_zwei_fenster","now":"2026-11-11T05:30:00Z","telemetry":cfg_ok,"epex":{"priceApiUrl":"  "},
  "call":{"fn":"prices","bzn":"AT","start":"2025-07-31T00:00:00Z","end":None},
  "bounds":{"earliest":"2025-01-01T00:00:00.000Z","latest":"2025-09-30T00:00:00.000Z"},"missing":miss,
  "fetch":[ok("start=2025-07-31",{"unix_seconds":[ms(x)//1000 for x in ["2025-07-31T23:00:00Z","2025-08-01T00:00:00Z","2025-08-01T01:00:00Z","2025-08-02T05:00:00Z"]],"price":[1,2,3,4]}),
           ok("start=2025-08-01",{"unix_seconds":[ms(x)//1000 for x in ["2025-08-01T00:00:00Z","2025-08-01T01:00:00Z","2025-08-02T05:00:00Z"]],"price":[10,20.5,-3]}),
           {"match":"start=2025-09-01","status":502,"body":{}}]})
S.append({"name":"preise_ohne_grenzen","now":"2026-11-11T05:30:00Z","telemetry":{},"epex":{},
  "call":{"fn":"prices","bzn":"DE-LU","start":None,"end":None},"bounds":{"earliest":None,"latest":None},"missing":[],"fetch":[]})
json.dump(S, open(sys.argv[1],'w'), indent=1)
print(len(S))
