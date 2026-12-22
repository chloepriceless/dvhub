#!/bin/bash
# Orakel für den Nachzug auf EOS v0.4.2 (Commit 3f332dda), Stand 19.12.2026. Bisher nur die 16 Aufnahmen für crates/dvhub-optimizer/testdata/ohm-engine
# (aufnahmen/run.sh + aufnahmen/conv.py, Beschreibung und Abweichungen des Bildes in aufnahmen/ERZEUGT.md).
# Bild: Dockerfile.orakel (+ zeroconf-attrappe/), Kontext = `git -C ~/Projects/Akkudoktor-EOS archive -o src.tar v0.4.2 src` plus diese Dateien,
#       DOCKER_HOST=unix://$HOME/.colima/eos-test/docker.sock docker build -t eos-main:3f332dda -f Dockerfile.orakel <kontext>.
# Alles andere (testdata/ohm-planning, ohm-ausgabe, ohm-nachzug, Kern-Sollwerte, eos-ohmrakel/parity) stammt weiter von d461b80d
# (../nachzug-d461b80d/run.sh); die Kernänderungen #1692, #1750, #1751, #1762 sind nicht portiert.
echo "siehe Kopfzeilen"; exit 0
