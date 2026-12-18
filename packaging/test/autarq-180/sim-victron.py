#!/usr/bin/env python3
"""Echtzeit-Simulator eines Victron-GX (Modbus TCP) nur auf 127.0.0.1 — die VM erreicht den Mac als 10.0.2.2.
FC3/FC4: langsam wandernde, plausible Werte (SoC 20..90 %, Leistungen als int16 mit Vorzeichen), unabhängig von der
Unit-ID. FC6/FC16: bestätigt und zählt. Aufruf: sim-victron.py <port> ; Zähler auf SIGUSR1 nach stderr."""
import asyncio, math, signal, struct, sys, time

reads = writes = 0
stamps = []   # Ankunftszeiten der Zähler-Abfragen (Register 820): Takt-Verzug von DVhub
T0 = time.time()
# Register -> (Mitte, Hub, Periode in s, vorzeichenbehaftet)
REG = {843: (60, 30, 5400, False), 842: (0, 3000, 1800, True), 820: (500, 2500, 900, True), 821: (300, 1500, 700, True),
       822: (200, 1000, 500, True), 817: (400, 300, 400, False), 818: (350, 250, 600, False), 819: (300, 200, 800, False),
       850: (2500, 2400, 4000, False), 808: (1500, 1400, 4000, False), 2714: (27000 & 0xFFFF, 0, 1, False)}


def value(addr):
    t = time.time() - T0
    mid, amp, per, signed = REG.get(addr, (500 + addr % 400, 200, 300 + addr % 97, False))
    v = int(mid + amp * math.sin(2 * math.pi * t / per + addr))
    return v & 0xFFFF if signed else max(0, min(65535, v))


def report(*_):
    # eine Zeile: Zähler und Verteilung der Abstände zwischen zwei Zähler-Abfragen (ms), danach zurücksetzen
    d = sorted((b - a) * 1000 for a, b in zip(stamps, stamps[1:]))
    q = lambda p: round(d[min(len(d) - 1, int(p * len(d)))]) if d else -1
    print(f'reads={reads} writes={writes} polls={len(stamps)} gap_ms p50={q(.5)} p95={q(.95)} p99={q(.99)} max={q(1)}', file=sys.stderr, flush=True)
    stamps.clear()


async def handle(r, w):
    global reads, writes
    try:
        while True:
            tid, pid, ln, unit = struct.unpack('>HHHB', await r.readexactly(7))
            pdu = await r.readexactly(ln - 1)
            fc = pdu[0]
            if fc in (3, 4):
                addr, cnt = struct.unpack('>HH', pdu[1:5]); cnt = max(1, min(cnt, 125)); reads += 1
                if addr == 820: stamps.append(time.time())
                data = b''.join(struct.pack('>H', value(addr + i)) for i in range(cnt))
                resp = bytes([fc, len(data)]) + data
            elif fc in (6, 16):
                writes += 1; resp = pdu[:5]
            else:
                resp = bytes([fc | 0x80, 1])
            w.write(struct.pack('>HHHB', tid, pid, len(resp) + 1, unit) + resp)
            await w.drain()
    except (asyncio.IncompleteReadError, ConnectionResetError):
        pass
    finally:
        w.close()


async def main(port):
    srv = await asyncio.start_server(handle, '127.0.0.1', port)
    signal.signal(signal.SIGUSR1, report)
    print('sim-victron auf', port, flush=True)
    async with srv:
        await srv.serve_forever()

if __name__ == '__main__':
    asyncio.run(main(int(sys.argv[1])))
