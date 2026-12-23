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


SHA = "0123456789abcdef0123456789abcdef01234567"


def lauf(nr, conclusion, status="completed", event="push", name="rust-ci", sha=SHA, created="2026-12-23T12:00:00Z"):
    return {"id": nr, "name": name, "status": status, "conclusion": conclusion, "event": event, "head_sha": sha,
            "head_branch": "main", "created_at": created, "html_url": f"u{nr}"}


def abbruch(hand=(), zweig=(), api=None):
    """Push-Lauf 1 ist abgebrochen; `hand` = Handläufe desselben Commits, `zweig` = Push-Läufe des Zweigs."""
    ci.repo_slug = lambda: "o/r"
    ci.token = lambda: None
    ci.find_run = lambda *_: lauf(1, "cancelled")
    ci.failed_jobs = lambda *_: []

    def antwort(path, _tok):
        if "event=workflow_dispatch" in path:
            assert f"head_sha={SHA}" in path, path
            return {"workflow_runs": list(hand)}
        if "branch=main" in path and "event=push" in path:
            return {"workflow_runs": list(zweig)}
        raise AssertionError("unerwartete Abfrage: " + path)

    ci.api = api or antwort
    return ci.check(SHA, quiet=True)


class Rueckgabe(unittest.TestCase):
    def test_gruen_und_rot(self):
        self.assertEqual(stand("success")[0], 0)
        self.assertEqual(stand("failure")[0], 1)
        self.assertEqual(stand("timed_out")[0], 1)
        self.assertEqual(stand(None, "in_progress")[0], 3)

    def test_abgebrochen_und_handlauf_gruen_ist_gruen(self):
        # cancel-in-progress bricht den Push-Lauf ab, sobald ein Handlauf startet: Dessen Ergebnis zählt.
        code, text = abbruch(hand=[lauf(2, "success", event="workflow_dispatch")])
        self.assertEqual(code, 0, text)
        self.assertIn("Handlauf", text)

    def test_abgebrochen_und_handlauf_laeuft_oder_rot(self):
        self.assertEqual(abbruch(hand=[lauf(2, None, status="in_progress")])[0], 3)
        self.assertEqual(abbruch(hand=[lauf(2, "failure")])[0], 1)
        # Der neueste Handlauf zählt; ein selbst abgebrochener ist kein Ersatz.
        self.assertEqual(abbruch(hand=[lauf(3, "cancelled"), lauf(2, "success")])[0], 0)
        # Ein Handlauf eines anderen Workflows zählt nicht.
        self.assertEqual(abbruch(hand=[lauf(2, "success", name="container")])[0], 1)

    def test_abgebrochen_weil_neuerer_commit_geprueft_wird(self):
        code, text = abbruch(zweig=[lauf(9, None, status="in_progress", sha="f" * 40, created="2026-12-23T12:05:00Z")])
        self.assertEqual(code, 3, text)
        self.assertIn("neueren Commit", text)
        # Ein älterer Lauf des Zweigs oder der eigene überholt nichts.
        self.assertEqual(abbruch(zweig=[lauf(1, "cancelled"), lauf(8, "success", sha="e" * 40, created="2026-12-23T11:00:00Z")])[0], 1)

    def test_abgebrochen_ohne_anderen_lauf_ist_rot(self):
        # Zeitlimit oder Abbruch von Hand auf dem neuesten Commit: Das darf nicht still bleiben
        # (der Stop-Hook meldet nur Code 1).
        code, text = abbruch()
        self.assertEqual(code, 1, text)
        self.assertIn("abgebrochen", text)

    def test_wartet_nach_abbruch_auf_den_handlauf(self):
        # R2-4-1: Mit Wartezeit endete die Abfrage sofort mit 3, sobald der Push-Lauf abgebrochen war,
        # auch wenn der Handlauf noch lief. Ein späteres Rot erfuhr so niemand.
        def warten(ergebnis):
            blicke = []
            ci.repo_slug = lambda: "o/r"
            ci.token = lambda: None
            ci.find_run = lambda *_: lauf(1, "cancelled")
            ci.failed_jobs = lambda *_: []

            def antwort(path, _tok):
                assert "event=workflow_dispatch" in path, path
                blicke.append(1)
                fertig = len(blicke) > 1
                return {"workflow_runs": [lauf(2, ergebnis if fertig else None, status="completed" if fertig else "in_progress",
                                               event="workflow_dispatch")]}

            ci.api = antwort
            pausen = []
            echt = ci.time.sleep
            ci.time.sleep = pausen.append
            try:
                return ci.check(SHA, wait_s=60, quiet=True), len(pausen)
            finally:
                ci.time.sleep = echt

        (code, text), pausen = warten("success")
        self.assertEqual((code, pausen), (0, 1), text)
        self.assertIn("Handlauf", text)
        (code, text), _ = warten("failure")
        self.assertEqual(code, 1, text)

    def test_abgebrochen_und_nachfrage_scheitert(self):
        def kaputt(*_):
            raise OSError("kein Netz")
        self.assertEqual(abbruch(api=kaputt)[0], 4)


if __name__ == "__main__":
    unittest.main()
