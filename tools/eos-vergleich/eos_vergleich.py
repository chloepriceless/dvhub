#!/usr/bin/env python3
"""EOS-Vergleich: spielt das letzte Rechenpaket von DVhub gleichzeitig auf bis zu fünf EOS-Geräten nach und vergleicht
Zeiten, Zielwert, Arbeitsspeicher und CPU-Last. Anleitung: docs/EOS-VERGLEICH.md.

Der Dienst liest nur aus DVhub (GET). Die Pläne der anderen Geräte gehen nirgends hin.

    eos_vergleich.py einstellungen.json            # Dienst
    eos_vergleich.py einstellungen.json --paket p.json   # ein gespeichertes Paket einmal abspielen
"""
import argparse
import datetime as dt
import email.utils
import html
import http.server
import json
import os
import pathlib
import re
import shlex
import stat
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

SCHEMA = 1
HOECHSTENS_ZIELE = 5
PAKET_PFAD = "/api/eos/vergleichspaket"
LAUF_FRIST_S = 2 * 3600
UTC = dt.timezone.utc


def melde(text):
    print(time.strftime("%Y-%m-%d %H:%M:%S"), text, flush=True)


# --- Einstellungen --------------------------------------------------------------------------------------------------


class Einstellungsfehler(Exception):
    pass


def _adresse(url, wo):
    teile = urllib.parse.urlsplit(url if isinstance(url, str) else "")
    if teile.scheme not in ("http", "https") or not teile.hostname or teile.username or teile.query:
        raise Einstellungsfehler(f"{wo}: Adresse wie http://geraet:8503 erwartet")
    return url.rstrip("/")


def _messquelle(m, wo):
    if m is None:
        return None
    if m.get("art") == "ssh":
        # Kein führendes „-“: ssh läse es als Option.
        if not re.fullmatch(r"[A-Za-z0-9_][\w.-]*@[A-Za-z0-9][\w.:-]*", m.get("ziel", "")):
            raise Einstellungsfehler(f"{wo}: messung.ziel als benutzer@host erwartet")
    elif m.get("art") == "docker":
        if not re.fullmatch(r"[A-Za-z0-9][\w.-]*", m.get("container", "")):
            raise Einstellungsfehler(f"{wo}: messung.container fehlt")
    else:
        raise Einstellungsfehler(f"{wo}: messung.art muss ssh oder docker sein")
    takt = m.get("takt_s", 2 if m["art"] == "ssh" else 0.2)
    if isinstance(takt, bool) or not isinstance(takt, (int, float)) or not 0.1 <= takt <= 60:
        raise Einstellungsfehler(f"{wo}: messung.takt_s zwischen 0.1 und 60")
    return {**m, "prozess": m.get("prozess", "eos"), "takt_s": takt}


def lies_einstellungen(pfad, umgebung=os.environ):
    pfad = pathlib.Path(pfad)
    e = json.loads(pfad.read_text())
    ziele = e.get("ziele") or []
    if not 1 <= len(ziele) <= HOECHSTENS_ZIELE:
        raise Einstellungsfehler(f"1 bis {HOECHSTENS_ZIELE} Ziele erwartet, {len(ziele)} eingetragen")
    namen = [z.get("name") for z in ziele]
    if not all(isinstance(n, str) and n.strip() for n in namen) or len(set(namen)) != len(namen) or "DVhub" in namen:
        raise Einstellungsfehler("jedes Ziel braucht einen eigenen Namen (nicht „DVhub“)")
    ziele = [{"name": z["name"], "url": _adresse(z.get("url"), z["name"]), "messung": _messquelle(z.get("messung"), z["name"])} for z in ziele]
    d = e.get("dvhub") or {}
    if "token" in d:
        raise Einstellungsfehler("Das Token gehört nicht in die Einstellungen: DVHUB_TOKEN oder dvhub.token_datei (0600)")
    token = umgebung.get("DVHUB_TOKEN") or (lies_token(pfad.parent / d["token_datei"]) if d.get("token_datei") else None)
    return {
        "dvhub": {"url": _adresse(d.get("url"), "dvhub"), "token": token, "abfrage_s": max(2, d.get("abfrage_s", 5))} if d else None,
        "ziele": ziele,
        "protokoll": pfad.parent / e.get("protokoll", "laeufe.jsonl"),
        "seite_port": e.get("seite_port", 18610),
    }


def lies_token(pfad):
    if stat.S_IMODE(os.stat(pfad).st_mode) & 0o077:
        raise Einstellungsfehler(f"{pfad}: nur für den Besitzer lesbar machen (chmod 600)")
    token = pathlib.Path(pfad).read_text().strip()
    if not token:
        raise Einstellungsfehler(f"{pfad}: leer")
    return token


# --- HTTP -----------------------------------------------------------------------------------------------------------


class Abgelehnt(Exception):
    """Ein EOS hat eine Anfrage mit einem HTTP-Fehler beantwortet."""

    def __init__(self, status, text):
        super().__init__(f"HTTP {status}: {text}")
        self.status = status


class _KeineUmleitung(urllib.request.HTTPRedirectHandler):
    # Eine Umleitung nähme das Token an eine andere Adresse mit.
    def redirect_request(self, *_):
        return None


_OEFFNER = urllib.request.build_opener(_KeineUmleitung, urllib.request.ProxyHandler({}))


def anfrage(methode, url, rumpf=None, frist=60, kopf=None, mit_rumpf=False):
    """(JSON, Kopfzeilen). `mit_rumpf`: auch `null` als Rumpf senden."""
    daten = json.dumps(rumpf).encode() if mit_rumpf or rumpf is not None else None
    r = urllib.request.Request(url, method=methode, data=daten, headers={"Content-Type": "application/json", **(kopf or {})})
    try:
        with _OEFFNER.open(r, timeout=frist) as a:
            text = a.read()
            return (json.loads(text) if text else None), a.headers
    except urllib.error.HTTPError as f:
        with f:
            roh = f.read()[:4000].decode("utf-8", "replace")
        try:
            detail = json.loads(roh)
            detail = detail.get("detail", detail) if isinstance(detail, dict) else detail
        except ValueError:
            detail = roh
        raise Abgelehnt(f.code, (detail if isinstance(detail, str) else json.dumps(detail, ensure_ascii=False))[:600]) from None


# --- Übersetzung DVhub → EOS 0.4.2 ----------------------------------------------------------------------------------


def _akkus(anfragen):
    for a in anfragen:
        if a["path"] == "/v1/config/devices/batteries" and isinstance(a.get("body"), dict):
            yield from (g for g in a["body"].values() if isinstance(g, dict))


def reserve_art(anfragen):
    """`reserve_mode` gibt es in 0.4.2 nicht; dort ist jede Reserve eine feste Untergrenze im Fenster (DVhub: `window`,
    ohne das Feld). Weich (`planning_floor`) und Aufschlag (`load_margin`) lassen sich nicht ausdrücken."""
    hinweise = []
    for g in _akkus(anfragen):
        art = g.pop("reserve_mode", None)
        if art is not None:
            wort = {"planning_floor": "weiche Reserve", "load_margin": "Aufschlag auf den Verbrauch"}.get(art, art)
            hinweise.append(f"{wort} (reserve_mode={art}) kennt EOS 0.4.2 nicht, dort gilt die Reserve als feste Untergrenze")
    return hinweise


def reserve_wert(anfragen):
    """`penalties.battery_reserve_value` (Wert der weichen Reserve) wirkt nur zusammen mit `reserve_mode`."""
    hinweise = []
    for a in anfragen:
        if a["path"] == "/v1/config/optimization/penalties" and isinstance(a.get("body"), dict):
            if a["body"].pop("battery_reserve_value", None) is not None:
                hinweise.append("Wert der weichen Reserve (battery_reserve_value) kennt EOS 0.4.2 nicht")
    return hinweise


UEBERSETZUNGEN = [reserve_art, reserve_wert]


def uebersetze(paket):
    """(Anfragen für 0.4.2, Abweichungen). Das Paket bleibt unverändert."""
    anfragen = json.loads(json.dumps(paket["anfragen"]))
    abweichungen = [h for u in UEBERSETZUNGEN for h in u(anfragen)]
    if paket.get("dienst", {}).get("weiche_reserve_merker"):
        abweichungen.append("DVhub rechnet mit dem Merkzettel der weichen Reserve aus früheren Läufen")
    return anfragen, abweichungen


def auto_da(abwesenheiten, autos, jetzt_s, raster_s, schritte):
    """`abwesenheiten` (Zeiten je Auto, ms) → `vehicle_available` von `/v1/energy-management/run`: je Schritt, ob das Auto
    da ist. Wie im eingebauten EOS zählt die Mitte des Schritts; Autos ohne Zeiten bleiben weg (immer da)."""
    start = jetzt_s // raster_s * raster_s
    mitten = [(start + (i + 0.5) * raster_s) * 1000 for i in range(schritte)]
    return {a: [not any(von <= m < bis for von, bis in zeiten) for m in mitten] for a, zeiten in abwesenheiten.items() if zeiten and a in autos}


# --- Prüfen, was angekommen ist -------------------------------------------------------------------------------------


def _zeitpunkt(x):
    if isinstance(x, str) and re.match(r"\d{4}-\d\d-\d\d[T ]", x):
        try:
            return dt.datetime.fromisoformat(x.replace("Z", "+00:00"))
        except ValueError:
            return None
    return None


def _gleich(a, b):
    if isinstance(a, bool) or isinstance(b, bool):
        return a is b
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        return abs(a - b) <= 1e-9 * max(1.0, abs(a), abs(b))
    x, y = _zeitpunkt(a), _zeitpunkt(b)
    if x and y and (x.tzinfo is None) == (y.tzinfo is None):
        return x == y
    return a == b


def unterschiede(gesendet, steht, pfad=""):
    """Felder, die gesendet wurden, im EOS aber fehlen oder anders stehen (EOS 0.4.2 übergeht Unbekanntes ohne Fehler)."""
    if isinstance(gesendet, dict) and isinstance(steht, dict):
        for k, v in gesendet.items():
            p = f"{pfad}/{k}" if pfad else k
            if k in steht:
                yield from unterschiede(v, steht[k], p)
            elif v is not None:
                yield f"{p}: nicht übernommen (gesendet {json.dumps(v, ensure_ascii=False)[:80]})"
    elif isinstance(gesendet, list) and isinstance(steht, list) and len(gesendet) == len(steht):
        for i, (a, b) in enumerate(zip(gesendet, steht)):
            yield from unterschiede(a, b, f"{pfad}/{i}")
    elif not _gleich(gesendet, steht):
        yield f"{pfad}: gesendet {json.dumps(gesendet, ensure_ascii=False)[:80]}, steht {json.dumps(steht, ensure_ascii=False)[:80]}"


def gesendeter_baum(anfragen):
    baum = {}
    for a in anfragen:
        if a["path"].startswith("/v1/config/"):
            teile = urllib.parse.unquote(a["path"][len("/v1/config/"):]).split("/")
            knoten = baum
            for t in teile[:-1]:
                knoten = knoten.setdefault(t, {})
            knoten[teile[-1]] = json.loads(json.dumps(a.get("body")))
    return baum


# --- Arbeitsspeicher und CPU der Ziele ------------------------------------------------------------------------------

# Läuft auf dem Gerät in einer einzigen Verbindung und startet außer `sleep` nichts: gelesen wird mit Shell-Bordmitteln.
# Schließt sich die Verbindung, endet `read` und mit ihm die Schleife.
MESS_SKRIPT = r"""
name=$1; takt=$2; pid=; n=0; k=0
for d in /proc/[0-9]*; do
  c=; { read -r c < "$d/comm"; } 2>/dev/null
  if [ "$c" = "$name" ]; then pid=${d#/proc/}; n=$((n+1)); fi
done
if [ $n -ne 1 ]; then echo "F $n Prozesse heissen $name"; exit 1; fi
while read -r w _; do case $w in cpu[0-9]*) k=$((k+1));; esac; done < /proc/stat
echo "K $k $(getconf CLK_TCK 2>/dev/null || echo 100)"
(
  while :; do
    r=-; s=0
    { while read -r w v _; do case $w in VmRSS:) r=$v;; VmSwap:) s=$v;; esac; done < "/proc/$pid/status"; } 2>/dev/null
    z=; { read -r z < "/proc/$pid/stat"; } 2>/dev/null
    [ -n "$z" ] || { echo "F Prozess $name beendet"; exit 1; }
    set -- ${z##*) }
    l=-; { read -r l _ < /proc/loadavg; } 2>/dev/null
    t=-; { read -r t < /sys/class/thermal/thermal_zone0/temp; } 2>/dev/null
    echo "M $r $s ${12} ${13} ${l:--} ${t:--}"
    sleep "$takt"
  done
) &
read -r _
kill $! 2>/dev/null
"""


def lies_messzeile(zeile):
    """`M rss swap utime stime last temperatur` → dict; `None` bei anderem Inhalt."""
    t = zeile.split()
    if len(t) != 7 or t[0] != "M" or t[1] == "-":
        return None
    try:
        last = None if t[5] == "-" else float(t[5])
        temp = None if t[6] == "-" else round(int(t[6]) / 1000, 1)
        return {"rss_kb": int(t[1]), "swap_kb": int(t[2]), "ticks": int(t[3]) + int(t[4]), "last": last, "temp_c": temp}
    except ValueError:
        return None


class Messung:
    """Eine Messverbindung für einen Lauf. Scheitert sie, steht der Grund im Ergebnis und der Vergleich läuft weiter."""

    def __init__(self, quelle):
        self.punkte, self.kerne, self.hz, self.fehler = [], None, 100, None
        self.neu, self.prozess, self.takt = threading.Condition(), None, quelle["takt_s"]
        args = [quelle["prozess"], str(quelle["takt_s"])]
        if quelle["art"] == "ssh":
            fern = " ".join(shlex.quote(x) for x in ["sh", "-c", MESS_SKRIPT, "messung", *args])
            befehl = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=30", quelle["ziel"], fern]
        else:
            befehl = ["docker", "exec", "-i", quelle["container"], "sh", "-c", MESS_SKRIPT, "messung", *args]
        self.starte(befehl)

    def starte(self, befehl):
        try:
            self.prozess = subprocess.Popen(befehl, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        except OSError as f:
            self.fehler = f"{befehl[0]}: {f.strerror}"
            return
        threading.Thread(target=self._lies, daemon=True).start()

    def _lies(self):
        letzte = ""
        for zeile in iter(self.prozess.stdout.readline, ""):
            punkt = lies_messzeile(zeile)
            with self.neu:
                if punkt:
                    self.punkte.append((time.monotonic(), punkt))
                elif zeile.startswith("K "):
                    kerne, self.hz = (int(x) for x in zeile.split()[1:3])
                    self.kerne = kerne or None
                elif zeile.strip():
                    letzte = zeile.strip().removeprefix("F ")[:200]
                self.neu.notify_all()
        self.prozess.stdout.close()
        with self.neu:
            self.fehler = letzte or "Messverbindung beendet"
            self.neu.notify_all()

    def frischer_punkt(self, frist):
        """Wartet auf einen Messpunkt, der nach dem Aufruf entstand; `None` = Messung ausgefallen."""
        ab, ende = time.monotonic(), time.monotonic() + frist
        with self.neu:
            while not (self.punkte and self.punkte[-1][0] >= ab):
                rest = ende - time.monotonic()
                if self.fehler or rest <= 0:
                    self.fehler = self.fehler or "keine Messwerte"
                    return None
                self.neu.wait(rest)
            return self.punkte[-1][1]

    def schliesse(self):
        if self.prozess:
            try:
                self.prozess.stdin.close()
                self.prozess.wait(5)
            except (OSError, subprocess.TimeoutExpired):
                self.prozess.kill()


def werte_aufwand_aus(vorher, waehrend, nachher, dauer_s, kerne, hz):
    """Aufwand eines Laufs. Ohne Messpunkt während des Laufs gibt es keine Spitze (`null`), nicht den Wert davor."""
    ram = lambda p: {"rss_kb": p["rss_kb"], "swap_kb": p["swap_kb"], "summe_kb": p["rss_kb"] + p["swap_kb"]}
    spitze = max((ram(p) for p in waehrend), key=lambda r: r["summe_kb"], default=None)
    cpu_s = (nachher["ticks"] - vorher["ticks"]) / hz
    prozent = cpu_s / dauer_s * 100 if dauer_s > 0 else None
    alle = [*waehrend, nachher]
    groesste = lambda k: max((p[k] for p in alle if p[k] is not None), default=None)
    return {
        "ram_vorher": ram(vorher), "ram_spitze": spitze, "ram_nachher": ram(nachher), "messpunkte": len(waehrend),
        "cpu_s": round(cpu_s, 2), "kerne": kerne,
        "cpu_prozent_kern": None if prozent is None else round(prozent, 1),
        "cpu_prozent_maschine": None if prozent is None or not kerne else round(prozent / kerne, 1),
        "last_max": groesste("last"), "temp_max_c": groesste("temp_c"),
    }


# --- Ein Lauf auf einem Ziel ----------------------------------------------------------------------------------------


def eos_zeit(kopf):
    """Uhr des Ziels laut `Date`-Kopfzeile, sonst die eigene."""
    try:
        return email.utils.parsedate_to_datetime(kopf["Date"]).timestamp()
    except (TypeError, ValueError, KeyError):
        return time.time()


def spiele_ab(ziel, paket, messung_an=Messung):
    """Überträgt das Paket, rechnet und liefert das Ergebnis. Wirft nicht."""
    beginn = time.monotonic()
    e = {"ok": False, "abgelehnt": [], "nicht_uebernommen": [], "abweichungen": [], "aufwand": None}
    messung = None
    try:
        messung = messung_an(ziel["messung"]) if ziel["messung"] else None
        _spiele_ab(ziel["url"], paket, e, messung)
    except Abgelehnt as f:
        e["fehler"] = str(f)
    except (OSError, ValueError, KeyError, TypeError) as f:
        e["fehler"] = f"{type(f).__name__}: {f}"
    finally:
        if messung:
            if e["aufwand"] is None:
                e["messfehler"] = messung.fehler or "kein vollständiger Lauf"
            messung.schliesse()
    e["gesamt_s"] = round(time.monotonic() - beginn, 3)
    return e


def _spiele_ab(url, paket, e, messung):
    anfragen, e["abweichungen"] = uebersetze(paket)
    t = time.monotonic()
    # Alte Prognosen des Ziels verlängerten sonst die neuen.
    for spalte in sorted({s for a in anfragen if a["path"].startswith("/v1/prediction/import/") for s in a["body"]["dtypes"]}):
        try:
            anfrage("DELETE", f"{url}/v1/prediction/range?key={urllib.parse.quote(spalte)}")
        except Abgelehnt as f:
            if f.status != 404:  # 404: noch nie eine Prognose bekommen
                raise
    for a in anfragen:
        try:
            anfrage(a["method"], url + a["path"], a.get("body"), mit_rumpf="body" in a)
        except Abgelehnt as f:
            e["abgelehnt"].append(f"{a['path'].split('?')[0]}: {f}")
    config, kopf = anfrage("GET", url + "/v1/config")
    e["nicht_uebernommen"] = list(unterschiede(gesendeter_baum(anfragen), config))
    e["uebertragung_s"] = round(time.monotonic() - t, 3)
    if e["abgelehnt"]:
        e["fehler"] = "nicht gerechnet: das EOS hat Teile des Pakets abgelehnt"
        return
    lauf = dict(paket["lauf"])
    if paket.get("abwesenheiten"):
        opt = config["optimization"]
        schritte = opt.get("horizon") or opt["horizon_hours"] * 3600 // opt["interval_sec"]
        autos = config["devices"].get("electric_vehicles") or {}
        da = auto_da(paket["abwesenheiten"], autos, eos_zeit(kopf), opt["interval_sec"], schritte)
        if da:
            lauf["vehicle_available"] = da
    vorher = messung.frischer_punkt(20 + messung.takt) if messung else None
    t = time.monotonic()
    anfrage("POST", url + "/v1/energy-management/run", lauf, LAUF_FRIST_S)
    ende = time.monotonic()
    e["lauf_s"] = round(ende - t, 3)
    if vorher:
        nachher = messung.frischer_punkt(20 + messung.takt)
        if nachher:
            waehrend = [p for z, p in messung.punkte if t <= z <= ende]
            e["aufwand"] = werte_aufwand_aus(vorher, waehrend, nachher, ende - t, messung.kerne, messung.hz)
    loesung, _ = anfrage("GET", url + "/v1/energy-management/optimization/solution/OHMRAKEL42")
    e.update(
        ok=True, rechnen_s=loesung["statistics"]["seconds"], ende_suche=loesung["statistics"].get("stop"),
        durchgaenge=loesung["statistics"].get("passes"),
        ziel_eur=loesung["objective"]["total_eur"], warmstart=loesung["warm_started"], beginn_raster=loesung["start_datetime"],
    )
    e["_loesung"] = loesung


# --- Vergleich mit DVhub --------------------------------------------------------------------------------------------


def vergleiche(ziel, dvhub):
    """Verhältnis der Rechenzeiten und Abweichung des Zielwerts; `hinweise` nennt, warum ein Vergleich hinkt."""
    v = {"rechnen_verhaeltnis": None, "ziel_abweichung_eur": None, "gleicher_start": None, "hinweise": []}
    if not ziel.get("ok"):
        return v
    if not dvhub:
        v["hinweise"].append("Ergebnis von DVhub unbekannt")
        return v
    if not dvhub.get("ok"):
        v["hinweise"].append(f"DVhubs Lauf scheiterte: {dvhub.get('fehler')}")
        return v
    v["gleicher_start"] = ziel["warmstart"] == dvhub["warmstart"]
    if dvhub["rechnen_s"]:
        v["rechnen_verhaeltnis"] = round(ziel["rechnen_s"] / dvhub["rechnen_s"], 3)
    v["ziel_abweichung_eur"] = round(ziel["ziel_eur"] - dvhub["ziel_eur"], 6)
    if not v["gleicher_start"]:
        v["hinweise"].append("eines rechnete mit Warmstart, das andere ohne")
    if not _gleich(ziel["beginn_raster"], dvhub["beginn_raster"]):
        v["hinweise"].append("das Ziel begann in einer anderen Viertelstunde")
    a, b = ziel.get("durchgaenge"), dvhub.get("durchgaenge")
    if a and b and a != b:
        v["hinweise"].append(f"unterschiedlich viel Arbeit: {a} Suchdurchgänge gegen {b} bei DVhub")
    v["hinweise"] += ziel["abweichungen"] + ziel["nicht_uebernommen"]
    return v


class Vergleich:
    """Verteilt Pakete, wartet auf DVhubs Ergebnis und schreibt je Paket und Ziel eine Zeile."""

    def __init__(self, ziele, protokoll, abspielen=spiele_ab):
        self.ziele, self.protokoll, self.abspielen = ziele, pathlib.Path(protokoll), abspielen
        self.sperre = threading.RLock()
        self.laeuft = {}  # Ziel → Kennung
        self.beginn, self.dvhub, self.wartet = {}, {}, []
        self.kennung = None
        self.zeilen = []
        self.stand = "noch nicht mit DVhub verbunden"
        if self.protokoll.exists():
            for z in self.protokoll.read_text().splitlines()[-2000:]:
                try:
                    self.zeilen.append(json.loads(z))
                except ValueError:
                    continue  # abgeschnittene letzte Zeile nach einem Stromausfall

    def neues_paket(self, paket):
        """Startet das Paket auf jedem freien Ziel; ein beschäftigtes überspringt es."""
        k = paket["kennung"]
        with self.sperre:
            self.kennung, self.beginn[k] = k, paket["beginn"]
            for z in self.ziele:
                if z["name"] in self.laeuft:
                    self._ablegen(k, z["name"], {"ok": False, "uebersprungen": True, "fehler": f"rechnet noch an {self.laeuft[z['name']]}"})
                else:
                    self.laeuft[z["name"]] = k
                    threading.Thread(target=self._lauf, args=(z, paket), daemon=True).start()

    def _lauf(self, ziel, paket):
        try:
            e = self.abspielen(ziel, paket)
        except Exception as f:  # noqa: BLE001 – ein Fehler hier darf das Ziel nicht für immer belegen
            e = {"ok": False, "fehler": f"{type(f).__name__}: {f}"}
        e.pop("_loesung", None)
        with self.sperre:
            self.laeuft.pop(ziel["name"], None)
            self._ablegen(paket["kennung"], ziel["name"], e)

    def _ablegen(self, kennung, name, ergebnis):
        self.wartet.append((kennung, name, ergebnis))
        self._schreibe_fertige()

    def dvhub_ergebnis(self, kennung, ergebnis):
        with self.sperre:
            if kennung in self.beginn and kennung not in self.dvhub:
                self.dvhub[kennung] = ergebnis
                self._schreibe_fertige()

    def verloren(self, ausser):
        """Neues Paket da: Ergebnisse älterer Läufe, die DVhub nicht mehr liefert, kommen nicht mehr."""
        with self.sperre:
            for k in self.beginn:
                if k != ausser:
                    self.dvhub.setdefault(k, None)
            self._schreibe_fertige()

    def _schreibe_fertige(self):
        fertig = [w for w in self.wartet if w[0] in self.dvhub]
        self.wartet = [w for w in self.wartet if w[0] not in self.dvhub]
        for kennung, name, e in fertig:
            d = self.dvhub[kennung]
            zeile = {"kennung": kennung, "beginn": self.beginn[kennung], "ziel": name, "ergebnis": e, "dvhub": d}
            zeile["vergleich"] = vergleiche(e, d) if not e.get("uebersprungen") else None
            self.zeilen.append(zeile)
            with self.protokoll.open("a") as f:
                f.write(json.dumps(zeile, ensure_ascii=False) + "\n")
            melde(kurz(zeile))
        # Nur was noch läuft oder wartet, bleibt im Speicher.
        offen = {w[0] for w in self.wartet} | set(self.laeuft.values()) | {self.kennung}
        for d in (self.beginn, self.dvhub):
            for k in [k for k in d if k not in offen]:
                del d[k]
        del self.zeilen[:-2000]

    def fertig(self):
        with self.sperre:
            return not self.laeuft


def kurz(z):
    e = z["ergebnis"]
    if not e.get("ok"):
        grund = "; ".join([e.get("fehler", "?"), *e.get("abgelehnt", [])])
        return f"{z['ziel']}: {'übersprungen, ' if e.get('uebersprungen') else 'FEHLER '}{grund}"
    v = z["vergleich"]
    text = f"{z['ziel']}: Lauf {e['lauf_s']} s, rechnen {e['rechnen_s']} s ({'warm' if e['warmstart'] else 'kalt'}), Ziel {e['ziel_eur']:.4f} €"
    if v["ziel_abweichung_eur"] is not None:
        text += f", gegen DVhub ×{v['rechnen_verhaeltnis']}, {v['ziel_abweichung_eur']:+.4f} €"
    return text + ("".join(f"\n    ! {h}" for h in v["hinweise"]))


# --- Seite ----------------------------------------------------------------------------------------------------------


def _mittel(werte):
    werte = [w for w in werte if w is not None]
    return sum(werte) / len(werte) if werte else None


def tabelle(zeilen, namen):
    """Je Gerät eine Zeile; DVhub zuerst. Kalt- und Warmstart getrennt, Verhältnis nur aus Läufen mit gleichem Start."""
    laeufe = {z["kennung"]: z["dvhub"] for z in zeilen if z.get("dvhub")}
    aus = [_geraet("DVhub", [{**d, "lauf_s": d["dauer_ms"] / 1000} for d in laeufe.values()], [], 0)]
    for n in namen:
        eigene = [z for z in zeilen if z["ziel"] == n]
        uebersprungen = sum(bool(z["ergebnis"].get("uebersprungen")) for z in eigene)
        gerechnet = [z for z in eigene if not z["ergebnis"].get("uebersprungen")]
        aus.append(_geraet(n, [z["ergebnis"] for z in gerechnet], [z["vergleich"] for z in gerechnet], uebersprungen))
    return aus


def _geraet(name, ergebnisse, vergleiche_, uebersprungen):
    ok = [e for e in ergebnisse if e.get("ok")]
    letzter = ergebnisse[-1] if ergebnisse else None
    zeiten = lambda warm: _mittel([e["rechnen_s"] for e in ok if e["warmstart"] is warm])
    return {
        "name": name, "laeufe": len(ok), "fehler": len(ergebnisse) - len(ok), "uebersprungen": uebersprungen, "letzter": letzter,
        "mittel_kalt_s": zeiten(False), "mittel_warm_s": zeiten(True), "mittel_lauf_s": _mittel([e["lauf_s"] for e in ok]),
        "verhaeltnis": 1.0 if name == "DVhub" and ok else _mittel([v["rechnen_verhaeltnis"] for v in vergleiche_ if v and v["gleicher_start"]]),
        "letzter_vergleich": vergleiche_[-1] if vergleiche_ else None,
        "aufwand": (letzter or {}).get("aufwand"),
    }


def _zahl(x, stellen=1, einheit=""):
    return "–" if x is None else f"{x:.{stellen}f}".replace(".", ",") + einheit


def _ram(r):
    if not r:
        return "nicht gemessen"
    swap = f" ({_zahl(r['swap_kb'] / 1024)} ausgelagert)" if r["swap_kb"] else ""
    return _zahl(r["summe_kb"] / 1024, 1, " MB") + swap


def seite(zeilen, namen, stand, laeuft):
    kopf = ["Gerät", "Letzter Lauf", "davon rechnen", "Start", "Mittel kalt", "Mittel warm", "× DVhub", "Ziel gegen DVhub", "RAM vorher",
            "RAM Spitze", "CPU (ein Kern)", "CPU (Gerät)", "Last / Temperatur", "Läufe", "Hinweise"]
    reihen = []
    for g in tabelle(zeilen, namen):
        e, a, v = g["letzter"] or {}, g["aufwand"], g["letzter_vergleich"] or {}
        ohne = "nicht gemessen"
        hinweise = [*([e["fehler"]] if e.get("fehler") else []), *e.get("abgelehnt", []), *v.get("hinweise", [])]
        if e.get("messfehler"):
            hinweise.append(f"Messung: {e['messfehler']}")
        if g["name"] == "DVhub":
            if a and a.get("ram_vorher"):
                hinweise.append(f"RAM und CPU: ganzer DVhub-Prozess, Zuwachs im Lauf {_zahl(a['ram_zuwachs_spitze_kb'] / 1024, 1, ' MB')}")
        if g["name"] in laeuft:
            hinweise.insert(0, "rechnet gerade")
        prozent = lambda k: _zahl(a[k], 0, " %") if a and a.get(k) is not None else ohne
        temperatur = f"{_zahl(a.get('last_max'), 2)} / {_zahl(a.get('temp_max_c'), 1, ' °C')}" if a and "last_max" in a else ohne
        zellen = [
            g["name"], _zahl(e.get("lauf_s"), 2, " s"), _zahl(e.get("rechnen_s"), 2, " s"),
            {True: "warm", False: "kalt"}.get(e.get("warmstart"), "–"), _zahl(g["mittel_kalt_s"], 2, " s"), _zahl(g["mittel_warm_s"], 2, " s"),
            _zahl(g["verhaeltnis"], 2), _zahl(v.get("ziel_abweichung_eur"), 4, " €"), _ram(a and a.get("ram_vorher")), _ram(a and a.get("ram_spitze")),
            prozent("cpu_prozent_kern"), prozent("cpu_prozent_maschine"), temperatur,
            f"{g['laeufe']} ok, {g['fehler']} Fehler, {g['uebersprungen']} übersprungen", " · ".join(hinweise),
        ]
        reihen.append("<tr>" + "".join(f"<td>{html.escape(str(z))}</td>" for z in zellen) + "</tr>")
    return f"""<!doctype html><html lang="de"><meta charset="utf-8"><meta http-equiv="refresh" content="10"><title>EOS-Vergleich</title>
<style>body{{font:15px system-ui;margin:2em;color-scheme:light dark}}div{{overflow-x:auto}}table{{border-collapse:collapse}}
th,td{{padding:.4em .8em;border-bottom:1px solid #8885;text-align:left;vertical-align:top;font-variant-numeric:tabular-nums}}</style>
<h1>EOS-Vergleich</h1><p>{html.escape(stand)}</p><div><table><tr>{"".join(f"<th>{k}</th>" for k in kopf)}</tr>{"".join(reihen)}</table></div>
<p>„× DVhub“ vergleicht die reine Rechenzeit, nur aus Läufen mit gleichem Start (beide kalt oder beide warm).</p></html>"""


def starte_seite(vergleich, port):
    class H(http.server.BaseHTTPRequestHandler):
        def do_GET(self):  # noqa: N802
            # Fremde Namen, die auf 127.0.0.1 zeigen (DNS-Rebinding), bekommen nichts.
            if (self.headers.get("Host") or "").rsplit(":", 1)[0] not in ("127.0.0.1", "localhost") or self.path != "/":
                self.send_error(404)
                return
            with vergleich.sperre:
                text = seite(vergleich.zeilen, [z["name"] for z in vergleich.ziele], vergleich.stand, dict(vergleich.laeuft)).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(text)

        def log_message(self, *_):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), H)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


# --- Dienst ---------------------------------------------------------------------------------------------------------


def frage_dvhub(dvhub, vergleich):
    """Eine Abfrage (nur GET): neues Paket verteilen, Ergebnis nachtragen."""
    frage = "?" + urllib.parse.urlencode({"kennung": vergleich.kennung}) if vergleich.kennung else ""
    antwort, _ = anfrage("GET", dvhub["url"] + PAKET_PFAD + frage, kopf={"Authorization": f"Bearer {dvhub['token']}"}, frist=30)
    if antwort.get("paket") is None:
        return antwort.get("hinweis", "noch kein Paket")
    if antwort.get("schema") != SCHEMA:
        raise ValueError(f"DVhub liefert Paketform {antwort.get('schema')}, dieser Dienst kennt {SCHEMA}")
    paket, vorher = antwort["paket"], antwort.get("vorheriges")
    if vorher:
        vergleich.dvhub_ergebnis(vorher["kennung"], vorher["ergebnis"])
    if paket["kennung"] != vergleich.kennung:
        vergleich.verloren(paket["kennung"])
        # Vom Lauf vor dem Start des Dienstes ist die Zeit vorbei: ein altes Paket gälte für andere Viertelstunden.
        alter = time.time() - _zeitpunkt(paket["beginn"]).timestamp()
        if alter > 300:
            return f"letzter Lauf von DVhub vor {alter / 60:.0f} min, warte auf den nächsten"
        vergleich.neues_paket(paket)
    if paket.get("ergebnis"):
        vergleich.dvhub_ergebnis(paket["kennung"], paket["ergebnis"])
    return f"verbunden, letztes Paket {paket['kennung']}"


def dienst(e):
    if not e["dvhub"] or not e["dvhub"]["token"]:
        raise Einstellungsfehler("DVhub-Adresse oder Token fehlt (DVHUB_TOKEN oder dvhub.token_datei)")
    vergleich = Vergleich(e["ziele"], e["protokoll"])
    starte_seite(vergleich, e["seite_port"])
    melde(f"Seite: http://127.0.0.1:{e['seite_port']}/ · Ziele: {', '.join(z['name'] for z in e['ziele'])}")
    while True:
        pause = e["dvhub"]["abfrage_s"]
        try:
            stand = frage_dvhub(e["dvhub"], vergleich)
        except Abgelehnt as f:
            stand, pause = f"DVhub lehnt ab: {f}", 60  # falsches Token oder Schalter aus: nicht im Sekundentakt anklopfen
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as f:
            stand, pause = f"DVhub nicht lesbar: {type(f).__name__}: {f}", 30
        if stand != vergleich.stand:
            melde(stand)
            vergleich.stand = stand
        time.sleep(pause)


def einmal(e, datei, loesungen=None):
    """Spielt ein gespeichertes Paket (Antwort der Route) auf allen Zielen gleichzeitig ab."""
    antwort = json.loads(pathlib.Path(datei).read_text())

    def abspielen(ziel, paket):
        r = spiele_ab(ziel, paket)
        if loesungen and "_loesung" in r:
            pathlib.Path(loesungen).mkdir(parents=True, exist_ok=True)
            (pathlib.Path(loesungen) / f"{ziel['name']}.json").write_text(json.dumps(r["_loesung"]))
        return r

    vergleich = Vergleich(e["ziele"], e["protokoll"], abspielen)
    vergleich.neues_paket(antwort["paket"])
    vergleich.dvhub_ergebnis(antwort["paket"]["kennung"], antwort["paket"].get("ergebnis"))
    while not vergleich.fertig():
        time.sleep(0.1)
    return vergleich


def main():
    a = argparse.ArgumentParser(description="EOS-Vergleich (docs/EOS-VERGLEICH.md)")
    a.add_argument("einstellungen")
    a.add_argument("--paket", help="gespeicherte Antwort der Route einmal abspielen statt DVhub zu fragen")
    a.add_argument("--loesungen", help="Ordner für die Lösungen der Ziele (nur mit --paket)")
    a = a.parse_args()
    try:
        e = lies_einstellungen(a.einstellungen)
        if a.paket:
            einmal(e, a.paket, a.loesungen)
        else:
            dienst(e)
    except (Einstellungsfehler, OSError, ValueError) as f:
        sys.exit(f"eos-vergleich: {f}")
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
