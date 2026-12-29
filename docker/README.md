# DVhub 1.1 im Container

Seit DVhub 1.1 gibt es keinen EOS-Container mehr: Der Planer (OHMRAKEL) rechnet in DVhub selbst. Die Suite besteht aus
**zwei** Containern, DVhub (Rust, ohne Node) und TimescaleDB (PostgreSQL 17).

| Datei | Zweck |
|---|---|
| `install.sh` | Einzeiler-Installation und Update: Ordner, `compose.yml`, `.env` mit Zufallspasswörtern, Images, Start |
| `compose.yml`, `.env.example` | DVhub + TimescaleDB; die DB-Ersteinrichtung (Rolle `dvhub`, DB `dvhub`, Extension `timescaledb`) steckt als `configs` darin |
| `energylink/` | Bau des DVhub-Images (`build.sh`) und Start-Skript im Container; auch der Ein-Container-Aufbau für den SPiNE EnergyLink, siehe [`energylink/README.md`](energylink/README.md) |
| `timescaledb-slim/` | schlankes Datenbank-Image für schwache Geräte |
| `../.github/workflows/container.yml` | beim Release-Tag: Prüfung, Bau amd64 + arm64, Rauchtest mit `compose.yml`, Veröffentlichung |
| `../Dockerfile`, `docker-entrypoint.sh`, `eos-native/`, `eos-slim/`, `eos-localnative/`, `compose.eos-localnative.yml` | Stand 1.0.x (Node, EOS-Container), von 1.1 nicht benutzt |

## Schnellstart

```bash
curl -fsSL https://raw.githubusercontent.com/chloepriceless/dvhub/main/docker/install.sh | bash
# Optionen: bash -s -- --dir /opt/dvhub | --tag 1.1.0 | --port 8090
```

Voraussetzung: Docker mit Compose ≥ 2.23 (die DB-Einrichtung steckt als `configs.content` in `compose.yml`). Der
Einzeiler ist wiederholbar: `.env` (Passwörter) und Daten bleiben, `compose.yml` und die Images werden erneuert.
`--no-eos` wird weiter angenommen, hat aber keine Wirkung mehr.

Von Hand, im Repo:

```bash
git clone https://github.com/chloepriceless/dvhub.git && cd dvhub
cp docker/.env.example docker/.env      # DB_ADMIN_PASSWORD + DVHUB_DB_PASSWORD setzen
docker compose -f docker/compose.yml --env-file docker/.env up -d
```

Danach `http://<host>:8080`. DVhub läuft im Host-Netz (Modbus zur Anlage, DV-Modbus-Server :502, mDNS-Suche); die
Datenbank ist nur auf `127.0.0.1:5433` erreichbar.

DVhub läuft im Container als Benutzer `dvhub`, behält aber das Recht für Ports unter 1024. Den Modbus-Port für den
Direktvermarkter (Standard 502) stellt man in der Oberfläche ein. Ist er nicht zu öffnen, lauscht DVhub auf 1502 und
leitet am VPN-Interface 502 → 1502 um (braucht `NET_ADMIN`, in `compose.yml` gesetzt).

Den API-Token (für Skripte und den DB-Restore) zeigt:

```bash
docker compose -f docker/compose.yml --env-file docker/.env exec dvhub jq -r .apiToken /etc/dvhub/config.json
```

## Images und Tags

`bikinibottomcapital/dvhub`, gespiegelt nach `ghcr.io/chloepriceless/dvhub`, für `linux/amd64` und `linux/arm64`:
`X.Y.Z`, `X.Y` und `latest` sind Releases. Ein Vorabstand `dev` wird seit 1.1 nicht mehr gebaut; ein vorhandener Tag
`dev` ist kein aktueller Stand.

Die Datenbank kommt aus `timescale/timescaledb:<TIMESCALE_TAG>`. Für schwache Geräte gibt es das schlanke
`bikinibottomcapital/timescaledb-slim` (`TIMESCALE_IMAGE` in `.env`); die CI baut es derzeit nicht neu.

Das mitgelieferte Abbild (TimescaleDB 2.30.2, PostgreSQL 17.11) ist vom Fehler
[timescale/timescaledb#11038](https://github.com/timescale/timescaledb/issues/11038) nicht betroffen. PostgreSQL darf dort nie ohne
eine reparierte TimescaleDB auf 17.12 oder neuer steigen, sonst scheitern alle Hintergrundjobs, auch die Kompression.
Sicher sind 2.27.3, 2.28.5, 2.29.3, 2.30.3, 2.31.2, 2.32.1 und jeweils neuere derselben Reihe sowie alles ab 2.32.1;
2.31.0, 2.31.1 und 2.32.0 sind betroffen.

## Release veröffentlichen

Images entstehen nur bei einem Release-Tag. Den Ablauf führt `scripts/release/freigabe-1.1.sh` (ohne `--los` als
Trockenlauf): Version aus `Cargo.toml`, Tag `vX.Y.Z`, dann baut `container.yml` und veröffentlicht. Passt der Tag nicht
zur Cargo-Version, bricht der Lauf ab.

## Speicher

Obergrenzen in `compose.yml`: Datenbank 224 MB, DVhub 192 MB (in `.env` änderbar: `DB_MEM_LIMIT`,
`DVHUB_MEM_LIMIT`). Gemessen laut `compose.yml`: DVhub etwa 10 MB, während eines Planer-Laufs unter 60 MB.

## Aktualisieren

Im Container wird nicht per `git` aktualisiert, sondern das Image getauscht. Am einfachsten den Installer erneut
ausführen, er holt auch die neue `compose.yml`:

```bash
curl -fsSL https://raw.githubusercontent.com/chloepriceless/dvhub/main/docker/install.sh | bash -s -- --dir <installationsordner>
```

`TIMESCALE_TAG` in `.env` zieht er auf die Vorgabe nach (nur aufwärts und bei gleicher PostgreSQL-Hauptversion; eigene
Stände mit `DVHUB_PIN_VERSIONS=1`). Die Knöpfe „Update“, „Neustart“ und Ähnliche antworten im Container mit einem
Hinweis auf diesen Weg (HTTP 409).

Nach einem erfolgreichen Update entfernt der Installer die alten, nicht mehr benannten Images dieser Suite. Abschalten:
`DVHUB_KEEP_OLD_IMAGES=1` oder eine Datei `.keep-old-images` im Installationsordner. Die Container-Protokolle sind auf
3 × 10 MB je Container begrenzt (`DOCKER_LOG_MAX_SIZE`, `DOCKER_LOG_MAX_FILE`).

## Umstieg von 1.0.x

Volumes, `.env`, Passwörter und Geräte-ID bleiben. Der Installer holt die `compose.yml` von 1.1 und entfernt den
EOS-Container (`--remove-orphans`). Die `EOS_`-Zeilen und `COMPOSE_PROFILES` in `.env` dürfen stehen bleiben; der
Rückweg braucht sie.

**Eigene Anpassungen am EOS-Dienst müssen vorher weg.** Sonst bricht der Installer ab, bevor er etwas ändert, und nennt
Datei und Eintrag. Er löscht und ändert selbst nichts.

- `compose.override.yml` (oder eine eigene Datei aus `COMPOSE_FILE`) mit einem Block `services.eos`: den Block
  entfernen. Steht sonst nichts darin, die Datei umbenennen, zum Beispiel in `compose.override.yml.1.0`.
- `COMPOSE_FILE` in `.env` oder in der Umgebung mit `compose.eos-localnative.yml`: diesen Eintrag streichen. Bleibt nur
  `compose.yml`, kann die Zeile ganz weg.

Vorher eine Kopie der Dateien aufheben. War `DVHUB_TAG` in `.env` auf einen 1.0.x-Stand gesetzt, den Installer mit
`--tag latest` aufrufen.

Zurück auf 1.0.x geht von Hand, mit der `compose.yml` des Tags `v1.0.12` (dort mit EOS-Container):

```bash
curl -fsSL -o compose.yml https://raw.githubusercontent.com/chloepriceless/dvhub/v1.0.12/docker/compose.yml
# in .env: DVHUB_TAG=1.0.12 und COMPOSE_PROFILES=eos (ohne EOS: leer lassen), eigene Überlagerungen wieder einbinden
docker compose up -d
```

## Bestandsdaten übernehmen (native Installation → Container)

**Einfachster Weg:** Auf der alten Anlage den vollen Export „Mit Geheimnissen (Passwort)“ und ein Datenbank-Backup
erstellen; im Container importieren, die Datenbank wiederherstellen und den Container neu starten. Der volle Export
trägt Lizenz, Geräte-Kennung und Schlüssel; die alte Anlage danach nicht mehr parallel betreiben.

Von Hand:

**1. Auf der alten Anlage sichern**

```bash
sudo -u postgres pg_dump -Fc dvhub > dvhub-full.dump
sudo tar czf dvhub-state.tgz -C / etc/dvhub var/lib/dvhub
```

Danach den nativen Dienst stoppen (`sudo systemctl disable --now dvhub`), wenn der Container auf demselben Host laufen
soll; beide wollen dieselben Ports.

**2. Config und Datenverzeichnis in die Volumes legen** (vor dem ersten Start):

```bash
docker compose -f docker/compose.yml --env-file docker/.env create
docker run --rm -v dvhub_dvhub-config:/etc/dvhub -v dvhub_dvhub-data:/var/lib/dvhub \
  -v "$PWD":/in alpine tar xzf /in/dvhub-state.tgz -C /
docker compose -f docker/compose.yml --env-file docker/.env up -d
```

Beim Start passt das Start-Skript die Config an: Datenbank-Verbindung aus `DVHUB_DB_*` und Ports unter 1024 für Web
(80/443) auf 8080/8443.

**3. Datenbank einspielen**

```bash
TOKEN=$(docker compose -f docker/compose.yml --env-file docker/.env exec -T dvhub jq -r .apiToken /etc/dvhub/config.json)
curl -H "Authorization: Bearer $TOKEN" -H 'content-type: application/octet-stream' \
     --data-binary @dvhub-full.dump http://127.0.0.1:8080/api/db/restore
docker compose -f docker/compose.yml --env-file docker/.env restart dvhub
```

Oder in der Oberfläche: Einstellungen → Status → DB-Backup → Wiederherstellen. Der Dump sollte von derselben oder einer
älteren TimescaleDB-Version stammen als der Datenbank-Container.

## DB-Backup im Container

Das Image enthält den PostgreSQL-17-Client; DVhub verbindet sich als DB-Admin (`DVHUB_DB_ADMIN_USER`,
`DVHUB_DB_ADMIN_PASSWORD`). Als Ziel für das geplante Backup ein Verzeichnis unter `/var/lib/dvhub` oder einen
eingehängten Pfad (`/backups`, siehe `compose.yml`) eintragen. `smbclient` ist nicht im Image; einen SMB-Share im
Host-Betriebssystem einhängen und durchreichen.

## Bauen

Das 1.1-Image baut `docker/energylink/build.sh` mit `DB=extern` aus dem Repo-Wurzelordner (Oberfläche und
Herstellerprofile kommen aus demselben Commit). Der genaue Aufruf mit den Go-Modulen steht in
`.github/workflows/container.yml`. Das `Dockerfile` im Wurzelordner baut den Node-Stand 1.0.x.

## Betreiben ohne Compose

```bash
docker run -d --name dvhub \
  -e DVHUB_DB_HOST=timescaledb -e DVHUB_DB_USER=dvhub \
  -e DVHUB_DB_PASSWORD=... -e DVHUB_DB_NAME=dvhub \
  -v dvhub-config:/etc/dvhub -v dvhub-data:/var/lib/dvhub \
  -p 8080:8080 bikinibottomcapital/dvhub:latest
```

Beide Volumes sind Pflicht. `/var/lib/dvhub` trägt die `appliance-id`, an die die Lizenz bindet. Für mDNS-Suche und
Modbus im LAN braucht es `--network host`.

| Variable | Zweck |
|---|---|
| `DVHUB_HTTP_PORT`, `DVHUB_HTTPS_PORT`, `DVHUB_MODBUS_PORT` | Ports, die die Plattform vorgibt |
| `DVHUB_DB_HOST/PORT/NAME/USER/PASSWORD/TIMESCALEDB` | Datenbank-Verbindung; wird in die Config geschrieben |
| `DVHUB_DB_ADMIN_USER`, `DVHUB_DB_ADMIN_PASSWORD` | DB-Admin für Backup und Restore |
| `DVHUB_READ_ONLY=1` | nur lesend: kein Schreiben an Anlage, Wallbox, Relais |
| `DVHUB_SUPPORT_SSH_PORT` | Port des Support-Logins auf `127.0.0.1` (Standard 2222) |

Bei einer TimescaleDB im Container auf Hosts ohne cgroup-Memory (Raspberry Pi mit Standard-Kernel) kann das
Tuning-Skript des Datenbank-Images abstürzen; Abhilfe: `TS_TUNE_MEMORY` fest vorgeben (in `compose.yml` gesetzt).

## Ältere Angaben

Einzelheiten zu 1.0.x (EOS-Container, Node-Heap, Messreihen) stehen in der
[Fassung des Tags v1.0.12](https://github.com/chloepriceless/dvhub/blob/v1.0.12/docker/README.md). Die
Einsteiger-Anleitung [`docs/DOCKER-EINSTIEG.md`](../docs/DOCKER-EINSTIEG.md) ist Stand 1.0.x.
