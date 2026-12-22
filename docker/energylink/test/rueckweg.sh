#!/bin/bash
# rueckweg.sh <rust-image> <node-image> [mb] — Update 1.0.13 → 1.1-dev → 1.0.13 (→ 1.1-dev) durch Containertausch mit
# DEMSELBEN /data und gefüllter DB (BAUPLAN §4.6). Ohne Netz, nur lokal.
# Geprüft: Daten je Tabelle nicht weniger, Geräte-ID und Speicherprofil gleich, Config bleibt ladbar und speicherbar
# (Änderung der einen Version sieht die andere), keine kaputte Config, Migrationen ohne Fehler, EOS-Ordner von 1.0.x
# bleibt liegen, eine künftige 1.1-Migration (≥ 100, hier nachgestellt) stört 1.0.13 nicht.
. "$(dirname "$0")/lib.sh"
RIMG=$1 NIMG=$2 MB=${3:-476}; C=dvhub-rs-p19-rueck V=dvhub-rs-p19-rueck
W=$(mktemp -d "${P19_TMP:-${TMPDIR:-/tmp}}/rueck.XXXXXX") || exit 1; trap 'rm -rf "$W"; weg' EXIT
weg
lauf() { docker run -d --name "$C" --network none --memory="${MB}m" --memory-swap="${MB}m" --cpus=2 -v "$V:/data" "$1" >/dev/null; }
halt() { docker stop -t 90 "$C" >/dev/null; docker logs "$C" > "$W/log-$1.txt" 2>&1; docker rm "$C" >/dev/null; }
bereit() { warte 240 health && warte 120 store_ok; }
# Zeilen je Tabelle (public/shared, ohne Timescale-Interna) + Prüfsummen der Messwerte.
snap() {
  sql -F ' ' -c "select table_schema||'.'||table_name, (xpath('/row/c/text()', query_to_xml(format('select count(*) as c from %I.%I', table_schema, table_name), false, true, '')))[1]::text from information_schema.tables where table_schema in ('public','shared') and table_type = 'BASE TABLE' order by 1" </dev/null
  echo "ts_summe $(sql -c "select count(*)||':'||coalesce(sum(value_num),0)::bigint||':'||coalesce(min(ts_utc)::text,'-') from timeseries_samples where series_key like 'rueck_%'" </dev/null | tr ' ' '_')"
}
# Config als kanonisches JSON (sortiert) – nur auf dem Mac verglichen, nie ausgegeben.
cfg() { docker cp -q "$C:/data/config/config.json" "$W/cfg-$1.json" && python3 -I -c "import json,sys; print(json.dumps(json.load(open(sys.argv[1])), sort_keys=True))" "$W/cfg-$1.json" > "$W/kan-$1.json"; }
feld() { python3 -I -c "import json,sys; c=json.load(open(sys.argv[1])); print(c.get('schedule',{}).get('defaultGridSetpointW'))" "$W/cfg-$1.json"; }
# Einstellung über die Oberfläche/API ändern wie ein Nutzer: GET /api/config (ohne Geheimnisse) → ändern → POST.
setze() { # <wert> <name>
  api GET /api/config > "$W/get-$2.json" || return 1
  python3 -I -c "import json,sys; d=json.load(open(sys.argv[1])); c=d.get('config',d); c.setdefault('schedule',{})['defaultGridSetpointW']=int(sys.argv[2]); json.dump({'config':c},open(sys.argv[3],'w'))" "$W/get-$2.json" "$1" "$W/post-$2.json" || return 1
  docker cp -q "$W/post-$2.json" "$C:/tmp/post.json" && ex chmod 644 /tmp/post.json && api POST /api/config /tmp/post.json > "$W/antwort-$2.json"
}
vergleich() { # <snap-alt> <snap-neu> — keine Tabelle verliert Zeilen, keine verschwindet
  awk 'NR==FNR { a[$1]=$2; next } { b[$1]=$2 } END { for (t in a) { if (!(t in b)) { print "fehlt " t; r=1 } else if (t != "ts_summe" && b[t]+0 < a[t]+0) { print "weniger " t " " a[t] " -> " b[t]; r=1 } else if (t == "ts_summe" && a[t] != b[t]) { print "Messwerte " a[t] " -> " b[t]; r=1 } } exit r }' "$1" "$2"
}
migfehler() { grep -E "\[migration\].*(fail|error|Fehler)|migrations_incomplete|telemetry_migrations" "$1" | head -3; }

echo "== 1 Erststart 1.0.13 (Node) — $NIMG"; lauf "$NIMG"
bereit && ok "1.0.13 läuft und zeichnet auf" || { no "1.0.13 startet nicht"; docker logs "$C" 2>&1 | tail -30; weg; ende; exit 1; }
echo "     Migrationen: $(sql -c "select count(*)||' (letzte '||max(version)||')' from schema_migrations")"
# Gefüllt wie im Betrieb: 60 Tage 15-min-Werte (38 Reihen), 5 Tage Minutenwerte (40 Reihen), Preise.
I="insert into timeseries_samples(series_key,scope,source,quality,ts_utc,resolution_seconds,value_num,unit)"
sql -c "$I select 'rueck_lang_'||k,'import','test','raw',t,900,(k*1000+extract(epoch from t)::bigint % 9000),'W' from generate_series(1,38) k, generate_series(date_trunc('hour',now())-interval '60 days', date_trunc('hour',now())-interval '5 days', interval '15 minutes') t" >/dev/null \
  && sql -c "$I select 'rueck_roh_'||k,'live','local_poll','raw',t,60,(k*10+extract(epoch from t)::bigint % 900),'W' from generate_series(1,40) k, generate_series(date_trunc('minute',now())-interval '5 days', date_trunc('minute',now())-interval '1 hour', interval '1 minute') t" >/dev/null \
  && ok "DB gefüllt ($(sql -c "select count(*) from timeseries_samples") Messwerte, $(sql -c "select pg_size_pretty(pg_database_size('dvhub'))"))" || no "DB füllen"
setze -55 node1 && ok "1.0.13 speichert eine Einstellung" || no "1.0.13 speichert nicht: $(head -c 300 "$W/antwort-node1.json" 2>/dev/null)"
sleep 5; snap > "$W/s1.txt"; cfg 1; ID1=$(ex cat /data/app/appliance-id); P1=$(ex cat /data/app/storage-profile.json)
[ "$(feld 1)" = -55 ] && ok "Einstellung steht in config.json" || no "Einstellung fehlt in config.json ($(feld 1))"
ex test -d /data/eos && E1=$(ex sh -c 'cd /data/eos && find . -type f | sort | xargs -r md5sum | md5sum') || E1=""
echo "     $(wc -l < "$W/s1.txt") Tabellen, appliance-id gesetzt: $([ -n "$ID1" ] && echo ja), EOS-Ordner: $([ -n "$E1" ] && echo ja || echo nein)"
halt node1

echo "== 2 Update auf 1.1-dev (Rust) — $RIMG"; lauf "$RIMG"
bereit && ok "1.1-dev läuft und zeichnet auf" || no "1.1-dev startet nicht oder zeichnet nicht auf"
snap > "$W/s2.txt"; X=$(vergleich "$W/s1.txt" "$W/s2.txt") && ok "keine Daten verloren (1.0.13 → 1.1)" || no "Daten 1.0.13 → 1.1: $X"
cfg 2; cmp -s "$W/kan-1.json" "$W/kan-2.json" && ok "Config von 1.1 beim Start nicht verändert" || no "Config beim Start verändert"
[ "$(ex cat /data/app/appliance-id)" = "$ID1" ] && ok "Geräte-ID gleich" || no "Geräte-ID geändert"
[ "$(ex cat /data/app/storage-profile.json)" = "$P1" ] && ok "Speicherprofil gleich" || no "Speicherprofil geändert"
api GET /api/config > "$W/get-r.json" && [ "$(python3 -I -c "import json,sys; d=json.load(open(sys.argv[1])); print(d.get('config',d)['schedule']['defaultGridSetpointW'])" "$W/get-r.json")" = -55 ] \
  && ok "1.1 liest die Einstellung von 1.0.13" || no "1.1 liest die Einstellung nicht"
setze -66 rust && ok "1.1 speichert eine Einstellung" || no "1.1 speichert nicht: $(head -c 300 "$W/antwort-rust.json" 2>/dev/null)"
cfg 3; [ "$(feld 3)" = -66 ] && ok "Einstellung von 1.1 steht in config.json" || no "Einstellung von 1.1 fehlt ($(feld 3))"
# Künftige 1.1-Migration (≥ 100, additiv) nachgestellt: 1.0.13 muss sie liegen lassen.
# Gegenprobe der Prüfung selbst („vorher rot“): P19_MUT=daten|id|config verfälscht den Stand in der 1.1-Phase.
case "${P19_MUT:-}" in
  daten) sql -c "delete from timeseries_samples where ctid in (select ctid from timeseries_samples where series_key like 'rueck_roh_%' limit 10)" >/dev/null; echo "     MUTATION: 10 Messwerte gelöscht";;
  id) ex sh -c 'echo 00000000-0000-0000-0000-000000000000 > /data/app/appliance-id'; echo "     MUTATION: Geräte-ID überschrieben";;
  config) ex sh -c 'printf "{kaputt" > /data/config/config.json'; echo "     MUTATION: Config zerstört";;
esac
echo "     schema_migrations: $(sql -c "select string_agg(column_name||' '||data_type, ', ') from information_schema.columns where table_name='schema_migrations'")"
sql -c "create table if not exists p19_rust_probe(id int primary key); alter table p19_rust_probe owner to dvhub; insert into p19_rust_probe values (1) on conflict do nothing; insert into schema_migrations(version, description) values (100, 'p19-probe') on conflict do nothing" >/dev/null 2>"$W/mig.err" \
  && ok "Migration 100 nachgestellt (Tabelle p19_rust_probe)" || no "Migration nachstellen: $(head -1 "$W/mig.err")"
snap > "$W/s3.txt"; halt rust
M=$(migfehler "$W/log-rust.txt"); [ -z "$M" ] && ok "1.1: Migrationen ohne Fehler" || no "1.1 Migration: $M"

echo "== 3 Rückweg auf 1.0.13 (Node)"; lauf "$NIMG"
bereit && ok "1.0.13 läuft nach dem Rückweg und zeichnet auf" || no "1.0.13 startet nach dem Rückweg nicht"
snap > "$W/s4.txt"; X=$(vergleich "$W/s3.txt" "$W/s4.txt") && ok "keine Daten verloren (1.1 → 1.0.13)" || no "Daten 1.1 → 1.0.13: $X"
X=$(vergleich "$W/s1.txt" "$W/s4.txt") && ok "keine Daten verloren über den ganzen Weg (1.0.13 → 1.1 → 1.0.13)" || no "Daten über den Weg: $X"
[ "$(ex cat /data/app/appliance-id)" = "$ID1" ] && ok "Geräte-ID gleich" || no "Geräte-ID geändert"
api GET /api/config > "$W/get-n2.json" && [ "$(python3 -I -c "import json,sys; d=json.load(open(sys.argv[1])); print(d.get('config',d)['schedule']['defaultGridSetpointW'])" "$W/get-n2.json")" = -66 ] \
  && ok "1.0.13 liest die Einstellung von 1.1" || no "1.0.13 liest die Einstellung von 1.1 nicht"
setze -77 node2 && cfg 4 && [ "$(feld 4)" = -77 ] && ok "1.0.13 speichert nach dem Rückweg" || no "1.0.13 speichert nach dem Rückweg nicht"
L=$(ex ls /data/config) || no "Config-Ordner nicht lesbar (Container läuft nicht)"; echo "$L" | grep -qiE 'broken|kaputt|defekt' && no "kaputte Config gesichert: $(echo $L)" || ok "keine kaputte Config"
if [ -n "$E1" ]; then [ "$(ex sh -c 'cd /data/eos && find . -type f | sort | xargs -r md5sum | md5sum')" = "$E1" ] && ok "EOS-Ordner von 1.0.x unverändert" || echo "     (EOS-Ordner von 1.0.13 selbst weitergeschrieben)"; fi
[ "$(sql -c 'select count(*) from p19_rust_probe')" = 1 ] && ok "Tabelle der 1.1-Migration bleibt" || no "Tabelle der 1.1-Migration fehlt"
halt node2
M=$(migfehler "$W/log-node2.txt"); [ -z "$M" ] && ok "1.0.13: Migrationen ohne Fehler nach dem Rückweg" || no "1.0.13 Migration: $M"
grep -iE "error|fehler" "$W/log-node2.txt" | grep -viE "lastError|errorCount|no usable system locales|integration_health|ECONNREFUSED|ENETUNREACH|EAI_AGAIN|getaddrinfo|fetch failed" | head -5 | sed 's/^/     Hinweis node2: /'

echo "== 4 noch einmal vor auf 1.1-dev"; lauf "$RIMG"
bereit && ok "1.1-dev läuft wieder" || no "1.1-dev startet nicht"
snap > "$W/s5.txt"; X=$(vergleich "$W/s4.txt" "$W/s5.txt") && ok "keine Daten verloren (1.0.13 → 1.1, zweites Mal)" || no "Daten: $X"
halt rust2
echo "     Platz /data: $(docker run --rm -v "$V:/data" --entrypoint du "$RIMG" -sm /data | cut -f1) MB"
weg; ende
