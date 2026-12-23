#!/usr/bin/env python3
"""ci-check.py: Rückgabe je Ergebnis eines Laufs. Ohne Netz und ohne Token (Abfrage ersetzt)."""
import importlib.util
import os
import unittest

_spec = importlib.util.spec_from_file_location("ci_check", os.path.join(os.path.dirname(os.path.abspath(__file__)), "ci-check.py"))
ci = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ci)


def stand(conclusion, status="completed"):
    ci.repo_slug = lambda: "o/r"
    ci.token = lambda: None
    ci.find_run = lambda *_: {"id": 1, "status": status, "conclusion": conclusion, "html_url": "u"}
    ci.failed_jobs = lambda *_: []
    return ci.check("0123456789abcdef", quiet=True)


class Rueckgabe(unittest.TestCase):
    def test_gruen_und_rot(self):
        self.assertEqual(stand("success")[0], 0)
        self.assertEqual(stand("failure")[0], 1)
        self.assertEqual(stand("timed_out")[0], 1)
        self.assertEqual(stand(None, "in_progress")[0], 3)

    def test_abgebrochen_ist_kein_ergebnis(self):
        # cancel-in-progress bricht den Push-Lauf ab, sobald ein Handlauf startet: das ist nicht „rot“.
        code, text = stand("cancelled")
        self.assertEqual(code, 3)
        self.assertIn("abgebrochen", text)


if __name__ == "__main__":
    unittest.main()
