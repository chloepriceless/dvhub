#!/bin/bash
# Orakel-Erzeugung für den OHMRAKEL-Nachzug (Python Akkudoktor-EOS main 0974b4cc), Stand 10.12.2026.
# Image: eos-main:0974b4cc (gebaut mit ~/Projects/eos-bench/ohmrakel42/sammelstand/linux-v5/eos-linux.sh bauen <worktree 0974b4cc> 0974b4cc <Ausgabe>,
#        BILDNAME=eos-main; Colima-Profil eos-test; Container ohne Netz).
# Aufruf je Skript: OUTDIR=<Ordner> GR="--cpus 2 --memory 4g --memory-swap 4g" drun3.sh eos-main:0974b4cc <skript.py> [Fall ...]
#   gen_voll.py        -> <fall>.json   (testdata/ohm-planning/<fall>.json.gz = gzip -9 -n, Feld source ersetzen)
#   gen_ausgabe.py     -> <fall>.<variante>.json (Flags --auch-ohne-waerme --variante=mit|ohne|verstoss|solver), gebündelt zu testdata/ohm-ausgabe/<fall>.json.gz
#   gen_presence.py    CASES.json OUT.json  -> testdata/ohm-presence/vektoren.json.gz
#   gen_kernel_fix.py  -> kernel-fix.json   (testdata/ohm-nachzug/kernel-fix.json.gz, Kernebene #1631 A, B, E)
# Neue Fälle stehen in gen_voll.py unter "G. Nachzug 0974b4cc" (Vollladung halten, Reserve, #1631 B-E, Frost).
echo "siehe Kopfzeilen"; exit 0
