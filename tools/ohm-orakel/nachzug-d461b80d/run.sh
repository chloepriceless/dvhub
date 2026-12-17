#!/bin/bash
# Orakel-Erzeugung für den OHMRAKEL-Nachzug EOS #1699 (Python Akkudoktor-EOS main d461b80d), Stand 16.12.2026.
# Image: eos-main:d461b80d, abgeleitet von eos-main:0974b4cc (uv.lock, pyproject.toml, .python-version sind zwischen 0974b4cc und
#        d461b80d gleich; der Bau mit eos-linux.sh scheitert in der VM eos-test am DNS): Dockerfile in diesem Ordner (Dockerfile.orakel),
#        Kontext = `git -C ~/Projects/Akkudoktor-EOS archive -o src.tar d461b80d src`, Bau mit
#        DOCKER_HOST=unix://$HOME/.colima/eos-test/docker.sock docker build -t eos-main:d461b80d -f Dockerfile.orakel <kontext>.
#        Colima-Profil eos-test, Container ohne Netz.
# Aufruf je Skript: OUTDIR=<Ordner> GR="--cpus 4 --memory 6g --memory-swap 6g" drun3.sh eos-main:d461b80d <skript.py> [Fall ...]
#   gen_voll.py        -> <fall>.json   (testdata/ohm-planning/<fall>.json.gz = gzip -9 -n, kompaktes JSON, source "Akkudoktor-EOS main d461b80d")
#   gen_ausgabe.py     -> <fall>.<variante>.json (Flags --auch-ohne-waerme --variante=mit|ohne|verstoss|solver), gebündelt zu testdata/ohm-ausgabe/<fall>.json.gz
#                         ({"schema":1,"case","source","varianten":{v: datei["ausgabe"]}})
#   gen_kernel_fix.py  -> kernel-fix.json   (testdata/ohm-nachzug/kernel-fix.json.gz)
#   gen_presence.py    unverändert seit 0974b4cc (prediction/presence.py ist in d461b80d gleich, nicht neu gelaufen)
#   kern-ziel/ziel_gen.py, kern-ziel/kern_gen.py 18 16 60  (EXTRA="ohm_core.py realcfg.py" aus ~/Projects/eos-bench/ohmrakel42/jahr)
#                      -> crates/eos-ohmrakel/testdata/ziel.json, crates/eos-ohmrakel/data/kern_soll.json
#   aufnahmen/run.sh   -> crates/dvhub-optimizer/testdata/ohm-engine (capture2.py + conv.py, siehe aufnahmen/ERZEUGT.md)
#   replay-adapter.mjs -> crates/dvhub-optimizer/testdata/vectors/eos-adapter.jsonl (Fälle r018 und r022 v1 mit Node 84694cce neu gespielt)
# Neue Fälle stehen in gen_voll.py/gen_ausgabe.py unter "I. Nachzug d461b80d" (Namen n1699-*).
echo "siehe Kopfzeilen"; exit 0
