"""Modbus-TCP-Attrappe für alle Herstellerprofile (Schatten P05 Runde 6): beantwortet FC 1/2/3/4 für JEDE Unit und
JEDE Adresse mit festen Werten (eingefroren, nur aus Funktionscode, Unit und Adresse berechnet). Läuft unverändert auf
dem Mac (Node-Seite) und im Bau-Container (Rust-Seite, dort gibt es kein node) – beide Seiten lesen also dieselben
Register. Schreibende Codes (5/6/15/16) werden normal bestätigt, ändern nichts und landen im Schreib-Protokoll
(Nachweis: Rust 1.1-dev schreibt nie). Nur 127.0.0.1.
  python3 sim_alle.py <port> <schreib-protokoll> [mild|wild]
Formeln:
  mild: Wort = 1 + (7*Adresse + 13*Unit + 3*FC) mod 997     (kleine positive Werte, Normalfall)
  wild: Wort = ((Adresse*40503 + Unit*2654435 + FC*97) >> 3) & 0xFFFF   (voller Bereich: Vorzeichen, Sperrwerte)"""
import socketserver, struct, sys, threading

PORT, WRITES = int(sys.argv[1]), sys.argv[2]
VARIANT = sys.argv[3] if len(sys.argv) > 3 else "mild"
LOCK = threading.Lock()


def word(fc, unit, addr):
    if VARIANT == "wild":
        return ((addr * 40503 + unit * 2654435 + fc * 97) >> 3) & 0xFFFF
    return 1 + (7 * addr + 13 * unit + 3 * fc) % 997


def log_write(unit, fc, body):
    with LOCK, open(WRITES, "a") as f:
        f.write(f"unit={unit} fc={fc} body={body.hex()}\n")


class Handler(socketserver.BaseRequestHandler):
    def recv_exact(self, n):
        buf = b""
        while len(buf) < n:
            c = self.request.recv(n - len(buf))
            if not c:
                return None
            buf += c
        return buf

    def handle(self):
        while True:
            head = self.recv_exact(7)
            if head is None:
                return
            tid, proto, length, unit = struct.unpack(">HHHB", head)
            pdu = self.recv_exact(length - 1)
            if pdu is None or not pdu:
                return
            fc = pdu[0]
            if fc in (3, 4) and len(pdu) >= 5:
                addr, qty = struct.unpack(">HH", pdu[1:5])
                if not 1 <= qty <= 125 or addr + qty > 0x10000:
                    resp = bytes([fc | 0x80, 3])
                else:
                    data = b"".join(struct.pack(">H", word(fc, unit, addr + i)) for i in range(qty))
                    resp = bytes([fc, len(data)]) + data
            elif fc in (1, 2) and len(pdu) >= 5:
                addr, qty = struct.unpack(">HH", pdu[1:5])
                if not 1 <= qty <= 2000 or addr + qty > 0x10000:
                    resp = bytes([fc | 0x80, 3])
                else:
                    bits = [word(fc, unit, addr + i) & 1 for i in range(qty)]
                    out = bytearray((qty + 7) // 8)
                    for i, b in enumerate(bits):
                        out[i // 8] |= b << (i % 8)
                    resp = bytes([fc, len(out)]) + bytes(out)
            elif fc in (5, 6) and len(pdu) >= 5:
                log_write(unit, fc, pdu[1:])
                resp = pdu[:5]
            elif fc in (15, 16) and len(pdu) >= 5:
                log_write(unit, fc, pdu[1:])
                resp = pdu[:5]
            else:
                resp = bytes([fc | 0x80, 1])
            self.request.sendall(struct.pack(">HHHB", tid, proto, len(resp) + 1, unit) + resp)


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


if __name__ == "__main__":
    open(WRITES, "a").close()
    with Server(("127.0.0.1", PORT), Handler) as s:
        s.serve_forever()
