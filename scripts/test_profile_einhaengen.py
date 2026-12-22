#!/usr/bin/env python3
"""Tests fuer scripts/profile-einhaengen.py: Hash-Historie, Abbruch bei Node-Namen. Aufruf: python3 -I scripts/test_profile_einhaengen.py"""
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest

SKRIPT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "profile-einhaengen.py")


def lauf(ziel, quelle):
    return subprocess.run([sys.executable, "-I", SKRIPT, ziel, quelle], capture_output=True, text=True)


class Einhaengen(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.ziel = os.path.join(self.tmp.name, "ziel")
        self.quelle = os.path.join(self.tmp.name, "quelle")
        os.makedirs(self.ziel)
        os.makedirs(self.quelle)
        with open(os.path.join(self.ziel, ".shipped-hashes.json"), "w") as f:
            json.dump({"profiles": {"victron.json": ["a" * 64]}}, f)
        self.roh = b'{"label": "neu"}\n'
        with open(os.path.join(self.quelle, "neu.json"), "wb") as f:
            f.write(self.roh)

    def tearDown(self):
        self.tmp.cleanup()

    def manifest(self):
        with open(os.path.join(self.ziel, ".shipped-hashes.json")) as f:
            return json.load(f)["profiles"]

    def test_ohne_historie_nur_aktueller_hash(self):
        r = lauf(self.ziel, self.quelle)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.manifest()["neu.json"], [hashlib.sha256(self.roh).hexdigest()])
        self.assertEqual(self.manifest()["victron.json"], ["a" * 64])

    def test_fruehere_hashes_bleiben_ohne_doppelte(self):
        aktuell = hashlib.sha256(self.roh).hexdigest()
        alt = ["b" * 64, "c" * 64, "b" * 64, aktuell]
        with open(os.path.join(self.quelle, ".hash-historie.json"), "w") as f:
            json.dump({"profiles": {"neu.json": alt}}, f)
        r = lauf(self.ziel, self.quelle)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.manifest()["neu.json"], ["b" * 64, "c" * 64, aktuell])
        self.assertFalse(os.path.exists(os.path.join(self.ziel, ".hash-historie.json")), "Historie wird nicht ausgeliefert")

    def test_kaputte_historie_bricht_ab(self):
        with open(os.path.join(self.quelle, ".hash-historie.json"), "w") as f:
            json.dump({"profiles": {"neu.json": "b" * 64}}, f)
        self.assertNotEqual(lauf(self.ziel, self.quelle).returncode, 0)

    def test_node_name_wird_nie_ueberschrieben(self):
        with open(os.path.join(self.quelle, "victron.json"), "w") as f:
            f.write("{}")
        self.assertNotEqual(lauf(self.ziel, self.quelle).returncode, 0)

    def test_repo_historie_gueltig(self):
        p = os.path.join(os.path.dirname(SKRIPT), "..", "packaging", "hersteller", ".hash-historie.json")
        with open(p) as f:
            h = json.load(f)["profiles"]
        for name, liste in h.items():
            self.assertTrue(os.path.isfile(os.path.join(os.path.dirname(p), name)), name)
            self.assertTrue(all(isinstance(x, str) and len(x) == 64 for x in liste), name)


if __name__ == "__main__":
    unittest.main()
