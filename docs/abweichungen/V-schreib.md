# V-schreib: Schreibmenge des EnergyLink-Containers (14.12.2026)

`energy_state.json` (Tageszähler): der 60-s-Takt (`polling.persist-energy`, Node `persistEnergy`) schreibt in Node jede
Minute. In Rust schreibt `EnergyCosts::persist_periodic` nur, wenn sich Tag oder Zähler (Import, Export, Kosten, Erlös)
seit dem letzten Schreiben geändert haben, spätestens nach 15 min; Beenden und Tageswechsel schreiben immer.
Nur `savedAt` und `lastTs` können dadurch in der Datei bis zu 15 min älter sein; beim Laden wird `lastTs` ohnehin
verworfen (Abweichung S13-Historie), `savedAt` nicht gelesen. Wirkung: höchstens 4 statt 60 Schreibvorgänge je Stunde
bei ruhender Anlage (je ca. 8–10 KiB auf der Platte). Messungen und Rest: siehe Bericht V-schreib.
