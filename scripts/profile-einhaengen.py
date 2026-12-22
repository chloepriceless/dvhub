#!/usr/bin/env python3
"""Legt die Herstellerprofile, die es nur in DVhub 1.1 gibt (packaging/hersteller/), neben die des Node-Pins.

Aufruf:  scripts/profile-einhaengen.py <hersteller-Ordner der Kopie> [<Quellordner>]

Gemeinsam fuer alle Bauwege (EnergyLink-Image docker/energylink/build.sh, native Pakete packaging/build-release.sh),
wie scripts/ui-einhaengen.py. Je Profil: Datei kopieren (Name darf noch nicht belegt sein, Node-Profile werden nie
ueberschrieben) und den sha256 in .shipped-hashes.json eintragen. Ohne den Eintrag haelt der Profilabgleich der Box
(post-update.sh, dvhub-energylink.sh) die Datei beim naechsten Update fuer "vom Betreiber geaendert" und legt die neue
Fassung nur als .dist daneben; die Wallbox-Pruefung (unsupported_profile_ids) kennt das Profil dann auch nicht. Darum
stehen in packaging/hersteller/.hash-historie.json die sha256 aller frueher ausgelieferten Fassungen je Profil (beim
Aendern eines Profils den alten Wert dort anhaengen).
Bricht bei jeder Abweichung laut ab (Exit 1), nie stillschweigend ein halbes Paket.
"""
import hashlib
import json
import os
import shutil
import sys


def fail(msg):
    sys.exit("profile-einhaengen: " + msg)


def main(argv):
    if len(argv) not in (2, 3):
        fail("Aufruf: profile-einhaengen.py <hersteller-Ordner> [<Quellordner>]")
    ziel = argv[1]
    quelle = argv[2] if len(argv) == 3 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "packaging", "hersteller")
    if not os.path.isdir(ziel):
        fail(ziel + " fehlt")
    manifest_pfad = os.path.join(ziel, ".shipped-hashes.json")
    if not os.path.isfile(manifest_pfad):
        fail(manifest_pfad + " fehlt")
    with open(manifest_pfad, encoding="utf-8") as f:
        manifest = json.load(f)
    profile = manifest.get("profiles")
    if not isinstance(profile, dict):
        fail(".shipped-hashes.json: 'profiles' fehlt")
    namen = sorted(n for n in os.listdir(quelle) if n.endswith(".json") and not n.startswith("."))
    historie = {}
    historie_pfad = os.path.join(quelle, ".hash-historie.json")
    if os.path.isfile(historie_pfad):
        with open(historie_pfad, encoding="utf-8") as f:
            historie = json.load(f).get("profiles", {})
        if not isinstance(historie, dict):
            fail(".hash-historie.json: 'profiles' ist kein Objekt")
    if not namen:
        fail("keine Profile in " + quelle)
    for name in namen:
        if os.path.lexists(os.path.join(ziel, name)) or name in profile:
            fail(name + " gibt es im Node-Stand schon -- Rust-eigene Profile duerfen keines ueberschreiben")
        with open(os.path.join(quelle, name), "rb") as f:
            roh = f.read()
        try:
            json.loads(roh)
        except ValueError as e:
            fail(name + " ist kein gueltiges JSON: " + str(e))
        shutil.copyfile(os.path.join(quelle, name), os.path.join(ziel, name))
        os.chmod(os.path.join(ziel, name), 0o644)
        aktuell = hashlib.sha256(roh).hexdigest()
        frueher = historie.get(name, [])
        if not isinstance(frueher, list) or not all(isinstance(h, str) and len(h) == 64 for h in frueher):
            fail(".hash-historie.json: " + name + " ist keine Liste von sha256-Werten")
        # Alle frueher ausgelieferten Fassungen bleiben "unveraendert": sonst haelt der Profilabgleich der Box nach einer
        # Profilaenderung die alte, unberuehrte Datei fuer "vom Betreiber geaendert" und legt die neue nur als .dist ab.
        profile[name] = [h for i, h in enumerate(frueher) if h not in frueher[:i] and h != aktuell] + [aktuell]
    manifest["profiles"] = dict(sorted(profile.items()))
    with open(manifest_pfad, "w", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2, ensure_ascii=False)
        f.write("\n")
    print("profile-einhaengen: " + ", ".join(namen))


main(sys.argv)
