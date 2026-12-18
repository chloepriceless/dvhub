#!/usr/bin/env python3
"""VM-Treiber für die Abnahme „autarq-180“: ganze Maschine mit qemu-system-arm (virt, Cortex-A7, 2 Kerne, 512 MB, kein
Swap), nie qemu-user. Die Original-Platten bleiben unverändert: die Systemplatte kommt als qcow2-Overlay (-b), die
Datenplatte („SD-Karte“, /dev/vdb) ebenfalls als Overlay oder leer. Konsole und Datei-Server nur auf 127.0.0.1.

  vm.py overlay            Overlays anlegen (Arbeitsordner AUTARQ_WORK)
  vm.py start [--nice]     VM starten (Hintergrund), bis Login warten
  vm.py run "<befehl>" [s] Befehl in der VM ausführen, Ausgabe und [rc=N]
  vm.py push <datei> <ziel>  Datei vom Mac in die VM (HTTP auf 127.0.0.1, Gast holt von 10.0.2.2)
  vm.py pull <datei-in-vm> <ziel>  Datei aus der VM holen
  vm.py stop               sauber herunterfahren
Umgebung: AUTARQ_WORK (Arbeitsordner), AUTARQ_BASE (Ordner mit disk.qcow2, vmlinuz-lts, initramfs-lts; Vorgabe
~/Projects/eos-bench/autarq-a7/vm), AUTARQ_SD (Datenplatte als Vorlage, optional), AUTARQ_SD_GB (leere Datenplatte, 6).
"""
import os, re, socket, subprocess, sys, threading, time, http.server, functools

WORK = os.path.expanduser(os.environ.get('AUTARQ_WORK', '/tmp/dvhub-fixtures/autarq'))
BASE = os.path.expanduser(os.environ.get('AUTARQ_BASE', '~/Projects/eos-bench/autarq-a7/vm'))
SD_TPL = os.environ.get('AUTARQ_SD', '')
SD_GB = os.environ.get('AUTARQ_SD_GB', '6')
CORES = os.environ.get('AUTARQ_HOST_CORES', '4')
QEMU, QIMG = '/opt/homebrew/bin/qemu-system-arm', '/opt/homebrew/bin/qemu-img'
PROMPT = '__VMOK__'
SYS, SD = f'{WORK}/sys.qcow2', f'{WORK}/sd.qcow2'
PORT_FILE, PID_FILE, LOG = f'{WORK}/port', f'{WORK}/pid', f'{WORK}/konsole.log'


def free_port():
    s = socket.socket(); s.bind(('127.0.0.1', 0)); p = s.getsockname()[1]; s.close(); return p


def overlay(fresh=False):
    os.makedirs(WORK, exist_ok=True)
    if fresh:
        for f in (SYS, SD):
            if os.path.exists(f): os.remove(f)
    if not os.path.exists(SYS):
        subprocess.check_call([QIMG, 'create', '-q', '-f', 'qcow2', '-b', f'{BASE}/disk.qcow2', '-F', 'qcow2', SYS])
    if not os.path.exists(SD):
        if SD_TPL:
            subprocess.check_call([QIMG, 'create', '-q', '-f', 'qcow2', '-b', SD_TPL, '-F', 'qcow2', SD])
        else:
            subprocess.check_call([QIMG, 'create', '-q', '-f', 'qcow2', SD, f'{SD_GB}G'])


class Console:
    def __init__(self, port):
        self.s = None
        for _ in range(150):
            try:
                self.s = socket.create_connection(('127.0.0.1', port), timeout=5); break
            except OSError:
                time.sleep(0.2)
        self.buf = ''
        self.log = open(LOG, 'a', errors='replace')

    def read_until(self, pattern, timeout):
        end = time.time() + timeout
        rx = re.compile(pattern)
        while time.time() < end:
            m = rx.search(self.buf)
            if m:
                out = self.buf[:m.end()]; self.buf = self.buf[m.end():]; return out
            self.s.settimeout(max(0.1, min(2, end - time.time())))
            try:
                d = self.s.recv(65536)
            except socket.timeout:
                continue
            if not d:
                break
            t = d.decode('utf-8', 'replace'); self.buf += t; self.log.write(t); self.log.flush()
        raise TimeoutError(f'nicht gesehen: {pattern!r}; Ende: {self.buf[-400:]!r}')

    def send(self, line):
        self.s.sendall((line + '\n').encode())

    def login(self, timeout=900):
        self.read_until(r'login: ', timeout)
        self.send('root'); time.sleep(1)
        self.send(f"export PS1='{PROMPT} '; stty -echo 2>/dev/null; echo READY_$$")
        self.read_until(r'READY_\d+', 60); self.read_until(PROMPT, 30)

    def run(self, cmd, timeout=1800):
        tag = f'END{int(time.time()*1000) % 10**9}'
        self.send(f'{cmd}; echo "{tag} rc=$?"')
        out = self.read_until(rf'{tag} rc=\d+', timeout)
        self.read_until(PROMPT, 30)
        return out


def start():
    overlay()
    port = free_port()
    root = open(f'{BASE}/root-dev').read().strip() if os.path.exists(f'{BASE}/root-dev') else '/dev/vda2'
    append = f'console=ttyAMA0 root={root} rootfstype=ext4 modules=ext4,virtio_blk,virtio_net rw'
    args = ['nice', '-n', '10', QEMU, '-M', 'virt', '-cpu', 'cortex-a7', '-smp', '2', '-m', '512',
            '-kernel', f'{BASE}/vmlinuz-lts', '-initrd', f'{BASE}/initramfs-lts', '-append', append,
            # virtio-mmio zählt rückwärts: zuerst deklarierte Platte wird vdb, die zuletzt deklarierte vda
            '-drive', f'file={SD},if=none,id=d1,format=qcow2', '-device', 'virtio-blk-device,drive=d1',
            '-drive', f'file={SYS},if=none,id=d0,format=qcow2', '-device', 'virtio-blk-device,drive=d0',
            '-netdev', 'user,id=n0,restrict=off', '-device', 'virtio-net-device,netdev=n0',
            '-display', 'none', '-monitor', 'none', '-accel', f'tcg,thread=multi',
            '-serial', f'tcp:127.0.0.1:{port},server=on,wait=on']
    p = subprocess.Popen(args, stdout=open(f'{WORK}/qemu.out', 'w'), stderr=subprocess.STDOUT, start_new_session=True)
    open(PID_FILE, 'w').write(str(p.pid)); open(PORT_FILE, 'w').write(str(port))
    c = Console(port); c.login()
    print('bereit, port', port, 'pid', p.pid); c.s.close()


def conn():
    port = int(open(PORT_FILE).read())
    c = Console.__new__(Console); c.buf = ''; c.log = open(LOG, 'a', errors='replace')
    c.s = socket.create_connection(('127.0.0.1', port), timeout=5)
    c.send('')
    try:
        c.read_until(PROMPT, 90)
    except TimeoutError:
        c.send(f"export PS1='{PROMPT} '"); c.read_until(PROMPT, 90)
    return c


def run(cmd, timeout=3600):
    c = conn(); out = c.run(cmd, timeout); c.s.close()
    out = re.sub(r'END\d+ rc=(\d+)', r'[rc=\1]', out)
    print(out.replace('\r', ''))
    m = re.search(r'\[rc=(\d+)\]', out)
    return int(m.group(1)) if m else 1


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *a): pass


def push(src, dst):
    d, f = os.path.dirname(os.path.abspath(src)), os.path.basename(src)
    srv = http.server.ThreadingHTTPServer(('127.0.0.1', 0), functools.partial(Quiet, directory=d))
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    rc = run(f'wget -q -O {dst} http://10.0.2.2:{srv.server_address[1]}/{f} && ls -la {dst}', 7200)
    srv.shutdown(); return rc


def pull(src, dst):
    srv = socket.socket(); srv.bind(('127.0.0.1', 0)); srv.listen(1); hp = srv.getsockname()[1]
    c = conn(); tag = f'PULL{int(time.time())%10**6}'
    c.send(f'nc 10.0.2.2 {hp} < {src}; echo {tag}_$?')
    srv.settimeout(120); k, _ = srv.accept()
    with open(dst, 'wb') as fh:
        while True:
            d = k.recv(1 << 20)
            if not d: break
            fh.write(d)
    k.close(); srv.close()
    c.read_until(rf'{tag}_\d+', 300); c.read_until(PROMPT, 30); c.s.close()
    print(dst, os.path.getsize(dst))


def stop():
    pid = int(open(PID_FILE).read())
    try:
        s = socket.create_connection(('127.0.0.1', int(open(PORT_FILE).read())), timeout=5); s.sendall(b'\nsync; poweroff\n'); s.close()
        for _ in range(180):
            os.kill(pid, 0); time.sleep(1)
        os.kill(pid, 15)
    except (ProcessLookupError, OSError):
        print('gestoppt')


if __name__ == '__main__':
    a = sys.argv[1:]
    if a[:1] == ['overlay']: overlay('--fresh' in a)
    elif a[:1] == ['start']: start()
    elif a[:1] == ['run']: sys.exit(run(a[1], int(a[2]) if len(a) > 2 else 3600))
    elif a[:1] == ['push']: sys.exit(push(a[1], a[2]))
    elif a[:1] == ['pull']: pull(a[1], a[2])
    elif a[:1] == ['stop']: stop()
    else: print(__doc__)
