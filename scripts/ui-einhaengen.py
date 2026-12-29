#!/usr/bin/env python3
"""Haengt die 1.1-Ergaenzungen der Oberflaeche (ui-1.1/) in eine public-Kopie des Node-Stands.

Aufruf:  scripts/ui-einhaengen.py <public-Ordner> [<ui-1.1-Ordner>]

Das EINE gemeinsame Stueck fuer alle Bauwege (EnergyLink-Image docker/energylink/build.sh, native Pakete
packaging/build-release.sh). Die Kopie erhaelt Skript- und Stylesheet-Verweise, einen Hinweis
zur Tagesbilanz und eine Preisgrafik mit expliziter Datenverfuegbarkeit. Fehlt eine erwartete Stelle
oder ist schon eingehaengt, bricht das Skript laut ab (Exit 1) -- nie stillschweigend eine halbe Oberflaeche liefern.

Was passiert:
  * ui-1.1/mehrere-autos.js, .css, reserve.js, spine.js, nothalt.js und zeitzonen.js, .css werden nach <public>/ kopiert (Name darf
    dort noch nicht belegt sein).
  * settings.html und index.html: <link rel=stylesheet> vor </head>, <script> hinter der letzten bekannten Node-Zeile
    (settings.js bzw. ev-tile.js). Cache-Busting wie im Node-Stand per ?v=<Inhaltsabdruck>; es gibt keinen Service
    Worker (common.js raeumt alte ab). CSP: nur externe Dateien vom eigenen Ursprung, nichts Inline.
"""
import hashlib
import os
import re
import shutil
import sys

MARK = "<!-- dvhub-1.1:mehrere-autos -->"
FILES = ("mehrere-autos.js", "mehrere-autos.css", "reserve.js", "spine.js", "zeitzonen.js", "zeitzonen.css", "kosten.js", "nothalt.js")
# Seite -> Skripte in Reihenfolge (zeitzonen.js umhuellt Funktionen von settings.js bzw. app.js: muss dahinter stehen)
# nothalt.js umhuellt im Leitstand renderEmergencyStop; Einstellungen und Integrationen nutzen nur seine Warnung
SCRIPTS = {"settings.html": ("mehrere-autos.js", "reserve.js", "spine.js", "zeitzonen.js", "nothalt.js"),
           "index.html": ("mehrere-autos.js", "zeitzonen.js", "nothalt.js"), "integrations.html": ("nothalt.js",)}
# Stylesheets je Seite (beide Seiten gleich)
STYLES = ("mehrere-autos.css", "zeitzonen.css")
# Seite -> Muster der Zeile, hinter die das <script> kommt (genau ein Treffer verlangt)
PAGES = {
    "settings.html": r'<script src="/settings\.js[^"]*"></script>',
    "index.html": r'<script src="/ev-tile\.js[^"]*"></script>',
    "integrations.html": r'<script src="/integrations\.js[^"]*"></script>',
}


def fail(msg):
    sys.exit("ui-einhaengen: " + msg)


def kosten(public, out, ver):
    # Nur die Kopie des festgelegten Node-Stands anpassen. Abbruch vor dem ersten Schreiben bei Drift.
    def aendern(name, muster, ersatz):
        path = os.path.join(public, name)
        if not os.path.isfile(path):
            fail(name + " fehlt in " + public)
        if path not in out:
            with open(path, encoding="utf-8") as f:
                out[path] = f.read()
        out[path], n = re.subn(muster, ersatz, out[path])
        if n != 1:
            fail("%s: Kosten-Anker %s nicht eindeutig (%d Treffer)" % (name, muster, n))

    # Not-Halt: 1.1 setzt den eigenen Netz-Sollwert einmal auf 0 W (Node laesst ihn stehen).
    aendern("app.js", re.escape("Den Netz-Sollwert schreibt DVhub nicht: es bleibt, was in der Anlage steht (wie bei ausgeschaltetem DVhub)."),
            "Steht am Wechselrichter noch der Netz-Sollwert von DVhub, setzt DVhub ihn einmal auf 0 W. Ein anderer Wert bleibt stehen.")
    aendern("app.js", re.escape("'NOT-HALT aktiv — Steuerung pausiert, Netz-Sollwert unverändert (was in der Anlage steht, bleibt).'"),
            "'NOT-HALT aktiv — Steuerung pausiert. Stand der Geräte: siehe Hinweis oben.'")
    aendern("index.html", re.escape("Den Netz-Sollwert schreibt DVhub nicht: es bleibt, was in der Anlage steht."),
            "Steht am Wechselrichter noch der Netz-Sollwert von DVhub, setzt DVhub ihn einmal auf 0 W.")
    aendern("index.html", r'(<strong [^>]*id="costNet".*?</div>)',
            r'\1\n        <div class="rail-row-span-2" role="status" id="costNote" hidden></div>')
    aendern("app.js", r"(    setText\('costNet', [^\n]+)",
            r"\1\n    window.DVhubKosten.anzeigen(document.getElementById('costNote'), c);")
    aendern("history-viz.js",
            r"      const matrix = data.matrix \|\| \[\];\n      const domainMax = [^\n]+\n"
            r"(?:      //[^\n]*\n)*      if \(domainMax <= 0 \|\| matrix.length === 0\) {",
            "      const matrix = window.DVhubKosten.preisDaten(data.matrix || []);\n"
            "      if (matrix.length === 0) {")
    aendern("history-viz.js", re.escape("const t = domainMax > 0 ? Math.min(1, Math.max(0, v / domainMax)) : 0;"),
            "const t = window.DVhubKosten.farbwert(v, data.domain);")
    for page, script in (("index.html", "app.js"), ("history.html", "history-viz.js")):
        digest = hashlib.sha256(out[os.path.join(public, script)].encode()).hexdigest()[:10]
        aendern(page, r'<script src="/' + re.escape(script) + r'[^"]*"></script>',
                '<script src="/kosten.js?v=%s"></script>\n  <script src="/%s?v=%s"></script>' % (ver, script, digest))


def main(argv):
    if len(argv) not in (2, 3):
        fail("Aufruf: ui-einhaengen.py <public-Ordner> [<ui-1.1-Ordner>]")
    public = argv[1]
    here = os.path.dirname(os.path.abspath(__file__))
    ui = argv[2] if len(argv) == 3 else os.path.join(here, "..", "ui-1.1")
    if not os.path.isdir(public):
        fail("public-Ordner fehlt: " + public)
    h = hashlib.sha256()
    for f in FILES:
        p = os.path.join(ui, f)
        if not os.path.isfile(p):
            fail("Quelldatei fehlt: " + p)
        h.update(open(p, "rb").read())
        if os.path.exists(os.path.join(public, f)):
            fail(f + " liegt schon in " + public + " (doppelt eingehaengt oder Namenskonflikt)")
    ver = h.hexdigest()[:10]
    # Erst alles pruefen und im Speicher umbauen, dann schreiben: bei einem Fehler bleibt public unberuehrt.
    out = {}
    for page, anchor in PAGES.items():
        path = os.path.join(public, page)
        if not os.path.isfile(path):
            fail(page + " fehlt in " + public)
        s = open(path, encoding="utf-8").read()
        if MARK in s:
            fail(page + ": schon eingehaengt")
        if s.count("</head>") != 1:
            fail(page + ": </head> nicht genau einmal gefunden")
        hits = re.findall(anchor, s)
        if len(hits) != 1:
            fail("%s: erwartete Stelle %s nicht genau einmal gefunden (%d Treffer)" % (page, anchor, len(hits)))
        links = "".join('  <link rel="stylesheet" href="/%s?v=%s">\n' % (f, ver) for f in STYLES if page != "integrations.html")
        s = s.replace("</head>", "  %s\n%s</head>" % (MARK, links), 1)
        tags = "".join('\n  <script src="/%s?v=%s"></script>' % (f, ver) for f in SCRIPTS[page])
        s = re.sub(anchor, lambda m: m.group(0) + tags, s, count=1)
        out[path] = s
    kosten(public, out, ver)
    for f in FILES:
        shutil.copyfile(os.path.join(ui, f), os.path.join(public, f))
    for path, s in out.items():
        open(path, "w", encoding="utf-8").write(s)
    print("ui-einhaengen: mehrere-autos, reserve, spine, zeitzonen, nothalt (v=%s) in %s eingehaengt" % (ver, public))


if __name__ == "__main__":
    main(sys.argv)
