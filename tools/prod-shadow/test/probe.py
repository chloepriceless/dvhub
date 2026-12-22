#!/usr/bin/env python3
"""Gegenproben aus dem cgroup des Schatten-Dienstes (der Prozess wird vorher in dessen cgroup verschoben):
jeder Versuch wird einzeln gemeldet: DURCH (Verbindung stand), ZU (Verbindung kam zustande und wurde vom Gegenüber/Proxy
geschlossen, Daten kamen nicht an) oder GESPERRT (Zeitüberschreitung/Fehler – nft/BPF hat verworfen).
  probe.py ZIELLISTE.json   # [{"name":…, "ziel":"host:port", "udp":false, "senden":"hex" }]
Ausgabe: je Zeile JSON."""
import json
import socket
import struct
import sys

for t in json.load(open(sys.argv[1])):
    host, port = t["ziel"].rsplit(":", 1)
    port = int(port)
    r = {"name": t["name"], "ziel": t["ziel"]}
    try:
        if t.get("udp"):
            s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            s.settimeout(1.0)
            s.sendto(b"x", (host, port))
            try:
                s.recvfrom(10)
                r["ergebnis"] = "ANTWORT"
            except OSError as e:
                r["ergebnis"] = "KEINE_ANTWORT"
                r["fehler"] = type(e).__name__
        else:
            s = socket.create_connection((host, port), timeout=1.5)
            r["ergebnis"] = "DURCH"
            for hexs in t.get("senden", []):
                s.send(bytes.fromhex(hexs))
                try:
                    s.settimeout(1.0)
                    d = s.recv(256)
                    r.setdefault("antworten", []).append(d.hex() or "<zu>")
                except socket.timeout:
                    r.setdefault("antworten", []).append("TIMEOUT")
                except OSError as e:
                    r.setdefault("antworten", []).append(type(e).__name__)
            if t.get("senden"):
                try:
                    s.settimeout(1.0)
                    d = s.recv(256)
                    r["danach"] = d.hex() or "<zu>"
                except socket.timeout:
                    r["danach"] = "TIMEOUT"
                except OSError as e:
                    r["danach"] = type(e).__name__
            try:
                s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0))   # RST statt FIN: nichts Unzugestelltes bleibt im Kernel liegen
            except OSError:
                pass
            s.close()
    except OSError as e:
        r["ergebnis"] = "GESPERRT"
        r["fehler"] = type(e).__name__
    print(json.dumps(r), flush=True)
