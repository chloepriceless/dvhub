#!/bin/sh
# Lokale und öffentliche CI für DVhub 1.1.
# Läuft im Bau-Container. Jede Stufe ist eine harte Sperre (set -e).
#   scripts/ci.sh            # alles
#   scripts/ci.sh schnell    # ohne Cross-Builds, armv7-Tests und Budget-Messung
# Schalter (Vorgabe 1 = an; GitHub-Läufer, .github/workflows/rust-ci.yml):
#   DVHUB_CI_PARITY=0   Prüfstand-Werkzeuge mit Node-Referenz (NODE_REF_DIR mit node_modules) überspringen
#   DVHUB_CI_BUDGET=0   Budget-Gate (Größe, RSS unter Last) überspringen
#   DVHUB_CI_CROSS=0    Cross-Check (cargo-zigbuild check für x86_64/aarch64/armv7) überspringen
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
MODE=${1:-voll}
# Bau-Parallelität: Vorgabe 4 (Runde 7, „Too many open files“ bei mehreren Worktrees gleichzeitig); in-builder.sh
# reicht den Wert in den Container, ein gesetzter Wert gewinnt.
CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-4}; export CARGO_BUILD_JOBS
# Eigene Crates = alle unter crates/ außer den Optimierer-Kernen eos-* (eigene Regeln, eigene Agenten P01).
OWN=$(cd "$ROOT/crates" && for c in *; do case $c in (eos-*) ;; (*) printf ' -p %s' "$c";; esac; done)
step() { printf '\n== %s ==\n' "$1"; }

step "Paketversionen"
bash "$ROOT/packaging/test/version.sh"

step "Updatehelfer: Manifest mit Symlinks (GNU-Werkzeuge, im Bau-Container)"
"$ROOT/scripts/in-builder.sh" bash packaging/test/helfer-manifest.sh

step "Updatehelfer: ARMv6 bekommt kein 1.1, behält den Rückweg 1.0.x"
bash "$ROOT/packaging/test/armv6.sh"

step "Updatehelfer: Kanalwechsel stuft nie auf eine niedrigere Grundversion zurück (im Bau-Container)"
"$ROOT/scripts/in-builder.sh" bash packaging/test/kanalwechsel.sh

step "IPsec-Helfer: geprüfte Kopie, gefährliche Einstellungen in jeder Schreibweise (im Bau-Container, als root)"
"$ROOT/scripts/in-builder.sh" bash packaging/test/ipsec-link.sh

step "CPUWeight für DVhub und lokale Datenbank (post-update.sh, im Bau-Container als root)"
"$ROOT/scripts/in-builder.sh" bash packaging/test/cpu-vorrang.sh

step "post-update.sh bei vollem Datenträger: alte Startdatei und Drop-ins bleiben (im Bau-Container)"
"$ROOT/scripts/in-builder.sh" bash packaging/test/voller-datentraeger.sh

step "Werkzeuge"
echo "CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS"
"$ROOT/scripts/in-builder.sh" sh -c 'echo "nofile=$(ulimit -n)"; rustc --version; cargo --version; cargo deny --version; cargo audit --version; python3 -m ziglang version; qemu-arm-static --version | head -1'

step "Schreibgriff-Regel (Fable R4 H2): ModbusWriter nur in dvhub-io und dvhub-gate"
BAD=$(cd "$ROOT" && git grep -nE 'ModbusWriter|\.split\(\)' -- 'crates/*/src/**' ':!crates/dvhub-io/**' ':!crates/dvhub-gate/**' | grep -E 'ModbusWriter|ModbusClient' || true)
if [ -n "$BAD" ]; then echo "✗ Schreibgriff außerhalb des Tors:"; echo "$BAD"; exit 1; fi
echo "ok"

step "Bau-Eingaben im Repo (Container-Bau P19): Pfad-Abhängigkeiten unter crates/, eingebettete Dateien eingecheckt"
# Der Rust-Kern (eos-ohmrakel) kommt per Workspace-Pfad; ein Container-Bau mit dem Repo als Kontext braucht nur das Repo.
BAD=$(cd "$ROOT" && grep -nE 'path *= *"' Cargo.toml crates/*/Cargo.toml | grep -vE 'path *= *"(crates/|src/|tests/|benches/|examples/)' || true)
if [ -n "$BAD" ]; then echo "✗ Pfad außerhalb des Repos/der Crates:"; echo "$BAD"; exit 1; fi
MISSING=$(cd "$ROOT" && git grep -nE 'include_(bytes|str)!\("[^"]+"\)' -- 'crates/*/src/**' | while IFS=: read -r f _ rest; do
  rel=$(printf '%s' "$rest" | sed -nE 's/.*include_(bytes|str)!\("([^"]+)"\).*/\2/p')
  t="$(dirname "$f")/$rel"
  git ls-files --error-unmatch "$t" >/dev/null 2>&1 || echo "$f → $rel"
done)
if [ -n "$MISSING" ]; then echo "✗ eingebettete Datei nicht eingecheckt:"; echo "$MISSING"; exit 1; fi
echo "ok"

step "Abhängigkeits-Regeln: Fachlogik ohne dvhub-io (nur über dvhub-gate); Fach-Crates nur über Ports in dvhub-core"
"$ROOT/scripts/in-builder.sh" sh -c 'cargo metadata --format-version 1 --no-deps' | python3 -c '
import json,sys
m=json.load(sys.stdin)
# Wer Geräte nur über Ports/Tor sieht, hängt nicht direkt an dvhub-io (Lesen: dvhub-read, -actuators, -sungrow, -devices, -iface).
forbid={"dvhub-control","dvhub-kern","dvhub-optimizer","dvhub-api","eos-genetic","dvhub-core","dvhub-grid","dvhub-ev","dvhub-history",
        "dvhub-forecast","dvhub-prices","dvhub-store","dvhub-ops","dvhub-mobile","dvhub-watch"}
bad=[(p["name"],d["name"]) for p in m["packages"] if p["name"] in forbid for d in p["dependencies"] if d["name"]=="dvhub-io"]
# Fach-Crates (BAUPLAN §3.1) reden nur über die Ports in dvhub-core miteinander, damit die Pakete parallel bauen.
fach={"dvhub-api","dvhub-kern","dvhub-store","dvhub-history","dvhub-forecast","dvhub-prices","dvhub-optimizer","dvhub-ev","dvhub-actuators",
      "dvhub-sungrow","dvhub-devices","dvhub-grid","dvhub-iface","dvhub-ops","dvhub-mobile","dvhub-watch","dvhub-read"}
quer=[(p["name"],d["name"]) for p in m["packages"] if p["name"] in fach for d in p["dependencies"] if d["name"] in fach and d.get("kind") is None]
# dvhub-core bleibt unter den Fach-Crates (kein Kreis).
kern=[(p["name"],d["name"]) for p in m["packages"] if p["name"] in {"dvhub-core","dvhub-types"} for d in p["dependencies"] if d["name"] in fach]
if bad: print("✗ dvhub-io direkt:",bad)
if quer: print("✗ Fach-Crate hängt an Fach-Crate:",quer)
if kern: print("✗ Kern hängt an Fach-Crate:",kern)
ok=not(bad or quer or kern); print("ok") if ok else None
sys.exit(0 if ok else 1)'

step "Schema: routes.json und status-slices.json gültig, jede Route mit Paket, jede Scheibe mit Besitzer"
python3 -I - "$ROOT/schema/routes.json" "$ROOT/schema/status-slices.json" <<'PY'
import json,sys,re
r=json.load(open(sys.argv[1])); s=json.load(open(sys.argv[2]))
pk=re.compile(r"^P(0[0-9]|1[0-9]|20)$")
bad=[x for x in r["routes"] if not pk.match(x["package"]) or x["method"] not in ("GET","POST","PUT","DELETE","PATCH") or not x["path"].startswith("/")]
seen=set(); dup=[]
for x in r["routes"]:
    k=(x["method"],x["path"],x["match"])
    if k in seen: dup.append(k)
    seen.add(k)
sb=[x["key"] for x in s["slices"] if not pk.match(x["owner"])]
print(len(r["routes"]),"Routen,",len(s["slices"]),"Scheiben")
if bad or dup or sb: print("✗",bad[:5],dup[:5],sb[:5]); sys.exit(1)
print("ok")
PY

step "Rahmen der Advisory-Ausnahmen: chrono/chrono-tz nur über eos-genetic und parquet (deny.toml, .cargo/audit.toml)"
"$ROOT/scripts/in-builder.sh" sh -c 'cargo metadata --format-version 1 --locked' | python3 -c '
import json,sys
m=json.load(sys.stdin)
name={p["id"]:p["name"] for p in m["packages"]}
# parquet (P11, BAUPLAN A14) hängt fest an chrono (nicht abschaltbar); nur Datums-Typen, keine Zeitzonen-Logik.
watch={"chrono","chrono-tz"}; allowed={"eos-genetic","chrono-tz","parquet"}
bad=sorted({(name[n["id"]],name[d["pkg"]]) for n in m["resolve"]["nodes"] for d in n["deps"] if name[d["pkg"]] in watch and name[n["id"]] not in allowed})
print("✗ neue Nutzer von chrono/chrono-tz (Ausnahme gilt nur für eos-genetic und parquet):",bad) if bad else print("ok")
sys.exit(1 if bad else 0)'

step "Format + Clippy (eigene Crates: -D warnings)"
"$ROOT/scripts/in-builder.sh" bash -c "set -e; cargo fmt --check $OWN; cargo clippy -q --locked --no-deps $OWN --all-targets -- -D warnings"

step "Tests (nativ, ganzer Workspace inkl. eos-genetic; bekannte Nachzug-Rote per Sperrklinke)"
# Exit-Status von cargo zählt, nicht ein Textmuster (Codex d0bbcbe P1); rote Tests nur, wenn sie in
# scripts/nachzug-rot.txt stehen, und jeder Eintrag dort muss rot sein (Liste wird nur kürzer).
mkdir -p "$ROOT/target"
# Ohne aktuellen Status darf ein alter Testlauf den Containerfehler nicht verdecken.
: > "$ROOT/target/ci-test.rc"
"$ROOT/scripts/in-builder.sh" bash -c 'cargo test --locked --workspace --no-fail-fast -- -q > target/ci-test.log 2>&1; echo $? > target/ci-test.rc'
test -s "$ROOT/target/ci-test.rc"
grep -E "^test result" "$ROOT/target/ci-test.log" | grep -vE " 0 passed; 0 failed" | grep -c "test result" | sed 's/^/Testprogramme mit Tests: /'
python3 -I "$ROOT/scripts/test-sperrklinke.py" "$ROOT/target/ci-test.log" "$(cat "$ROOT/target/ci-test.rc")"

step "Oberfläche: Einhänge-Skript (ui-1.1)"
python3 -I "$ROOT/scripts/test-ui-einhaengen.py"
NODE=$(command -v "${NODE_BIN:-/opt/homebrew/opt/node@22/bin/node}" node | head -1 || true)
[ -n "$NODE" ] || { echo "node fehlt (Tests der Reserve-Auswahl und Zeitzonen)"; exit 1; }
"$NODE" "$ROOT/scripts/test-ui-reserve.js"
"$NODE" "$ROOT/scripts/test-ui-mehrere-autos.js"
"$NODE" "$ROOT/scripts/test-ui-zeitzonen.js"
"$NODE" "$ROOT/scripts/test-ui-kosten.js"
"$NODE" "$ROOT/scripts/test-ui-nothalt.js"

step "Cross-Check x86_64/aarch64/armv7 (musl, cargo-zigbuild check, eigene Crates)"
if [ "${DVHUB_CI_CROSS:-1}" = 0 ]; then echo "übersprungen (DVHUB_CI_CROSS=0)"; else
"$ROOT/scripts/in-builder.sh" bash -c "set -e; for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl armv7-unknown-linux-musleabihf; do echo \$t; cargo-zigbuild check -q --locked --target \$t $OWN; done"
fi

step "Lieferkette: cargo deny + cargo audit"
"$ROOT/scripts/in-builder.sh" bash -c 'cargo deny --locked check > /tmp/deny.log 2>&1; rc=$?; tail -5 /tmp/deny.log; [ $rc -eq 0 ] || { cat /tmp/deny.log | tail -40; exit $rc; }
  cargo audit -q --deny warnings > /tmp/audit.log 2>&1; rc=$?; tail -20 /tmp/audit.log; exit $rc'

step "Geheimnis-Prüfung"
(cd "$ROOT" && bash scripts/check-secrets.sh)

step "Werkzeug-Tests (Python, Host): Schatten-Vergleich"
python3 -I "$ROOT/tools/prod-shadow/test_compare.py"
python3 -I "$ROOT/scripts/test_profile_einhaengen.py"   # 1.1-eigene Profile: Hash-Historie

step "Auslieferung: Paketbau, CI-Abfrage, Bau-Helfer, Installer (Host, ohne Docker und Netz)"
bash "$ROOT/packaging/test/bau-aufraeumen.sh"
bash "$ROOT/packaging/test/image-bau-unversioniert.sh"
python3 -I "$ROOT/scripts/test_ci_check.py"
sh "$ROOT/scripts/test-in-builder.sh"
# Nicht hier (Minuten statt Sekunden): test/release-build, release-helper, release-dev-worker. Sie laufen im vollen Lauf, siehe unten.
(cd "$ROOT" && "$NODE" --test test/check-secrets.test.js test/install-script.test.js test/readme-installation.test.js)

step "Prüfstand-Werkzeuge (P20, Host, Node 22): Werkzeug-Tests + Replay-Korpus aktuell zum Pin"
if [ "${DVHUB_CI_PARITY:-1}" = 0 ]; then echo "übersprungen (DVHUB_CI_PARITY=0)"; else
NODE22=${NODE_BIN:-/opt/homebrew/opt/node@22/bin/node}
NODE_REF_DIR=${NODE_REF_DIR:-$HOME/.worktrees/node-84694cce/dvhub}
[ -x "$NODE22" ] || { echo "✗ Node 22 fehlt ($NODE22)"; exit 1; }
[ -d "$NODE_REF_DIR/node_modules" ] || { echo "✗ Node-Referenz fehlt: $NODE_REF_DIR (git -C ~/Projects/DVhub worktree add --detach ~/.worktrees/node-84694cce 84694cce; npm ci)"; exit 1; }
(cd "$ROOT" && "$NODE22" --test tools/parity/test/*.test.mjs > "$ROOT/target/ci-parity.log" 2>&1) || { tail -30 "$ROOT/target/ci-parity.log"; exit 1; }
grep -E "^# (pass|fail)" "$ROOT/target/ci-parity.log" | tr '\n' ' '; echo
(cd "$ROOT" && PARITY_REPLAY_CHECK=1 NODE_REF_DIR="$NODE_REF_DIR" "$NODE22" --test tools/parity/replay-export.mjs > "$ROOT/target/ci-replay.log" 2>&1) || { tail -30 "$ROOT/target/ci-replay.log"; exit 1; }
grep -E "^# (pass|fail)" "$ROOT/target/ci-replay.log" | tr '\n' ' '; echo
# rust-serve.sh scheitert laut, wenn Config/Datenpfad im Container nicht lesbar sind (Runde 7; startet keine Container).
if [ "$(uname -s)" = Darwin ]; then
  "$ROOT/tools/pruefstand/test/rust-serve-pfade.sh"
else
  echo "Colima-Freigaben werden nur unter macOS geprüft."
fi
fi

step "SBOM (Abhängigkeitsliste aus cargo metadata)"
mkdir -p "$ROOT/bench-out"
"$ROOT/scripts/in-builder.sh" sh -c 'cargo metadata --format-version 1 --locked' | python3 -c '
import json,sys
m=json.load(sys.stdin)
pk=sorted(({"name":p["name"],"version":p["version"],"license":p.get("license"),"source":p.get("source") or "workspace"} for p in m["packages"]), key=lambda x:(x["name"],x["version"]))
json.dump({"format":"dvhub-sbom/1","packages":pk},open(sys.argv[1],"w"),indent=1)
print(len(pk),"Pakete")' "$ROOT/bench-out/sbom.json"

[ "$MODE" = schnell ] && { echo; echo "CI (schnell) grün"; exit 0; }

# R2-4-2: Diese drei Dateien liefen in keiner CI. Sie prüfen den Paketbau, den Updatehelfer und den dev-Worker (unter anderem die
# Heilung des Bau-Checkouts) und brauchen Minuten statt Sekunden, deshalb nur hier und nicht im schnellen Lauf.
step "Release-Werkzeuge: Paketbau, Updatehelfer, dev-Worker (Host, Node)"
mkdir -p "$ROOT/target"
(cd "$ROOT" && "$NODE" --test test/release-build.test.js test/release-helper.test.js test/release-dev-worker.test.js > "$ROOT/target/ci-release.log" 2>&1) || {
  grep -E '^not ok|^# (pass|fail)' "$ROOT/target/ci-release.log" | head -30; exit 1; }
grep -E "^# (pass|fail)" "$ROOT/target/ci-release.log" | tr '\n' ' '; echo

step "Cross-Builds armv7/aarch64/x86_64 (musl, statisch)"
"$ROOT/scripts/cross-build.sh"

step "Tests armv7 unter qemu-user (nur Funktion, Zeiten nicht repräsentativ)"
"$ROOT/scripts/in-builder.sh" sh -c "rm -rf \$CARGO_TARGET_DIR/armv7-unknown-linux-musleabihf/debug/deps && cargo zigbuild -q --locked --tests --target armv7-unknown-linux-musleabihf $OWN >/dev/null 2>&1 || cargo zigbuild --locked --tests --target armv7-unknown-linux-musleabihf $OWN"
# Nur echte Testprogramme (cargo-JSON, profile.test): in deps/ liegt auch das normale Binary `dvhub-<hash>`
# (Bauvoraussetzung der Integrationstests); es druckt nur die Hilfe und gehört nicht in die Schleife.
"$ROOT/scripts/in-builder.sh" sh -c "cargo zigbuild -q --locked --tests --message-format=json --target armv7-unknown-linux-musleabihf $OWN 2>/dev/null | python3 scripts/armv7-testprogramme.py > \$CARGO_TARGET_DIR/armv7-testprogramme.txt"
"$ROOT/scripts/in-builder.sh" sh -c 'fail=0; n=0; for t in $(cat $CARGO_TARGET_DIR/armv7-testprogramme.txt); do
  n=$((n+1)); [ -x "$t" ] || { echo "✗ $t FEHLT (nicht gelaufen: hat ein anderer Bau das Volume benutzt?)"; fail=1; continue; }
  # Tages-Simulationen mit Hunderten Plänen: nativ 15 min Rechenzeit, unter qemu Stunden. Sie laufen nur nativ.
  aus=""; case "$(basename $t)" in weiche_reserve-*) aus="--skip _tag_ --skip trockner_ --skip betrieb_fester --skip betrieb_mit --skip geladen_wird --skip ohne_lohnenden";; esac
  out=$(DVHUB_TEST_EMULATOR=qemu-arm-static qemu-arm-static $t -q $aus 2>&1) || { echo "✗ $t"; echo "$out" | tail -20; fail=1; }
  echo "$(basename $t): $(echo "$out" | grep "test result" | cut -c14-40)"; done; echo "$n Testprogramme unter qemu-arm"; exit $fail'

if [ "${PARITY_BANK:-0}" = 1 ]; then
  step "Vergleichsbank Node ↔ Rust (P20, nur mit PARITY_BANK=1: macOS, Colima, Node-Referenz)"
  NODE_REF_DIR="$NODE_REF_DIR" "$ROOT/tools/parity/bank.sh" rust
fi

step "Budget-Gate (Größe, RSS unter Last)"
if [ "${DVHUB_CI_BUDGET:-1}" = 0 ]; then echo "übersprungen (DVHUB_CI_BUDGET=0)"; else "$ROOT/scripts/budget-gate.sh"; fi

echo; echo "CI grün"
