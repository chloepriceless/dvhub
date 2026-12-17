"""Venus-GX-Attrappe für den MQTT-Schatten: veröffentlicht je Sekunde feste N/-Werte (nicht gehalten) an einen Broker
auf 127.0.0.1. Rohes MQTT 3.1.1 ohne Bibliothek (läuft auf dem Mac und im Bau-Container gleich).
  python3 mqtt_pub.py <port> <portal> <sekunden> [venus|dvhub]
DVhub-Schema: `dvhub/input/…` mit nackten Zahlen (Vertrag docs/MQTT-SCHEMA.md), Portal ungenutzt."""
import json, socket, struct, sys, time

port, portal, secs = int(sys.argv[1]), sys.argv[2], float(sys.argv[3])
SCHEMA = sys.argv[4] if len(sys.argv) > 4 else "venus"
DVHUB = {
    "grid/l1_w": -1200.4, "grid/l2_w": 300, "grid/l3_w": 450.25, "battery/soc_pct": 63.5, "battery/power_w": -2100,
    "pv/dc_w": 3400.7, "pv/ac_l1_w": 800, "pv/ac_l2_w": 0, "pv/ac_l3_w": 120,
    "consumption/l1_w": 500, "consumption/l2_w": 600.5, "consumption/l3_w": 700,
    "control/grid_setpoint_w": 50, "control/min_soc_pct": 10, "control/charge_current_a": 70, "control/max_discharge_w": -1,
}
VALUES = {
    "system/0/Ac/Grid/L1/Power": -1200.4, "system/0/Ac/Grid/L2/Power": 300, "system/0/Ac/Grid/L3/Power": 450.25,
    "system/0/Dc/Battery/Soc": 63.5, "system/0/Dc/Battery/Power": -2100, "system/0/Dc/Pv/Power": 3400.7,
    "system/0/Ac/PvOnGrid/L1/Power": 800, "system/0/Ac/PvOnGrid/L2/Power": 0, "system/0/Ac/PvOnGrid/L3/Power": 120,
    "system/0/Ac/Consumption/L1/Power": 500, "system/0/Ac/Consumption/L2/Power": 600.5, "system/0/Ac/Consumption/L3/Power": 700,
    "settings/0/Settings/CGwacs/AcPowerSetPoint": 50, "settings/0/Settings/CGwacs/BatteryLife/MinimumSocLimit": 10,
    "settings/0/Settings/CGwacs/BatteryLife/SocLimit": 15, "settings/0/Settings/CGwacs/AcInputLimit": 32,
    "settings/0/Settings/SystemSetup/MaxChargeCurrent": 70, "settings/0/Settings/CGwacs/MaxDischargePower": -1,
    "settings/0/Settings/CGwacs/OvervoltageFeedIn": 1, "settings/0/Settings/CGwacs/PreventFeedback": 0,
}

def enc_len(n):
    out = b""
    while True:
        d, n = n % 128, n // 128
        out += bytes([d | (0x80 if n else 0)])
        if not n:
            return out

def pkt(t, body):
    return bytes([t]) + enc_len(len(body)) + body

def s(x):
    b = x.encode()
    return struct.pack(">H", len(b)) + b

end = time.time() + secs
sock = None
while time.time() < end and sock is None:
    try:
        sock = socket.create_connection(("127.0.0.1", port), timeout=2)
    except OSError:
        time.sleep(0.5)
if sock is None:
    sys.exit("kein Broker")
sock.sendall(pkt(0x10, s("MQTT") + bytes([4, 2]) + struct.pack(">H", 60) + s("p05-gx-attrappe")))
sock.settimeout(0.05)
n = 0
while time.time() < end:
    if SCHEMA == "dvhub":
        for topic, v in DVHUB.items():
            sock.sendall(pkt(0x30, s(f"dvhub/input/{topic}") + json.dumps(v).encode()))
    else:
        for topic, v in VALUES.items():
            sock.sendall(pkt(0x30, s(f"N/{portal}/{topic}") + json.dumps({"value": v}).encode()))
    n += 1
    if n % 20 == 0:
        sock.sendall(pkt(0xC0, b""))
    t0 = time.time()
    while time.time() - t0 < 1.0:
        try:
            if not sock.recv(4096):
                sys.exit("Broker hat getrennt")
        except socket.timeout:
            pass
sock.sendall(pkt(0xE0, b""))
sock.close()
