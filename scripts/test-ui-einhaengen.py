#!/usr/bin/env python3
"""Test fuer scripts/ui-einhaengen.py: richtige Stelle -> eingehaengt; fehlende Stelle/doppelt/fehlende Datei -> Abbruch.
Aufruf: python3 scripts/test-ui-einhaengen.py   (optional NODE_PUBLIC=<echte public-Kopie> prueft zusaetzlich den Node-Stand)"""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SKRIPT = os.path.join(HERE, "ui-einhaengen.py")
SETTINGS = '<html><head><title>s</title></head><body>\n<script src="/common.js"></script>\n<script src="/settings.js?v=1"></script>\n<script src="/tools.js?v=2"></script>\n</body></html>\n'
INTEGRATIONS = '<html><head></head><body>\n<script src="/common.js"></script>\n<script src="/integrations.js?v=1"></script>\n</body></html>\n'
INDEX = '<html><head><link rel="stylesheet" href="/ev-tile.css?v=1"></head><body>\n<div><strong id="costNet"></strong></div>\n<button title="Den Netz-Sollwert schreibt DVhub nicht: es bleibt, was in der Anlage steht."></button>\n<script src="/app.js?v=1"></script>\n<script src="/ev-tile.js?v=1"></script>\n</body></html>\n'


def lauf(public, ui=None):
    cmd = [sys.executable, SKRIPT, public] + ([ui] if ui else [])
    return subprocess.run(cmd, capture_output=True, text=True)


class Einhaengen(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.mkdtemp(prefix="ui-einhaengen-")
        self.pub = os.path.join(self.t, "public")
        os.mkdir(self.pub)
        self.schreibe("settings.html", SETTINGS)
        self.schreibe("index.html", INDEX)
        self.schreibe("integrations.html", INTEGRATIONS)
        self.schreibe("app.js", """    setText('costNet', c.netEur);
    confirm('Den Netz-Sollwert schreibt DVhub nicht: es bleibt, was in der Anlage steht (wie bei ausgeschaltetem DVhub).')
    setControlMsg('NOT-HALT aktiv — Steuerung pausiert, Netz-Sollwert unverändert (was in der Anlage steht, bleibt).')""")
        self.schreibe("history.html", '<script src="/history-viz.js?v=1"></script>')
        self.schreibe("history-viz.js", """      const matrix = data.matrix || [];
      const domainMax = data.domain.max;
      if (domainMax <= 0 || matrix.length === 0) { return; }
      const t = domainMax > 0 ? Math.min(1, Math.max(0, v / domainMax)) : 0;""")
        self.schreibe("tools.js", "// tools\n")

    def tearDown(self):
        shutil.rmtree(self.t, ignore_errors=True)

    def schreibe(self, name, s):
        Path(self.pub, name).write_text(s, encoding="utf-8")

    def lies(self, name):
        return Path(self.pub, name).read_text(encoding="utf-8")

    def test_haengt_ein_und_laesst_den_rest(self):
        r = lauf(self.pub)
        self.assertEqual(r.returncode, 0, r.stderr)
        s = self.lies("settings.html")
        self.assertEqual(s.count("/mehrere-autos.js?v="), 1)
        self.assertEqual(s.count("/mehrere-autos.css?v="), 1)
        # Skript steht hinter settings.js, Stylesheet im Kopf
        self.assertLess(s.index("/settings.js"), s.index("/mehrere-autos.js"))
        self.assertLess(s.index("/mehrere-autos.css"), s.index("</head>"))
        self.assertIn("/mehrere-autos.js", self.lies("index.html"))
        # Reserve-Feld nur in den Einstellungen
        self.assertEqual(s.count("/reserve.js?v="), 1)
        self.assertLess(s.index("/settings.js"), s.index("/reserve.js"))
        self.assertNotIn("/reserve.js", self.lies("index.html"))
        self.assertEqual(s.count("/spine.js?v="), 1)
        self.assertNotIn("/spine.js", self.lies("index.html"))
        self.assertTrue(os.path.isfile(os.path.join(self.pub, "reserve.js")))
        # Zeitzonen-Tarife: auf beiden Seiten, hinter settings.js bzw. ev-tile.js (umhuellt deren Funktionen), mit Stylesheet
        i = self.lies("index.html")
        for page, anchor in ((s, "/settings.js"), (i, "/ev-tile.js")):
            self.assertEqual(page.count("/zeitzonen.js?v="), 1)
            self.assertLess(page.index(anchor), page.index("/zeitzonen.js"))
            self.assertEqual(page.count("/zeitzonen.css?v="), 1)
            self.assertLess(page.index("/zeitzonen.css"), page.index("</head>"))
        self.assertTrue(os.path.isfile(os.path.join(self.pub, "zeitzonen.js")))
        self.assertTrue(os.path.isfile(os.path.join(self.pub, "zeitzonen.css")))
        # Not-Halt: im Leitstand hinter app.js (umhuellt renderEmergencyStop); Einstellungen und Integrationen nutzen die Warnung
        for page in (s, self.lies("integrations.html")):
            self.assertEqual(page.count("/nothalt.js?v="), 1)
        self.assertEqual(i.count("/nothalt.js?v="), 1)
        self.assertLess(i.index("/app.js"), i.index("/nothalt.js"))
        self.assertEqual(self.lies("tools.js"), "// tools\n")
        self.assertTrue(os.path.isfile(os.path.join(self.pub, "mehrere-autos.js")))
        self.assertTrue(os.path.isfile(os.path.join(self.pub, "mehrere-autos.css")))
        # nichts Inline (CSP script-src 'self')
        self.assertNotIn("<script>", s)

    def test_not_halt_nennt_den_netz_sollwert(self):
        self.assertEqual(lauf(self.pub).returncode, 0)
        for page in ("app.js", "index.html"):
            self.assertIn("setzt DVhub ihn einmal auf 0 W", self.lies(page))
            self.assertNotIn("schreibt DVhub nicht", self.lies(page))
        self.assertNotIn("Netz-Sollwert unverändert", self.lies("app.js"))

    def test_kosten(self):
        self.assertEqual(lauf(self.pub).returncode, 0)
        self.assertIn('id="costNote"', self.lies("index.html"))
        self.assertIn("DVhubKosten.anzeigen", self.lies("app.js"))
        self.assertIn("DVhubKosten.preisDaten", self.lies("history-viz.js"))
        self.assertIn("DVhubKosten.farbwert", self.lies("history-viz.js"))
        for page, script in (("index.html", "/app.js"), ("history.html", "/history-viz.js")):
            html = self.lies(page)
            self.assertLess(html.index("/kosten.js"), html.index(script))

    def test_grafik_geaendert_bricht_vor_schreiben_ab(self):
        self.schreibe("history-viz.js", "")
        self.assertNotEqual(lauf(self.pub).returncode, 0)
        self.assertEqual(self.lies("index.html"), INDEX)

    def test_fehlende_stelle_bricht_ab_und_aendert_nichts(self):
        self.schreibe("index.html", INDEX.replace("/ev-tile.js", "/ev-kachel.js"))
        r = lauf(self.pub)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("index.html", r.stderr)
        self.assertEqual(self.lies("settings.html"), SETTINGS)  # nichts halb geschrieben
        self.assertFalse(os.path.exists(os.path.join(self.pub, "mehrere-autos.js")))

    def test_stelle_doppelt_bricht_ab(self):
        self.schreibe("settings.html", SETTINGS.replace("</body>", '<script src="/settings.js?v=9"></script></body>'))
        r = lauf(self.pub)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("settings.html", r.stderr)

    def test_zweimal_bricht_ab(self):
        self.assertEqual(lauf(self.pub).returncode, 0)
        r = lauf(self.pub)
        self.assertNotEqual(r.returncode, 0)

    def test_fehlende_seite_oder_quelle_bricht_ab(self):
        os.remove(os.path.join(self.pub, "settings.html"))
        self.assertNotEqual(lauf(self.pub).returncode, 0)
        self.schreibe("settings.html", SETTINGS)
        leer = os.path.join(self.t, "ui")
        os.mkdir(leer)
        r = lauf(self.pub, leer)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("Quelldatei", r.stderr)

    @unittest.skipUnless(os.environ.get("NODE_PUBLIC"), "NODE_PUBLIC nicht gesetzt")
    def test_echter_node_stand(self):
        echt = os.path.join(self.t, "echt")
        shutil.copytree(os.environ["NODE_PUBLIC"], echt)
        r = lauf(echt)
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
