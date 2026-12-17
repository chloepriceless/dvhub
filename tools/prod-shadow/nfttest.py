# Test der nft-Regeln gegen einen Loopback-Empfänger (nie gegen die GX).
import socket, sys, time
port = int(sys.argv[1])
def send(chunks, label):
    try:
        c = socket.create_connection(("127.0.0.1", port), timeout=2)
    except OSError as e:
        print("verbinden fehlgeschlagen:", label, e, flush=True); return
    c.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    for ch in chunks:
        try: c.send(ch)
        except OSError as e: print("send:", e)
        time.sleep(0.3)
    time.sleep(0.5); c.close(); print("gesendet:", label, flush=True)
rd = bytes([0,1,0,0,0,6,100,3,3,52,0,1])
send([rd], "lesen-ok")
send([bytes([0,2,0,0,0,6,100,6,10,156,0,0])], "fc6")
send([bytes([0,3,0,0,0,9,100,16,10,156,0,1,2,0,0])], "fc16")
send([rd + bytes([0,4,0,0,0,6,100,6,10,156,0,0])], "lesen+fc6-zusammen")
send([bytes([0,5,0,0,0,6,100,6]), bytes([10,156,0,0])], "fc6-geteilt")
send([bytes([0,6,0,0,0]), bytes([6,100,6,10,156,0,0])], "fc6-geteilt-kurz")
send([bytes([0,7,0,0,0,6,100,4,3,52,0,3])], "lesen-fc4-ok")
