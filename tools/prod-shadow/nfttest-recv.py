import socket, sys
s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", int(sys.argv[1]))); s.listen(); s.settimeout(25)
try:
    while True:
        c, _ = s.accept(); c.settimeout(1.5); got = b""
        try:
            while True:
                b = c.recv(4096)
                if not b: break
                got += b
        except Exception: pass
        print("empfangen:", got.hex() or "<nichts>", flush=True)
except socket.timeout: pass
