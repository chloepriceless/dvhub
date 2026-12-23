#!/usr/bin/env python3
"""Tests des EOS-Vergleichs ohne Netz und ohne Gerät: python3 tools/eos-vergleich/test_eos_vergleich.py"""
import http.server
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import eos_vergleich as v  # noqa: E402

v.melde = lambda _: None
START = "2026-12-14T04:00:00Z"


class Server:
    """Kleiner HTTP-Server: `antwort(methode, pfad, rumpf, kopf)` → (Status, JSON)."""

    def __init__(self, antwort):
        aussen = self
        self.anfragen = []

        class H(http.server.BaseHTTPRequestHandler):
            def _alle(self):
                n = int(self.headers.get("Content-Length") or 0)
                rumpf = json.loads(self.rfile.read(n)) if n else None
                aussen.anfragen.append((self.command, self.path, rumpf))
                status, daten = antwort(self.command, self.path, rumpf, self.headers)
                text = json.dumps(daten).encode()
                self.send_response(status)
                if status == 302:
                    self.send_header("Location", daten)
                self.send_header("Content-Length", str(len(text)))
                self.end_headers()
                self.wfile.write(text)

            do_GET = do_PUT = do_POST = do_DELETE = _alle

            def log_message(self, *_):
                pass

        self.s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=self.s.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.s.server_port}"


class Eos:
    """EOS 0.4.2 im Kleinen: übergeht `reserve_mode` und lehnt auf Wunsch einen Pfad ab."""

    def __init__(self, dauer=0.0, lehnt_ab=None, warm=False):
        self.config, self.dauer, self.lehnt_ab, self.warm, self.lauf = {}, dauer, lehnt_ab, warm, None
        self.server = Server(self.antwort)
        self.ziel = {"name": "t", "url": self.server.url, "messung": None}

    def antwort(self, m, pfad, rumpf, _):
        if self.lehnt_ab and self.lehnt_ab in pfad:
            return 400, {"detail": "Input should be 900 or 3600"}
        if m == "PUT" and pfad.startswith("/v1/config/"):
            knoten, teile = self.config, pfad[len("/v1/config/"):].split("/")
            for t in teile[:-1]:
                knoten = knoten.setdefault(t, {})
            if teile[-1] == "batteries":
                rumpf = {k: {a: b for a, b in g.items() if a != "reserve_mode"} for k, g in rumpf.items()}
            knoten[teile[-1]] = rumpf
        if pfad == "/v1/energy-management/run":
            self.lauf = rumpf
            time.sleep(self.dauer)
        if pfad.endswith("/OHMRAKEL42"):
            return 200, {"statistics": {"seconds": 2.0, "stop": "converged"}, "objective": {"total_eur": 1.5}, "warm_started": self.warm,
                         "start_datetime": "2026-12-14T05:00:00+01:00"}
        return 200, self.config if m == "GET" else {}


def paket(kennung="k1", **mehr):
    def put(pfad, rumpf):
        return {"method": "PUT", "path": pfad, "body": rumpf}

    return {
        "kennung": kennung, "beginn": START, "lauf": {"soc": {"battery1": 50}}, "abwesenheiten": {}, "ausgelassen": [],
        "dienst": {"nicht_planbare_geraete_weglassen": True, "weiche_reserve_merker": False}, "ergebnis": None,
        "anfragen": [
            put("/v1/config/devices/batteries", {"battery1": {"reserve_soc_percentage": 30, "min_soc_percentage": 10}}),
            put("/v1/config/devices/electric_vehicles", {"ev11": {}}),
            put("/v1/config/devices/grid_connection/export_limit_w", None),
            put("/v1/config/optimization/interval_sec", 900),
            put("/v1/config/optimization/horizon_hours", 1),
            put("/v1/prediction/import/LoadImport?force_enable=true", {"data": {}, "dtypes": {"loadforecast_power_w": "float64"}}),
            {"method": "PUT", "path": "/v1/measurement/value?key=a&value=1&datetime=x"},
        ], **mehr,
    }


DVHUB = {"ok": True, "dauer_ms": 4100, "rechnen_s": 4.0, "ziel_eur": 1.25, "warmstart": False, "beginn_raster": "2026-12-14T04:00:00+00:00", "fehler": None}


class Einstellungen(unittest.TestCase):
    def setUp(self):
        self.ordner = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.ordner)

    def lies(self, umgebung=None, **e):
        e.setdefault("ziele", [{"name": "a", "url": "http://a:8503"}])
        (self.ordner / "e.json").write_text(json.dumps(e))
        return v.lies_einstellungen(self.ordner / "e.json", umgebung or {})

    def test_beispiel_ist_gueltig(self):
        beispiel = pathlib.Path(v.__file__).parent / "einstellungen.beispiel.json"
        self.assertEqual(len(v.lies_einstellungen(beispiel, {"DVHUB_TOKEN": "x"})["ziele"]), 3)

    def test_grenzen(self):
        ziel = lambda n: {"name": f"z{n}", "url": "http://a:8503"}
        self.assertEqual(len(self.lies(ziele=[ziel(i) for i in range(5)])["ziele"]), 5)
        for ziele in ([], [ziel(i) for i in range(6)], [ziel(1), ziel(1)], [{"name": "a", "url": "ftp://a"}], [{"name": "DVhub", "url": "http://a"}]):
            with self.assertRaises(v.Einstellungsfehler, msg=ziele):
                self.lies(ziele=ziele)

    def test_messquelle(self):
        for m in ({"art": "ssh", "ziel": "-oProxyCommand=x@y"}, {"art": "ssh"}, {"art": "docker"}, {"art": "snmp"}, {"art": "docker", "container": "a", "takt_s": 0}):
            with self.assertRaises(v.Einstellungsfehler, msg=m):
                self.lies(ziele=[{"name": "a", "url": "http://a:1", "messung": m}])

    def test_token_nur_aus_umgebung_oder_geschuetzter_datei(self):
        d = {"url": "http://d:8080", "token_datei": "t"}
        (self.ordner / "t").write_text("geheim\n")
        os.chmod(self.ordner / "t", 0o644)
        with self.assertRaises(v.Einstellungsfehler) as f:
            self.lies(dvhub=d)
        self.assertNotIn("geheim", str(f.exception))
        os.chmod(self.ordner / "t", 0o600)
        self.assertEqual(self.lies(dvhub=d)["dvhub"]["token"], "geheim")
        self.assertEqual(self.lies({"DVHUB_TOKEN": "u"}, dvhub=d)["dvhub"]["token"], "u")
        with self.assertRaises(v.Einstellungsfehler):
            self.lies(dvhub={"url": "http://d:8080", "token": "geheim"})


class Uebersetzung(unittest.TestCase):
    def test_reserve_art(self):
        for art, hinweise in (("planning_floor", 1), ("load_margin", 1), (None, 0)):
            p = paket()
            if art:
                p["anfragen"][0]["body"]["battery1"]["reserve_mode"] = art
            anfragen, h = v.uebersetze(p)
            self.assertEqual(len(h), hinweise, art)
            self.assertEqual(anfragen[0]["body"]["battery1"], {"reserve_soc_percentage": 30, "min_soc_percentage": 10})
            self.assertEqual("reserve_mode" in p["anfragen"][0]["body"]["battery1"], bool(art), "Paket verändert")

    def test_reserve_wert(self):
        p = paket()
        p["anfragen"].append({"method": "PUT", "path": "/v1/config/optimization/penalties", "body": {"ev_soc_miss": 10, "battery_reserve_value": 0.3}})
        anfragen, h = v.uebersetze(p)
        self.assertEqual((anfragen[-1]["body"], len(h)), ({"ev_soc_miss": 10}, 1))

    def test_auto_da(self):
        # Raster 900 s ab 0: weg von 1000 s bis 2000 s trifft nur die Mitte 1350 s.
        zeiten = {"ev11": [[1_000_000, 2_000_000]], "ev22": [], "fremd": [[0, 9e9]]}
        self.assertEqual(v.auto_da(zeiten, {"ev11", "ev22"}, 100, 900, 4), {"ev11": [True, False, True, True]})

    def test_unterschiede(self):
        d = lambda a, b: list(v.unterschiede(a, b))
        self.assertEqual(d({"a": 1, "z": "2026-12-14T04:00:00Z", "n": None}, {"a": 1.0, "z": "2026-12-14T05:00:00+01:00", "mehr": 1}), [])
        self.assertEqual(len(d({"a": {"b": 2}}, {"a": {}})), 1)
        self.assertEqual(len(d({"a": [1, 2]}, {"a": [1, 3]})), 1)
        self.assertEqual(len(d({"a": True}, {"a": 1})), 1)


class Lauf(unittest.TestCase):
    def test_paket_kommt_vollstaendig_an(self):
        eos = Eos()
        von = v.time.time() * 1000
        e = v.spiele_ab(eos.ziel, paket(abwesenheiten={"ev11": [[von - 7.2e6, von + 7.2e6]]}))
        self.assertTrue(e["ok"], e)
        self.assertEqual((e["rechnen_s"], e["ziel_eur"], e["warmstart"], e["nicht_uebernommen"], e["aufwand"]), (2.0, 1.5, False, [], None))
        self.assertNotIn("messfehler", e, "ohne Messquelle ist nichts ausgefallen")
        self.assertEqual(eos.lauf, {"soc": {"battery1": 50}, "vehicle_available": {"ev11": [False] * 4}})
        pfade = [(m, p.split("?")[0]) for m, p, _ in eos.server.anfragen]
        self.assertLess(pfade.index(("DELETE", "/v1/prediction/range")), pfade.index(("PUT", "/v1/prediction/import/LoadImport")))
        self.assertIn(("PUT", "/v1/config/devices/grid_connection/export_limit_w", None), eos.server.anfragen)

    def test_abgelehntes_steht_im_ergebnis_und_es_wird_nicht_gerechnet(self):
        eos = Eos(lehnt_ab="interval_sec")
        e = v.spiele_ab(eos.ziel, paket())
        self.assertFalse(e["ok"])
        self.assertIn("/v1/config/optimization/interval_sec: HTTP 400: Input should be 900 or 3600", e["abgelehnt"])
        self.assertIsNone(eos.lauf)

    def test_still_uebergangenes_feld_faellt_auf(self):
        p = paket()
        p["anfragen"][0]["body"]["battery1"]["neues_feld"] = 1
        eos = Eos()
        echt = eos.antwort

        def ohne(m, pfad, rumpf, kopf):
            if pfad.endswith("/batteries"):
                rumpf["battery1"].pop("neues_feld")
            return echt(m, pfad, rumpf, kopf)

        eos.server = Server(ohne)
        e = v.spiele_ab({**eos.ziel, "url": eos.server.url}, p)
        self.assertEqual(e["nicht_uebernommen"], ["devices/batteries/battery1/neues_feld: nicht übernommen (gesendet 1)"])

    def test_unerreichbar(self):
        e = v.spiele_ab({"name": "x", "url": "http://127.0.0.1:9", "messung": None}, paket())
        self.assertFalse(e["ok"])
        self.assertIn("fehler", e)

    def test_ausgefallene_messung_haelt_den_lauf_nicht_auf(self):
        eos = Eos()
        quelle = {"art": "docker", "container": "gibtsnicht", "prozess": "eos", "takt_s": 0.1}

        class Kaputt(v.Messung):
            def starte(self, _):
                super().starte(["sh", "-c", "echo keine Verbindung; exit 1"])

        e = v.spiele_ab({**eos.ziel, "messung": quelle}, paket(), Kaputt)
        self.assertEqual((e["ok"], e["aufwand"], e["messfehler"]), (True, None, "keine Verbindung"))


class Messen(unittest.TestCase):
    def test_messzeile(self):
        p = v.lies_messzeile("M 15760 648 18987 8597 0.26 47078\n")
        self.assertEqual(p, {"rss_kb": 15760, "swap_kb": 648, "ticks": 27584, "last": 0.26, "temp_c": 47.1})
        self.assertIsNone(v.lies_messzeile("M 1 0 1 1 - -")["temp_c"])
        self.assertIsNone(v.lies_messzeile("M - 0 1 1 0 0"), "nicht lesbar ist nicht 0")

    def test_auswertung(self):
        p = lambda rss, swap, ticks, last=0.5: {"rss_kb": rss, "swap_kb": swap, "ticks": ticks, "last": last, "temp_c": None}
        a = v.werte_aufwand_aus(p(100, 0, 1000), [p(150, 0, 1100), p(140, 60, 1200, 2.0)], p(110, 5, 1300), 4.0, 2, 100)
        self.assertEqual(a["ram_spitze"], {"rss_kb": 140, "swap_kb": 60, "summe_kb": 200})
        self.assertEqual((a["cpu_s"], a["cpu_prozent_kern"], a["cpu_prozent_maschine"], a["last_max"], a["temp_max_c"]), (3.0, 75.0, 37.5, 2.0, None))
        self.assertIsNone(v.werte_aufwand_aus(p(1, 0, 0), [], p(1, 0, 1), 0.01, None, 100)["ram_spitze"], "zu kurz für eine Messung")

    @unittest.skipUnless(sys.platform == "linux", "liest /proc")
    def test_skript_am_eigenen_system(self):
        arbeit = subprocess.Popen(["sleep", "30"])
        self.addCleanup(arbeit.kill)

        class Hier(v.Messung):
            def starte(self, befehl):
                super().starte(befehl[befehl.index("sh"):])

        m = Hier({"art": "docker", "container": "x", "prozess": "sleep", "takt_s": 0.05})
        punkt = m.frischer_punkt(5)
        # `sleep` ist zugleich das Werkzeug des Skripts: gezählt wird einmal am Anfang, danach gilt die Prozessnummer.
        self.assertIsNotNone(punkt, m.fehler)
        self.assertGreater(punkt["rss_kb"], 0)
        self.assertEqual(m.kerne, os.cpu_count())
        m.schliesse()
        self.assertIsNotNone(m.prozess.returncode)


class Verteilen(unittest.TestCase):
    def setUp(self):
        self.ordner = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.ordner)
        self.datei = self.ordner / "l.jsonl"

    def zeilen(self):
        return [json.loads(z) for z in self.datei.read_text().splitlines()] if self.datei.exists() else []

    def bis(self, wahr):
        ende = time.monotonic() + 5
        while not wahr():
            self.assertLess(time.monotonic(), ende, "Frist")
            time.sleep(0.005)

    def test_langsames_ziel_haelt_die_anderen_nicht_auf(self):
        frei = threading.Event()

        def abspielen(ziel, _):
            if ziel["name"] == "langsam":
                frei.wait(5)
            return {"ok": True, "lauf_s": 2.1, "rechnen_s": 2.0, "ziel_eur": 1.5, "warmstart": False, "beginn_raster": START,
                    "abweichungen": [], "nicht_uebernommen": [], "aufwand": None}

        x = v.Vergleich([{"name": "schnell"}, {"name": "langsam"}], self.datei, abspielen)
        x.neues_paket(paket("k1"))
        x.dvhub_ergebnis("k1", DVHUB)
        self.bis(lambda: len(self.zeilen()) == 1)
        z = self.zeilen()[0]
        self.assertEqual((z["ziel"], z["vergleich"]["rechnen_verhaeltnis"], z["vergleich"]["ziel_abweichung_eur"], z["vergleich"]["hinweise"]), ("schnell", 0.5, 0.25, []))
        x.neues_paket(paket("k2"))
        x.dvhub_ergebnis("k2", DVHUB)
        self.bis(lambda: len(self.zeilen()) == 3)
        self.assertEqual({(z["kennung"], z["ziel"], bool(z["ergebnis"].get("uebersprungen"))) for z in self.zeilen()[1:]}, {("k2", "schnell", False), ("k2", "langsam", True)})
        frei.set()
        self.bis(lambda: len(self.zeilen()) == 4)
        self.assertEqual((self.zeilen()[3]["kennung"], self.zeilen()[3]["dvhub"]), ("k1", DVHUB), "DVhubs Zeit des alten Pakets bleibt zugeordnet")
        t = {g["name"]: g for g in v.tabelle(x.zeilen, ["schnell", "langsam"])}
        self.assertEqual((t["langsam"]["uebersprungen"], t["langsam"]["laeufe"], t["schnell"]["laeufe"], t["DVhub"]["laeufe"]), (1, 1, 2, 2))
        self.assertEqual(len(v.Vergleich([], self.datei).zeilen), 4, "nach einem Neustart wieder da")

    def test_kalt_und_warm_getrennt(self):
        e = lambda warm, s: {"ok": True, "lauf_s": s, "rechnen_s": s, "ziel_eur": 1.0, "warmstart": warm, "beginn_raster": START, "abweichungen": [], "nicht_uebernommen": []}
        zeilen = []
        for i, (warm, s) in enumerate([(False, 8.0), (True, 4.0), (True, 6.0)]):
            zeilen.append({"kennung": str(i), "ziel": "a", "ergebnis": e(warm, s), "dvhub": DVHUB, "vergleich": v.vergleiche(e(warm, s), DVHUB)})
        g = v.tabelle(zeilen, ["a"])[1]
        self.assertEqual((g["mittel_kalt_s"], g["mittel_warm_s"], g["verhaeltnis"]), (8.0, 5.0, 2.0))
        self.assertIn("eines rechnete mit Warmstart, das andere ohne", zeilen[1]["vergleich"]["hinweise"])

    def test_unterschiedlich_viel_arbeit_faellt_auf(self):
        ziel = {**DVHUB, "abweichungen": [], "nicht_uebernommen": [], "durchgaenge": 31}
        h = lambda n: v.vergleiche(ziel, {**DVHUB, "durchgaenge": n})["hinweise"]
        self.assertEqual((h(31), h(28)), ([], ["unterschiedlich viel Arbeit: 31 Suchdurchgänge gegen 28 bei DVhub"]))

    def test_dvhub_abfrage_nur_lesend_und_ohne_token_an_fremde(self):
        fremd = Server(lambda *_: (200, {}))
        antwort = {"schema": 1, "paket": paket("k1", beginn=v.dt.datetime.now(v.UTC).isoformat()), "vorheriges": None}
        modus = {"umleiten": False}

        def dvhub(_m, _p, _r, kopf):
            if modus["umleiten"]:
                return 302, fremd.url
            return (200, antwort) if kopf["Authorization"] == "Bearer geheim" else (401, {"error": "unauthorized"})

        d = Server(dvhub)
        x = v.Vergleich([], self.datei)
        zugang = {"url": d.url, "token": "geheim"}
        v.frage_dvhub(zugang, x)
        self.assertEqual(x.kennung, "k1")
        antwort["paket"] = {"kennung": "k1", "ergebnis": DVHUB}
        v.frage_dvhub(zugang, x)
        self.assertEqual(x.dvhub["k1"], DVHUB)
        self.assertEqual([(m, p) for m, p, _ in d.anfragen], [("GET", v.PAKET_PFAD), ("GET", v.PAKET_PFAD + "?kennung=k1")])
        with self.assertRaises(v.Abgelehnt) as f:
            v.frage_dvhub({"url": d.url, "token": "falsch"}, x)
        self.assertNotIn("falsch", str(f.exception))
        modus["umleiten"] = True
        with self.assertRaises(v.Abgelehnt):
            v.frage_dvhub(zugang, x)
        self.assertEqual(fremd.anfragen, [])

    def test_altes_paket_wird_nicht_nachgespielt(self):
        d = Server(lambda *_: (200, {"schema": 1, "paket": paket("alt"), "vorheriges": None}))
        x = v.Vergleich([], self.datei)
        original, v.time.time = v.time.time, lambda: v._zeitpunkt(START).timestamp() + 3600
        try:
            self.assertIn("warte auf den nächsten", v.frage_dvhub({"url": d.url, "token": "t"}, x))
        finally:
            v.time.time = original
        self.assertIsNone(x.kennung)


class Seite(unittest.TestCase):
    def test_nicht_gemessen_und_maskiert(self):
        e = {"ok": False, "fehler": "<script>x</script>"}
        text = v.seite([{"kennung": "k", "ziel": "a<b", "ergebnis": e, "dvhub": DVHUB, "vergleich": v.vergleiche(e, DVHUB)}], ["a<b"], "ok", {})
        self.assertIn("nicht gemessen", text)
        self.assertNotIn("<script>", text)
        self.assertIn("a&lt;b", text)

    def test_nur_lokal(self):
        x = v.Vergleich([], pathlib.Path(tempfile.gettempdir()) / "gibt-es-nicht.jsonl")
        s = v.starte_seite(x, 0)
        self.addCleanup(s.shutdown)
        self.assertEqual(s.server_address[0], "127.0.0.1")
        url = f"http://127.0.0.1:{s.server_port}/"
        self.assertIn(b"EOS-Vergleich", urllib.request.urlopen(url).read())
        with self.assertRaises(urllib.error.HTTPError):
            urllib.request.urlopen(urllib.request.Request(url, headers={"Host": "boese.example"}))


if __name__ == "__main__":
    unittest.main()
