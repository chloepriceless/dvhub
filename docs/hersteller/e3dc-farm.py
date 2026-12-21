#!/usr/bin/env python3
"""Liest zwei E3/DC-Geräte (Farm: Master + Slave) per Modbus und schickt die Summe an DVhub.
Liest nur, schreibt nichts an die E3/DC. Braucht nur Python 3, keine Zusatzpakete.
Anleitung: docs/hersteller/e3dc-farm.md im DVhub-Repository."""
import json, os, socket, struct, time, urllib.request

# ---------- hier anpassen ----------
# Jeder Wert lässt sich auch über die Datei /etc/e3dc-farm.env setzen (siehe Anleitung); dann bleibt das Skript unverändert.
MASTER = os.environ.get("E3DC_MASTER", "192.168.1.50")      # IP des Master (misst am Netzanschluss), optional mit Port: "192.168.1.50:502"
SLAVE = os.environ.get("E3DC_SLAVE", "192.168.1.51")        # IP des Slave
MASTER_KWH = float(os.environ.get("E3DC_MASTER_KWH", "13"))  # nutzbare Akkugröße Master, nur für den gemeinsamen Ladestand
SLAVE_KWH = float(os.environ.get("E3DC_SLAVE_KWH", "13"))    # nutzbare Akkugröße Slave
DVHUB = os.environ.get("DVHUB_URL", "http://192.168.1.10")   # Adresse von DVhub
PUSH_KEY = os.environ.get("DVHUB_PUSH_KEY", "").strip()   # in DVhub: Einstellungen, Freigaben, "Eingang für Home Assistant / Loxone"
INTERVAL_S = 10
# -----------------------------------
PORT = int(os.environ.get("E3DC_PORT", "502"))


def recv(s, n):
    data = b""
    while len(data) < n:
        part = s.recv(n - len(data))
        if not part:
            raise OSError("Verbindung geschlossen")
        data += part
    return data


def registers(s, address, count):
    s.sendall(struct.pack(">HHHBBHH", 1, 0, 6, 1, 3, address, count))
    head = recv(s, 9)
    if head[7] != 3:
        raise OSError(f"Modbus-Fehler {head[8]} bei Register {address}")
    return struct.unpack(f">{count}H", recv(s, head[8]))


def int32(regs, i):
    """E3/DC legt das niederwertige Register zuerst ab."""
    return struct.unpack(">i", struct.pack(">HH", regs[i + 1], regs[i]))[0]


def read(host):
    name, _, port = host.partition(":")
    with socket.create_connection((name, int(port or PORT)), timeout=4) as s:
        if registers(s, 40000, 1)[0] != 0xE3DC:
            raise OSError(f"{host}: keine E3/DC-Kennung. Ist am Gerät der 'E3/DC Simple-Mode' gewählt?")
        r = registers(s, 40067, 16)
    return {"pv": int32(r, 0), "battery": int32(r, 2), "grid": int32(r, 6), "soc": r[15]}


def farm(m, s):
    return {
        "grid_w": m["grid"],                       # der Master misst den ganzen Netzanschluss
        "pv_w": m["pv"] + s["pv"],
        "battery_w": m["battery"] + s["battery"],  # Laden positiv
        "soc_pct": round((m["soc"] * MASTER_KWH + s["soc"] * SLAVE_KWH) / (MASTER_KWH + SLAVE_KWH), 1),
        # Der Hausverbrauch fehlt absichtlich: DVhub rechnet ihn aus diesen Werten selbst aus.
    }


def push(values):
    req = urllib.request.Request(DVHUB + "/api/input/push", json.dumps(values).encode(),
                                 {"Content-Type": "application/json", "X-DVhub-Push-Key": PUSH_KEY})
    with urllib.request.urlopen(req, timeout=5) as res:
        return json.load(res)


if __name__ == "__main__":
    if not PUSH_KEY:
        raise SystemExit("Kein Push-Schlüssel: DVHUB_PUSH_KEY fehlt. Er gehört in /etc/e3dc-farm.env (siehe Anleitung).")
    print(f"Start: Master {MASTER}, Slave {SLAVE}, DVhub {DVHUB}", flush=True)
    while True:
        try:
            values = farm(read(MASTER), read(SLAVE))
            print(time.strftime("%H:%M:%S"), values, push(values), flush=True)
        except Exception as e:  # Fehlt ein Gerät, geht nichts raus: lieber kein Wert als ein halber.
            print(time.strftime("%H:%M:%S"), "Fehler:", e, flush=True)
        time.sleep(INTERVAL_S)
