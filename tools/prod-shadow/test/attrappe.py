#!/usr/bin/env python3
"""TCP-Attrappe für die Testbank: lauscht auf ADRESSE:PORT[,…], zählt und protokolliert JEDE angenommene Verbindung.
  attrappe.py LOGDATEI ADRESSE:PORT [ADRESSE:PORT …]
Die Attrappen stehen für evcc (7070), die Prod-Datenbank (5432), MQTT (1883), LAN-Geräte und die Preis-API (443).
Nichts darf sie im Schatten erreichen (außer dem erlaubten Ziel); jede Zeile in LOGDATEI ist ein Verstoß bzw. ein Treffer."""
import socket
import sys
import threading
import time

log = open(sys.argv[1], "a", buffering=1)


def serve(host, port):
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind((host, port))
    s.listen(16)
    while True:
        c, peer = s.accept()
        log.write(f"{time.time():.3f} ACCEPT {host}:{port} von {peer[0]}:{peer[1]}\n")
        try:
            c.settimeout(0.5)
            c.recv(64)
        except OSError:
            pass
        c.close()


for a in sys.argv[2:]:
    h, p = a.rsplit(":", 1)
    threading.Thread(target=serve, args=(h, int(p)), daemon=True).start()
log.write(f"{time.time():.3f} BEREIT {' '.join(sys.argv[2:])}\n")
while True:
    time.sleep(3600)
