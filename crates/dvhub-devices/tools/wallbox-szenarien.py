import json, sys
S = []
def sc(name, adapter, settings, calls, mb=None, http=None, caps=None, read_only=False, extra=None):
    d = {"name": name, "adapter": adapter, "settings": settings, "calls": calls}
    if mb is not None: d["mb"] = mb
    if http is not None: d["http"] = http
    if caps is not None: d["caps"] = caps
    if read_only: d["readOnly"] = True
    if extra: d.update(extra)
    S.append(d)
C = lambda m, *a: {"m": m, "a": list(a)}
ADV = lambda ms: {"advance": ms}
LIM = {"limited": True}
STOPAT = lambda *seq: {"limited": True, "proceed": list(seq)}
J = lambda st, js: {"status": st, "json": js}
T = lambda st, tx: {"status": st, "text": tx}

# ---------- Modbus ----------
keba_mb = {"3:1110:2": [0, 32000], "3:1000:2": [0, 3], "3:1004:2": [0, 7], "3:1020:2": [0, 7123456], "3:1036:2": [0, 123456]}
sc("keba-ablauf", "keba", {"host": "wb", "model": "p30"}, [C("charge", 9.7), C("charge", 9.7), ADV(6000), C("charge", 9.7, {"resend": True}), C("stop"), C("release"), C("status")], mb=keba_mb)
sc("keba-p40", "keba", {"host": "wb", "model": "p40", "port": 1502, "timeoutMs": 900}, [C("charge", 16), C("stop"), C("release"), C("status")], mb={"3:1110:2": {"throw": "timeout"}, "3:1000:2": [0, 4], "3:1004:2": [0, 1], "3:1020:2": [0, 0], "3:1036:2": {"throw": "Modbus exception 2"}})
sc("keba-abbruch", "keba", {"host": "wb"}, [C("charge", 10, STOPAT(True, False))], mb=keba_mb)
sc("keba-schreibfehler", "keba", {"host": "wb"}, [C("charge", 10), C("charge", 10)], mb=dict(keba_mb, **{"w:5018": [{"throw": "Modbus exception 4"}]}))
sc("keba-lesemodus", "keba", {"host": "wb"}, [C("charge", 10), C("stop"), C("release"), C("status")], mb=keba_mb, read_only=True)
sc("keba-ohne-adresse", "keba", {"host": "  "}, [C("charge", 10), C("status")], mb=keba_mb)
sc("keba-ohne-modbus", "keba", {"host": "wb"}, [C("charge", 10), C("status")], caps=None, extra={"noModbus": True})

hd_mb = {"4:100:1": [20], "4:5:1": [7], "4:6:3": [160, 155, 0], "4:14:1": [11000], "4:17:2": [1, 5]}
sc("heidelberg-ablauf", "heidelberg", {"host": "hd", "unitId": 3}, [C("charge", 25), C("stop"), ADV(301000), C("stop"), C("release"), C("status")], mb=hd_mb)
sc("heidelberg-fehler", "heidelberg", {"host": "hd", "unitId": 999}, [C("charge", 8, STOPAT(False)), C("status")], mb={"4:100:1": {"throw": "x"}, "4:5:1": [11], "4:6:3": [0, 0, 0], "4:14:1": [0], "4:17:2": {"throw": "alt"}})

abl_mb = {"3:292:1": [200], "3:12289:6": [0, 100, 0, 120, 0, 90], "3:12301:2": [0, 4100], "3:12303:2": [0, 1234], "3:12337:1": [0xC2],
          "3:12545:6": [0, 1, 0, 2, 0, 3], "3:12557:2": [0, 1], "3:12559:2": [0, 2], "3:12593:1": [0xB3]}
sc("abl-ablauf", "abl", {"host": "abl"}, [C("charge", 25), C("charge", 9.9), C("stop"), C("release"), C("status")], mb=abl_mb)
sc("abl-ausgang2", "abl", {"host": "abl", "outlet": 2}, [C("charge", 10), C("status")], mb=dict(abl_mb, **{"3:292:1": [999]}))
sc("abl-ohne-fc16", "abl", {"host": "abl"}, [C("charge", 10), C("status")], mb=abl_mb, caps={"single": True, "multiple": False, "coil": False})
sc("abl-fehler", "abl", {"host": "abl"}, [C("status")], mb={"3:12289:6": {"throw": "keine Antwort"}})

bd_mb = {"3:122:1": [3], "3:212:10": [0, 16000, 0, 15000, 65535, 65535, 0, 9999, 0, 11000]}
sc("bender-ablauf", "bender", {"host": "b", "unitId": 2}, [C("charge", 12), C("charge", 12, {"resend": True}), ADV(5000), C("charge", 12, {"resend": True}), C("stop"), C("release"), C("status")], mb=bd_mb)
sc("bender-4you", "bender", {"host": "b", "variant": "4you"}, [C("charge", 7, STOPAT(True, False)), C("status")], mb={"3:122:1": [5], "3:212:10": [65535, 65535, 65535, 65535, 65535, 65535, 65535, 65535, 65535, 65535]})

cx_mb = {"3:2101:1": [20], "3:2299:1": [0x4332], "3:2244:2": [0, 7400000], "3:2250:4": [0, 1, 0, 5], "3:2297:1": [16]}
sc("charx-ablauf", "charx", {"host": "c", "chargePoint": 2}, [C("charge", 25), C("stop"), C("release"), C("status")], mb=cx_mb)
sc("charx-abbruch", "charx", {"host": "c", "chargePoint": 2}, [C("charge", 10, STOPAT(True, True, False)), C("status")], mb=dict(cx_mb, **{"3:2101:1": [99], "3:2299:1": [0x4500]}))

pb_mb = {"4:30000:4": [0, 0, 1, 2], "4:30014:2": [0xFFFF, 0xFF00], "4:30022:6": [0, 16000, 0, 15000, 0, 0], "4:30110:1": [0x4332]}
sc("peblar-ablauf", "peblar", {"host": "p"}, [C("charge", 13.9), C("stop"), C("release"), C("status")], mb=pb_mb)
sc("peblar-ohne-fc16", "peblar", {"host": "p"}, [C("charge", 13.9)], mb=pb_mb, caps={"single": True, "multiple": False, "coil": True})

em_mb = {"3:32:1": [320], "3:93:1": [1], "3:0:1": [2], "3:2:3": [1, 0, 0], "3:6:3": [100, 0, 120], "3:10:1": [90], "3:12:2": [0, 4100], "3:28:2": [0, 7]}
sc("em2go-ablauf", "em2go", {"host": "e"}, [C("charge", 13), C("stop"), C("charge", 13), C("release"), C("status")], mb=em_mb)
sc("em2go-modus-umstellen", "em2go", {"host": "e"}, [C("stop"), C("release")], mb=dict(em_mb, **{"3:93:1": [0]}))
sc("daheimladen-ohne-rueckfall", "daheimladen", {"host": "d"}, [C("charge", 10), C("charge", 11), C("status")], mb=dict(em_mb, **{"w:87": [{"throw": "Modbus exception 2 (illegal data address)"}]}))
sc("em2go-rueckfall-fehler", "em2go", {"host": "e"}, [C("charge", 10)], mb=dict(em_mb, **{"w:87": [{"throw": "Modbus exception 2"}]}))

nx_mb = {"4:100:1": [2], "4:126:2": [0x0040, 0x9C45], "4:130:4": [0x1027, 0, 0, 0]}
sc("nexblue-ablauf", "nexblue", {"host": "n"}, [C("status"), C("charge", 40), C("status"), C("charge", 10), C("stop"), C("status"), C("release"), C("status")], mb=nx_mb)

sl_mb = {"4:0:1": [2], "4:1014:2": [0x45AB, 0xC000], "4:1022:2": [0x4248, 0]}
sc("salia-ablauf", "salia", {"host": "s"}, [C("status"), C("charge", 10), C("charge", 10, LIM), C("status"), C("stop"), C("release"), C("status")], mb=sl_mb)
sc("salia-begrenzt-zuerst", "salia", {"host": "s"}, [C("charge", 10, LIM), C("charge", 12, {"limited": True, "proceed": [True, True, False]})], mb=sl_mb)

sn_mb = {"3:4004:1": [0], "3:4000:1": [0], "3:1:1": [8], "3:150:1": [3], "3:2999:6": [0, 0x4180, 0, 0x4170, 0, 0x7FC0], "3:3059:2": [0x3333, 0x40F3], "3:3203:4": [1, 1, 0, 0]}
sc("schneider-holding", "schneider", {"host": "sn"}, [C("charge", 40), C("status"), C("release"), C("status")], mb=sn_mb)
sn_in = {k.replace("3:", "4:", 1): v for k, v in sn_mb.items()}
sn_in.update({"3:4004:1": {"throw": "Modbus exception 2"}, "3:1:1": {"throw": "Modbus exception 2"}})
sc("schneider-input", "schneider", {"host": "sn"}, [C("stop"), C("status")], mb=sn_in)

ph_mb = {"4:104:1": [512], "4:101:1": [20], "4:100:1": [0x4300], "4:107:1": [0], "4:114:6": [16, 0, 15, 0, 14, 0], "4:120:2": [0xFFFF, 0xFFFF], "3:904:2": [100, 1]}
sc("phoenix-ablauf", "phoenix", {"host": "ph"}, [C("charge", 100), C("stop"), C("stop", {"resend": True}), C("release"), C("status")], mb=ph_mb)
sc("phoenix-dip-aus", "phoenix", {"host": "ph"}, [C("charge", 10)], mb=dict(ph_mb, **{"4:104:1": [0]}))
sc("phoenix-ohne-coil", "phoenix", {"host": "ph"}, [C("charge", 10)], mb=ph_mb, caps={"single": True, "multiple": True, "coil": False})

vx = {"3:3814:13": [32, 1, 0, 0, 0, 0, 0, 7000, 0, 10, 2, 16, 1]}
sc("victron-laden", "victron", {}, [C("charge", 10, LIM), C("stop"), C("release"), C("restoreCurrent", 12), C("status"), C("dvhubState", [16, 10]), C("identity")], mb=vx, extra={"victron": {"host": "gx"}, "unit": 100})
sc("victron-manuell", "victron", {"unitId": 40}, [C("charge", 40), C("restoreCurrent", 40), C("dvhubState", [40])], mb={"3:3814:13": [65535, 0, 0, 0, 0, 0, 0, 65535, 0, 65535, 9, 16, 1]}, extra={"victron": {"host": "gx", "port": 503, "timeoutMs": 700}, "unit": None})
sc("victron-gesperrt", "victron", {}, [C("charge", 10), C("status"), C("isConfigured")], mb=vx, extra={"victron": {"host": "gx"}, "unit": 100, "blocked": True})
sc("victron-keine-unit", "victron", {}, [C("charge", 10), C("status"), C("isConfigured")], mb=vx, extra={"victron": {"host": "gx"}, "unit": None})
sc("victron-abbruch", "victron", {}, [C("charge", 10, STOPAT(True, False))], mb=vx, extra={"victron": {"host": "gx"}, "unit": 100})
sc("victron-auto-begrenzt", "victron", {}, [C("charge", 10, LIM), C("charge", 11)], mb={"3:3814:13": [32, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0]}, extra={"victron": {"host": "gx"}, "unit": 100})

# ---------- HTTP ----------
oe_claims = [{"client": 4294905089, "priority": 500, "state": "active", "charge_current": 10, "max_current": 9}, {"client": 65537, "priority": 1000, "charge_current": 6}]
sc("openevse-ablauf", "openevse", {"url": "{URL}/", "username": "admin", "password": "geheim"}, [C("charge", 9.7), C("charge", 9.7, LIM), C("stop"), C("release"), C("limit", 8), C("limit", 8, {"resume": True}), C("unlimit", 12), C("limitState", 9), C("dvhubState"), C("status")],
   http={"GET /claims": [J(200, oe_claims)], "DELETE /claims/4294905089": [J(404, {"msg": "not found"}), J(200, {"msg": "done"})], "POST /claims/4294905089": [J(200, {"msg": "done"})], "GET /status": [J(200, {"status": "active", "state": 3, "vehicle": 1, "pilot": 10, "amp": 9800, "power": 6700, "battery_level": 64})]})
sc("openevse-unlesbar", "openevse", {"url": "{URL}"}, [C("limit", 8), C("unlimit"), C("limitState", 8), C("dvhubState"), C("status")], http={"GET /claims": [J(500, {})], "GET /status": [T(200, "kein json")]})
sc("openevse-ohne-claim", "openevse", {"url": "{URL}"}, [C("limit", 8), C("unlimit", 5)], http={"GET /claims": [J(200, [])], "POST /claims/4294905089": [J(200, {})], "DELETE /claims/4294905089": [J(500, {"e": 1})]})
sc("openevse-lesemodus", "openevse", {"url": "{URL}"}, [C("charge", 9), C("limit", 9), C("status")], http={"GET /status": [J(200, {"vehicle": 0})], "GET /claims": [J(200, [])]}, read_only=True)
# Zahlen im JSON-Rumpf wie `JSON.stringify` (1e+21, 123456789012345680000): Strom ohne Obergrenze.
sc("openevse-riesenstrom", "openevse", {"url": "{URL}"}, [C("charge", 1e21), C("charge", 1.2345678901234568e20, LIM)], http={"POST /claims/4294905089": [J(200, {"msg": "done"})]})
sc("openevse-ohne-url", "openevse", {}, [C("charge", 9), C("isConfigured")])

goe_ok = J(200, {"amp": True, "frc": True})
sc("goe-ablauf", "goe", {"url": "{URL}"}, [C("charge", 10.6), C("charge", 10.6, LIM), C("charge", 10, STOPAT(False)), C("stop"), C("release"), C("limit", 7), C("limit", 7, {"resume": True}), C("limit", 7, {"resume": True, "stepwise": True}), C("unlimit", 13.5), C("unlimit", 4), C("limitState", 7), C("dvhubState", [16, 7]), C("status")],
   http={"GET /api/set?amp=10&frc=2": [goe_ok], "GET /api/set?amp=10": [J(200, {"amp": True})], "GET /api/set?frc=2": [J(200, {"frc": True})], "GET /api/set?frc=1": [J(200, {"frc": True})], "GET /api/set?frc=0": [J(200, {"frc": True})],
         "GET /api/set?amp=7": [J(200, {"amp": True})], "GET /api/set?amp=7&frc=0": [goe_ok], "GET /api/set?amp=13": [J(200, {"amp": "nope"})],
         "GET /api/status?filter=amp,frc": [J(200, {"amp": 7, "frc": 2})], "GET /api/status?filter=car,amp,frc,alw,nrg,fwv": [J(200, {"car": 2, "amp": 7, "frc": 2, "alw": True, "nrg": [0,0,0,0,0,0,0,0,0,0,0,4800], "fwv": "56.2"})]})
sc("goe-nicht-bestaetigt", "goe", {"url": "{URL}"}, [C("charge", 10, LIM), C("status")], http={"GET /api/set?amp=10": [J(200, {"amp": "invalid"})], "GET /api/status?filter=car,amp,frc,alw,nrg,fwv": [J(503, {})]})
sc("goe-amp-fehlt", "goe", {"url": "{URL}"}, [C("charge", 10, LIM)], http={"GET /api/set?amp=10": [J(200, {})]})

sc("warp-ablauf", "warp", {"host": "{HOST}"}, [C("charge", 40, LIM), C("charge", 10, LIM), C("charge", 11), C("stop"), C("release"), C("charge", 9, STOPAT(False)), C("status")],
   http={"POST /evse/external_current": [T(200, "null")], "POST /evse/external_enabled": [T(200, "")], "GET /evse/state": [J(200, {"charger_state": 3, "allowed_charging_current": 15600, "iec61851_state": 2})], "GET /meter/values": [J(200, {"power": 3456.6, "energy_abs": 12.5})]})
sc("warp-fehler", "warp", {"host": "{HOST}"}, [C("charge", 10), C("status")], http={"POST /evse/external_enabled": [T(500, "x")], "GET /evse/state": [J(200, {"charger_state": 4})], "GET /meter/values": [T(404, "")]})

sc("smartwb-normal", "smartwb", {"host": "{HOST}"}, [C("charge", 10.4), C("stop"), C("release"), C("status"), C("charge", 10, STOPAT(True, False))],
   http={"GET /getParameters": [J(200, {"type": "parameters", "list": [{"vehicleState": 3, "evseState": True, "maxCurrent": 16, "actualCurrent": 10, "actualPower": 2.251, "alwaysActive": False, "meterReading": 54.35}]})]})
sc("smartwb-immer-aktiv", "smartwb", {"host": "{HOST}"}, [C("charge", 10.4), C("stop"), C("release"), C("status")],
   http={"GET /getParameters": [J(200, {"list": [{"vehicleState": 5, "maxCurrent": 3, "alwaysActive": True}]})], "GET /setCurrent?current=10": [T(500, "")]})

sc("nrgkick-ablauf", "nrgkick", {"host": "{HOST}", "username": "u", "password": "p"}, [C("charge", 10), C("charge", 10, LIM), C("charge", 10, STOPAT(False)), C("stop"), C("release"), C("status")],
   http={"GET /info": [J(200, {"general": {"rated_current": 32}})], "GET /values": [J(200, {"general": {"status": "CHARGING"}, "powerflow": {"total_active_power": 7012.4}, "energy": {"total_charged_energy": 999}})]})
sc("nrgkick-kaputt", "nrgkick", {"host": "{HOST}"}, [C("release"), C("status")], http={"GET /info": [T(200, "{kaputt")], "GET /values": [T(200, "")]})

sev = {"mode_id": 3, "settings": {"current_min": 6, "current_max": 16, "override_current": 100}, "evse": {"state_id": 2, "error_id": 0}, "ev_meter": {"description": "Eastron", "currents": {"L1": 101, "L2": 99, "L3": 0}, "import_active_power": 6890.4, "total_wh": 1234}, "ev_state": {"computed_soc": 55}}
sc("smartevse-ablauf", "smartevse", {"host": "{HOST}"}, [C("charge", 10), C("charge", 12), C("stop"), C("release"), C("status"), C("charge", 4, LIM)],
   http={"GET /settings": [J(200, sev)], "POST /settings?override_current=120": [J(200, {"override_current": 120})], "POST /settings?mode=0": [J(200, {"mode": "OK"})], "POST /settings?disable_override_current=1": [J(200, {"mode": "not allowed"})]})
sc("smartevse-modus", "smartevse", {"host": "{HOST}"}, [C("charge", 10), C("release")],
   http={"GET /settings": [J(200, dict(sev, mode_id=2))], "POST /settings?mode=1&override_current=100": [J(200, {})], "POST /settings?disable_override_current=1&mode=2": [J(200, {})]})

json.dump(S, sys.stdout, ensure_ascii=False, indent=1)
