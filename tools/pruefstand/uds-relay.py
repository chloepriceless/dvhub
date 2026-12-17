"""TCP <-> Unix-Socket-Weiterleitung für den Rust-Prüfstand (P00, Entscheidung WUNSCH-P20-2).

  python3 uds-relay.py unix2tcp /sock/http.sock 127.0.0.1:19421   # im Container ohne Netz: Socket -> dvhub
  python3 uds-relay.py tcp2unix 127.0.0.1:19421 /sock/http.sock   # in der VM (--network host): Loopback -> Socket

Nur Standardbibliothek (der Bau-Container hat python3, kein socat). Bytes werden unverändert durchgereicht.
"""

import asyncio
import os
import sys


async def pipe(r, w):
    try:
        while True:
            d = await r.read(65536)
            if not d:
                break
            w.write(d)
            await w.drain()
    finally:
        w.close()


async def main(mode, a, b):
    async def handle(r, w):
        try:
            if mode == "tcp2unix":
                r2, w2 = await asyncio.open_unix_connection(b)
            else:
                h, p = b.rsplit(":", 1)
                r2, w2 = await asyncio.open_connection(h, int(p))
        except OSError:
            w.close()
            return
        await asyncio.gather(pipe(r, w2), pipe(r2, w), return_exceptions=True)

    if mode == "tcp2unix":
        h, p = a.rsplit(":", 1)
        if h not in ("127.0.0.1", "::1", "localhost"):
            sys.exit("uds-relay: nur Loopback erlaubt")
        srv = await asyncio.start_server(handle, h, int(p))
    elif mode == "unix2tcp":
        if os.path.exists(a):
            os.unlink(a)
        srv = await asyncio.start_unix_server(handle, a)
    else:
        sys.exit("uds-relay: Modus unix2tcp|tcp2unix")
    async with srv:
        await srv.serve_forever()


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    asyncio.run(main(*sys.argv[1:]))
