#!/usr/bin/env python3
"""ci-check.py — Stand der GitHub-CI für einen Commit abfragen (und darauf warten).

    scripts/ci-check.py                 # Commit von origin/main, einmal nachsehen
    scripts/ci-check.py --wait 900      # bis zu 15 Minuten auf das Ergebnis warten
    scripts/ci-check.py --wait 900 <sha>

Rückgabe: 0 = grün, 1 = rot, 3 = läuft noch / kein Lauf gefunden / von einem neueren
Lauf überholt, 4 = Abfrage nicht möglich (kein Zugang, kein Netz).

Abgebrochene Läufe: Hat ein Handlauf denselben Commit geprüft, zählt dessen Ergebnis.
Prüft die CI schon einen neueren Commit desselben Zweigs, gibt es für den alten kein
Ergebnis (3). Sonst ist der Lauf von Hand oder am Zeitlimit abgebrochen worden: Das
zählt als rot (1), damit ein hängender Lauf nicht unbemerkt bleibt.

Anlass (08.10.2026): die CI war eine Woche lang über rund 50 Pushes rot, ohne
dass es jemand merkte — geprüft wurde nur lokal. Dieses Skript ist die eine
Stelle, an der der Stand abgefragt wird: von Hand, aus dem pre-push-Hook
(scripts/git-hooks/) und aus den Claude-Code-Hooks (scripts/ci-hook.py).

Zugang: das GitHub-Token aus dem Git-Zugangsspeicher (`git credential fill`);
es wird weder ausgegeben noch gespeichert. Ohne Token wird ohne Anmeldung
gefragt (reicht für das öffentliche Repo, mit engerem Abfrage-Limit).
"""
import json
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

# main prüft seit 1.1 rust-ci, die 1.0.x-Zweige weiter CI.
WORKFLOWS = ("rust-ci", "CI")


def git(*args):
    return subprocess.run(["git", *args], capture_output=True, text=True).stdout.strip()


def repo_slug():
    url = git("config", "--get", "remote.origin.url")
    m = re.search(r"github\.com[:/]+([^/]+/[^/.]+?)(?:\.git)?$", url)
    return m.group(1) if m else None


def token():
    try:
        out = subprocess.run(
            ["git", "credential", "fill"], input="protocol=https\nhost=github.com\n\n",
            capture_output=True, text=True, timeout=10,
            env={**__import__("os").environ, "GIT_TERMINAL_PROMPT": "0"},
        ).stdout
    except Exception:
        return None
    return dict(l.split("=", 1) for l in out.splitlines() if "=" in l).get("password")


def api(path, tok):
    headers = {"Accept": "application/vnd.github+json", "User-Agent": "dvhub-ci-check"}
    if tok:
        headers["Authorization"] = "Bearer " + tok
    req = urllib.request.Request("https://api.github.com" + path, headers=headers)
    return json.load(urllib.request.urlopen(req, timeout=30))


def find_run(slug, sha, tok):
    # Nur Push-Läufe: Der Issue-Sekretär erzeugt je Kommentar eigene Läufe für
    # denselben Commit (am 02.11. 24 Stück) und schob den CI-Lauf aus den
    # ersten 20 Ergebnissen.
    runs = api(f"/repos/{slug}/actions/runs?head_sha={sha}&event=push&per_page=50", tok).get("workflow_runs", [])
    runs = [r for r in runs if r.get("name") in WORKFLOWS]
    return runs[0] if runs else None


def nach_abbruch(slug, run, sha, tok):
    """Der Push-Lauf wurde abgebrochen. Gibt ("ersatz", lauf), ("ueberholt", lauf) oder (None, None) zurück.

    cancel-in-progress bricht ihn ab, sobald auf demselben Zweig ein Handlauf oder der Lauf
    eines neueren Commits startet. Ein Zeitlimit des Jobs meldet GitHub ebenfalls als
    „cancelled“; dann gibt es weder Ersatz noch Nachfolger.
    """
    name = run.get("name")
    hand = api(f"/repos/{slug}/actions/runs?head_sha={sha}&event=workflow_dispatch&per_page=50", tok).get("workflow_runs", [])
    hand = [r for r in hand if r.get("name") == name and r.get("id") != run.get("id")]
    # Neuester zuerst (so liefert die API); ein selbst wieder abgebrochener Handlauf ist kein Ersatz.
    for r in hand:
        if r.get("status") != "completed" or r.get("conclusion") != "cancelled":
            return "ersatz", r
    branch = run.get("head_branch")
    if branch:
        neuere = api(f"/repos/{slug}/actions/runs?branch={urllib.parse.quote(branch, safe='')}&event=push&per_page=30", tok).get("workflow_runs", [])
        for r in neuere:
            if r.get("name") == name and r.get("head_sha") != sha and str(r.get("created_at") or "") > str(run.get("created_at") or ""):
                return "ueberholt", r
    return None, None


def stand_des_commits(slug, sha, tok):
    """Gibt (push_lauf, art, anderer) zurück. Nach einem Abbruch des Push-Laufs sagt `art`, was an seine Stelle tritt."""
    run = find_run(slug, sha, tok)
    if run and run.get("status") == "completed" and run.get("conclusion") == "cancelled":
        return (run, *nach_abbruch(slug, run, sha, tok))
    return run, None, None


def failed_jobs(slug, run, tok):
    lines = []
    for job in api(f"/repos/{slug}/actions/runs/{run['id']}/jobs?per_page=50", tok).get("jobs", []):
        if job.get("conclusion") in ("success", "skipped", None):
            continue
        steps = [s["name"] for s in job.get("steps", []) if s.get("conclusion") == "failure"]
        lines.append(f"  ✖ {job['name']}" + (f" — Schritt: {', '.join(steps)}" if steps else ""))
    return lines


def check(sha=None, wait_s=0, quiet=False):
    """Gibt (code, text) zurück."""
    slug = repo_slug()
    if not slug:
        return 4, "CI: kein GitHub-Remote 'origin' gefunden."
    if not sha:
        sha = git("rev-parse", "origin/main") or git("rev-parse", "HEAD")
    short = sha[:8]
    tok = token()
    deadline = time.time() + max(0, wait_s)
    run = art = anderer = None
    try:
        while True:
            run, art, anderer = stand_des_commits(slug, sha, tok)
            # Nach einem Abbruch zählt der Handlauf: Auf ihn wird genauso gewartet wie auf den Push-Lauf.
            offen = anderer if art == "ersatz" else run
            if offen and offen.get("status") == "completed":
                break
            if time.time() >= deadline:
                break
            if not quiet:
                print(f"CI {short}: {'läuft' if run else 'noch kein Lauf'} …", file=sys.stderr, flush=True)
            time.sleep(20)
    except (urllib.error.URLError, OSError, ValueError) as error:
        return 4, f"CI {short}: Abfrage nicht möglich ({error})."

    if not run:
        return 3, f"CI {short}: kein Lauf gefunden (noch nicht gestartet, oder der Commit ist nicht auf GitHub)."
    if run.get("status") != "completed":
        return 3, f"CI {short}: läuft noch — {run['html_url']}"
    if run.get("conclusion") == "success":
        return 0, f"CI {short}: grün — {run['html_url']}"
    if run.get("conclusion") == "cancelled":
        if art == "ueberholt":
            return 3, f"CI {short}: abgebrochen, die CI prüft schon einen neueren Commit — kein Ergebnis für diesen ({anderer['html_url']})"
        if art != "ersatz":
            return 1, (f"CI {short}: ROT (abgebrochen, von Hand oder am Zeitlimit; kein anderer Lauf hat den Commit geprüft) "
                       f"— Lauf neu starten: {run['html_url']}")
        # Der Handlauf hat denselben Commit geprüft: Sein Ergebnis zählt.
        run = anderer
        if run.get("status") != "completed":
            return 3, f"CI {short}: Handlauf läuft noch (der Push-Lauf wurde abgebrochen) — {run['html_url']}"
        if run.get("conclusion") == "success":
            return 0, f"CI {short}: grün (Handlauf; der Push-Lauf wurde abgebrochen) — {run['html_url']}"
    try:
        jobs = failed_jobs(slug, run, tok)
    except Exception:
        jobs = []
    return 1, "\n".join([f"CI {short}: ROT ({run.get('conclusion')}) — {run['html_url']}", *jobs])


def main(argv):
    wait_s = 0
    sha = None
    args = list(argv)
    while args:
        a = args.pop(0)
        if a == "--wait":
            wait_s = int(args.pop(0))
        elif a in ("-h", "--help"):
            print(__doc__)
            return 0
        else:
            sha = git("rev-parse", a) or a
    code, text = check(sha, wait_s)
    print(text)
    return code


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
