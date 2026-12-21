# S13 Autarq (Stack unter 180 MB): Abweichungen gegenüber Node 84694cce

| # | Stelle | Node | Rust | Stand |
|---|---|---|---|---|
| S13-A2 | Profil „winzig“ (Budget < 192 MB) | shared_buffers 32 MB, work_mem 1 MB, maintenance_work_mem 16 MB, max_connections 15 | shared_buffers 16 MB, maintenance_work_mem 8 MB, max_connections 12 (Rest gleich). Grund: Messung in ganzer VM (Autarq: 512 MB, Stack hart < 180 MB), geteilte Puffer zählen in der cgroup | Tests `winzig_ist_klein_genug_fuer_180_mb`, `profil_skript.rs` |
| S13-A3 | Start-Skript wählt das Profil (`docker/energylink/dvhub-energylink.sh` `mem_budget_mb`) | 1.0.x: fest 64 MB `shared_buffers` | wählt „winzig“/„klein“ nach demselben Budget wie Rust; Werte auf der Befehlszeile, ein Test hält Skript und Rust gleich. Größere Geräte (Budget ≥ 192 MB) unverändert | `profil_skript.rs` (vorher rot) |
| S13-A4 | Leerlauf-Verbindungen der DB (`db_client.rs` `reap_idle`) | deadpool/pg-Pool behält Verbindungen ewig | Auf Kleinstgeräten (Profil „winzig“, Budget < 192 MB) wird eine Verbindung nach 20 s Leerlauf geschlossen (Aufräumen bei jedem Checkout, höchstens alle 10 s): ihr PostgreSQL-Prozess gibt Relcache/Planer-Speicher frei (gemessen 9–12 MB je Leerlauf-Backend, nach großen Abfragen bis 80 MB). Größere Geräte unverändert; Abfrageergebnisse gleich | Test `leerlauf_verbindungen_schliessen_nur_auf_kleinen_geraeten` (vorher rot) |
| S13-A5 | Abfragen über die ganze Historie (`get_telemetry_bounds`, `query_series`; `db_client.rs` `heavy_slot`) | beliebig viele zugleich (Pool 3) | Auf Kleinstgeräten (Profil „winzig“, Budget < 192 MB) läuft davon nur eine zugleich, die übrigen warten (Ergebnis gleich, nur später). Grund: jede solche Abfrage plant alle Blöcke (1276) und hält im PostgreSQL-Prozess 55–75 MB; zwei zugleich = PSS-Spitze 177 MB beim Neustart. Größere Geräte (Budget ≥ 192 MB, EnergyLink) unverändert | Tests `historien_abfragen_einzeln_nur_auf_kleinen_geraeten`, `historien_platz_ist_einzeln_mit_gate_und_frei_ohne` (vorher rot) |

S13-A1 (Container-Grenze ins Speicherbudget) wurde verworfen: der EnergyLink-Container läuft mit 384 MB und bekäme sonst
das Profil „winzig“. Der Autarq fällt schon über den Gerätespeicher (512 MB) in dieses Profil.

Grenze: eine DB mit sehr vielen Chunks (1276, nachgebaute Alt-DB) überschreitet beim Neustart die 180 MB weiterhin (ein einzelnes Backend 120–159 MB). In der Standardeinstellung (14 Tage Einzelwerte, Reste in 30-Tage-Blöcken) entstehen nur einige Dutzend; betroffen wäre nur „Vollständig“ über Jahre.
