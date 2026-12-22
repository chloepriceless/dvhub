# WUNSCH-P19-2 – Gesundheits-Schnappschuss erst nach den Migrationen lesen

Auftrag: `.planning/pakete/WUNSCH-P19-2.md` (an P15/P00). Betroffene Teile: Dienst `healthTracker` in
`crates/dvhub/src/serve.rs`, Laden in `crates/dvhub-api/src/integrations_health.rs` (`load_snapshot`).
Übersicht aller bewussten Abweichungen: `docs/ABWEICHUNGEN.md`.

## Was beim ersten Start passierte

Beim allerersten Start auf leerer DB meldete PostgreSQL `ERROR: relation "integration_health_snapshots" does not
exist`: der Gesundheits-Tracker las seinen Schnappschuss (`loadSnapshot`, Node `server.js:2769@84694cce`), bevor
Migration 020 die Tabelle anlegt (P11 legt das Schema im Hintergrund an und meldet erst dann `db.ready()`). Folge war
nur eine Fehlerzeile im DB-Protokoll; ab dem zweiten Start war die Tabelle da und nichts fiel auf.

## Rust jetzt

| # | Stelle | Node (`server.js` @84694cce) | Rust | Grund | Test |
|---|---|---|---|---|---|
| P19-2-1 | Reihenfolge beim Start | `await healthTracker.loadSnapshot()` nach dem Anlegen des Telemetrie-Speichers | der Dienst `healthTracker` wartet in einem eigenen Task auf `db.ready()` (`wait_db_ready`, Frist `HEALTH_SNAPSHOT_WAIT` = 180 s, Abbruch beim Herunterfahren) und ruft `load_snapshot` erst dann auf | P11 meldet `ready()` erst nach `run_pending_migrations`; damit liest Rust nie earlier als Node und die Fehlerzeile entfällt | `crates/dvhub/src/serve.rs::health_tracker_liest_erst_nach_den_migrationen` |
| P19-2-2 | Zweiter Weg des Wunschs | – | **nicht** gewählt: Fehler 42P01 (`undefined_table`) wird nicht still als „leer“ gewertet, `load_snapshot` meld jeden Fehler wie bisher als `health_tracker_load_error` | der Wunsch lässt die Wahl („oder“); das Warten stellt die Node-Reihenfolge her und verbirgt keine echten Lesefehler | wie P19-2-1 |
| P19-2-3 | Wenn die Migrationen nicht fertig werden | Node wartet nicht und liest sofort (eine Fehlerzeile, ein Neustart reicht) | nach Ablauf der Frist wird **nicht** gelesen: in diesem Lauf bleibt der Schnappschuss leer; gesichert wird beim Herunterfahren weiterhin (`persist_snapshot` in der Stufe „Close“) | lieber nothing laden als die Fehlerzeile; 180 s decken die P11-Verbindungsversuche (bis etwa eine Minute) ab | wie P19-2-1 |

## Beleg der Rotation

`health_tracker_liest_erst_nach_den_migrationen` (`crates/dvhub/src/serve.rs`) setzt einen Fake-`DbPort` mit
`ready() == false` als `ctx.db` und startet den Dienst `healthTracker` aus `package_services`:

1. While `ready() == false`: kein Verbindungsversuch an der Fake-Db und keine Zeile `health_tracker_load_error` im
   Ereignis-Protokoll – **rot**, sobald der Dienst ohne das Warten sofort liest.
2. Nach `ready() == true`: der Leseveruch kommt nachträglich (die Fake-Verbindung schlägt fehl, der Zähler zeigt das
   Lesen).

Prüfbefehl: `export CARGO_BUILD_JOBS=2; timeout 2400 scripts/in-builder.sh cargo test -p dvhub-api -p dvhub-store`
(dazu der Testlauf des `dvhub`-Binärpakets, in dem `serve.rs` liegt).

## Offen / Ungeprüft

- Ob Node die Fehlerzeile beim ersten Start überhaupt erzeugt (im Wunsch angemerkt, ungeprüft).
- Ob 180 s als Frist passen (P11-Verbindungsversuche laufen bis etwa eine Minute).