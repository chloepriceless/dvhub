# DVhub 1.1-dev EnergyLink: alles in einem Container

Ein Container mit **DVhub 1.1 (Rust, Optimierer eingebaut), PostgreSQL 17/TimescaleDB 2.30.2 und dvhub-eebus**.
Gleiche Plattform-Vorgaben und gleicher `/data`-Aufbau wie der 1.0.x-Kombi-Container (`feat/energylink-container`
104a1199): **Update und Rückweg sind ein Tausch des Images mit demselben Volume.**

**1.1 steuert die Anlage wie 1.0.x.** Nur lesend (kein Schreiben an Geräte) läuft es allein mit `DVHUB_READ_ONLY=1` in
der Umgebung, wie 1.0.x.

## Bauen (nur lokal, je Commit reproduzierbar)

    docker/energylink/build.sh                              # arm64 → dvhub-rs-p19-energylink:<sha9>
    PLATFORMS=linux/amd64 docker/energylink/build.sh        # → …:<sha9>-amd64
    PLATFORMS=linux/arm/v7 docker/energylink/build.sh       # → …:<sha9>-armv7 (TimescaleDB aus dem offiziellen Image)

Ohne Netz gebaut: `dvhub` (cargo --locked im Bau-Container), `dvhub-eebus` (Go offline, bitgleich zum 1.0.13-Image),
Weboberfläche/Herstellerprofile (samt `.shipped-hashes.json`) per `git archive` am Node-Pin.

## Budget (gemessen, ARM64-VM auf dem Mac, nicht auf dem Gerät)

| | 1.1-dev | 1.0.x Kombi |
|---|---|---|
| Image | ~200 MB entpackt, ~63 MB Download | ~511 MB |
| RAM frisch gestartet | ~100 MiB (ohne Dateicache ~57 MiB) | ~160 MiB |
| RAM unter Last (3 Mio. Messwerte, Komprimierung, Optimierer, API) | Spitze ohne Dateicache 133–175 MiB; ohne Abbruch mit 476/2, 384/1, 320/1 | 384 MiB ohne Abbruch |
| `/data` nach Jahres-Last | ~200 MB | ~1,2 GB nach einem Jahr (Rechnung) |

`compose.yml` setzt für den ersten Gerätetest 476 MiB (500 MB) Obergrenze / 256 MiB reserviert und 1,5 Kerne; unter Last
bestanden sind auch 384 MiB mit 1 Kern. Auf dem Gerät selbst ist noch nichts gemessen. Messung: `test/budget.sh <image> <MiB> <Kerne>`.

## Container tauschen

Eine neue Version heißt: alten Container stoppen (90 s Frist), neues Image mit **demselben Volume auf `/data`** starten.
Alles Dauerhafte liegt dort: `config/` (Einstellungen), `db/` (Datenbank), `app/` (Geräte-Kennung, Lizenz, Regeln, EEBUS),
`secrets/` (Datenbank-Passwörter). Außerhalb entstehen nur flüchtige Dateien in `/run`. Ohne Volume wären Einstellungen,
Historie und Lizenzbindung nach dem Tausch weg. Nie zwei Container gleichzeitig auf dasselbe Volume.

## Prüfungen (`test/`, alle ohne Netz, Container/Volumes `dvhub-rs-p19-*`)

`grund.sh` (Erststart, Ports, Nutzer, Rechte, Ausfälle, Stopp, Update, Stromausfall), `sonder.sh` (nur lesend,
Profile, fremde/kaputte DB, späte DB, mitgebrachte Config, Herstellerprofile), `rueckweg.sh` (1.0.13 → 1.1 → 1.0.13
→ 1.1 mit gefüllter DB), `budget.sh`, `node-kombi-bau.sh` (1.0.13-Gegenstück), `befunde.sh` (Sicherung
und Rückspielen, Aufzeichnung nach Datenbankausfall, keine Schreibschleife, Verweise in der Config, `DVHUB_READ_ONLY`).
