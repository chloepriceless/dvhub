Fixtures für dvhub-config (Golden: ../golden, erzeugt mit tools/node-oracle/oracle.mjs).

ref-config-example.json  – dvhub/config.example.json der Referenz (feat/vcl-tor 8c0f34ea, gleich wie
                            release/1.0.10 970ebf36), unverändert
node-test-<sha>.json      – alle config.json, die die Node-Tests der damaligen Referenz 970ebf36 (43 Testdateien mit
                            loadConfigFile/normalizeConfigInput/saveConfigFile) schreiben; mitgeschnitten
                            über einen fs.writeFileSync-Hook in einer Kopie der Referenz (nicht in ihr).
alle übrigen              – synthetische Grenzfälle (Name = Thema)

Neu 20.11. (P3, Ref 8c0f34ea): manufacturer-* (C8–C10, C5), *-pv-coupling-*/deye-lv-acpv-* (C11), eos-*, ev-weekly-*,
pv-strings-*, solcast-*, luox-*, applicable-value-*, schedule-true (C4). Profile für Sonderfälle unter ../profiles/.

Neu 08.12. (P15, Ref 84694cce): pv-plant-set-* (M34 services/pv-plants.js), user-energy-pricing-new-fields*
(validFrom, Grundgebühren, Vergleichs-Festpreis), applicable-value-source-public-* (derivesPublicApplicableValues: nur
wirksam, nie gespeichert). Erzeugt mit oracle.mjs --only gegen einen Wegwerf-Worktree 84694cce.
