#!/usr/bin/env python3
"""Nur-Lese-Modbus/TCP-Proxy für den Prod-Schatten (dvhub-rs, 10.11.2026).

Leitet von LISTEN an UPSTREAM nur vollständige Lese-Anfragen weiter: MBAP-Protokoll 0,
Länge genau 6 (Unit + FC + Adresse + Anzahl) und FC 3 oder 4. Jeder andere Rahmen wird
verworfen, gezählt und protokolliert; die Verbindung wird dann sofort auf beiden Seiten
geschlossen (nichts davon erreicht die GX). Antworten laufen unverändert zurück.

  python3 -I proxy.py LISTEN_HOST:PORT UPSTREAM_HOST:PORT STATS.json
"""
import asyncio
import json
import os
import sys
import time

ALLOWED_FC = (3, 4)
MAX_CLIENTS = int(os.environ.get("PROXY_MAX_CLIENTS", "4"))
# Obergrenze für Anfragen zur GX je Sekunde (alle Clients zusammen). Im Dauerbetrieb fragt der volle Dienst rund 7/s (14 Punkte alle
# 2 s, wie Node). Dazu kommt 45 s nach dem Start und alle 6 h die Gerätesuche über alle Adressen (741 Anfragen, ebenfalls wie Node);
# gegen den Simulator, der auf jeder Adresse antwortet, waren das zeitweise ~100/s. Mehr als MAX_RPS bekommt die echte GX nie zusätzlich.
# Überzählige Anfragen werden verzögert, nicht verworfen.
MAX_RPS = float(os.environ.get("PROXY_MAX_RPS", "20"))
_next_slot = 0.0
stats = {"started": time.time(), "connections": 0, "active": 0, "allowed": {}, "rejected": {},
         "rejected_total": 0, "throttled": 0, "upstream_errors": 0, "bytes_up": 0, "bytes_down": 0}


def log(msg):
    print(time.strftime("%Y-%m-%dT%H:%M:%S"), msg, flush=True)


def reject(why, fc=None):
    k = str(fc) if fc is not None else why
    stats["rejected"][k] = stats["rejected"].get(k, 0) + 1
    stats["rejected_total"] += 1
    log(f"VERWORFEN: {why} fc={fc}")


async def pump_down(ur, cw):
    try:
        while True:
            b = await ur.read(4096)
            if not b:
                break
            stats["bytes_down"] += len(b)
            cw.write(b)
            await cw.drain()
    except (ConnectionError, OSError):
        pass
    finally:
        cw.close()


async def throttle():
    """Gleichmäßiger Mindestabstand 1/MAX_RPS zwischen zwei Anfragen an die GX (Platz wird ohne await vergeben)."""
    global _next_slot
    now = time.monotonic()
    slot = max(now, _next_slot)
    _next_slot = slot + 1.0 / MAX_RPS
    if slot > now:
        stats["throttled"] += 1
        await asyncio.sleep(slot - now)


async def handle(cr, cw, up_host, up_port):
    if stats["active"] >= MAX_CLIENTS:
        reject("zu viele Verbindungen")
        cw.close()
        return
    stats["active"] += 1
    stats["connections"] += 1
    uw = None
    down = None
    try:
        try:
            ur, uw = await asyncio.wait_for(asyncio.open_connection(up_host, up_port), 5)
        except (OSError, asyncio.TimeoutError) as e:
            stats["upstream_errors"] += 1
            log(f"Upstream nicht erreichbar: {e!r}")
            return
        down = asyncio.create_task(pump_down(ur, cw))
        while True:
            try:
                head = await cr.readexactly(7)
            except (asyncio.IncompleteReadError, ConnectionError, OSError):
                break
            pid = int.from_bytes(head[2:4], "big")
            ln = int.from_bytes(head[4:6], "big")
            if pid != 0 or ln != 6:
                reject(f"Protokoll {pid} / Länge {ln}")
                break
            try:
                body = await cr.readexactly(ln - 1)
            except (asyncio.IncompleteReadError, ConnectionError, OSError):
                break
            fc = body[0]
            if fc not in ALLOWED_FC:
                reject("kein Lese-FC", fc)
                break
            stats["allowed"][str(fc)] = stats["allowed"].get(str(fc), 0) + 1
            frame = head + body
            stats["bytes_up"] += len(frame)
            await throttle()
            uw.write(frame)
            await uw.drain()
    except (ConnectionError, OSError) as e:
        stats["upstream_errors"] += 1
        log(f"Verbindungsfehler: {e!r}")
    finally:
        stats["active"] -= 1
        if uw is not None:
            uw.close()
        cw.close()
        if down is not None:
            down.cancel()


async def dump(path):
    while True:
        await asyncio.sleep(30)
        tmp = path + ".tmp"
        with open(tmp, "w") as f:
            json.dump({**stats, "now": time.time()}, f)
        os.replace(tmp, path)


async def main():
    lh, lp = sys.argv[1].rsplit(":", 1)
    uh, up = sys.argv[2].rsplit(":", 1)
    srv = await asyncio.start_server(lambda r, w: handle(r, w, uh, int(up)), lh, int(lp))
    log(f"Nur-Lese-Proxy {lh}:{lp} -> {uh}:{up}, erlaubt nur FC {ALLOWED_FC}")
    asyncio.create_task(dump(sys.argv[3]))
    async with srv:
        await srv.serve_forever()


if __name__ == "__main__":
    asyncio.run(main())
