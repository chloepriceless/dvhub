<p align="center">
  <img src="assets/dvhub-wordmark.png" alt="DVhub" width="560" />
</p>

<p align="center">
  <strong>Hack the Grid</strong> — Direktvermarktung als Software, ohne neue Hardware.
</p>

**DVhub** macht eine PV-Anlage mit Speicher direktvermarktungs-tauglich und steuert sie als
Home Energy Management System (HEMS): Es bildet die DV-Schnittstelle des Direktvermarkters in
Software nach, plant Akku, E-Auto und Geräte nach Day-Ahead-Preisen und läuft komplett auf eigener
Linux-Hardware, ohne Cloud-Zwang. Getestet mit Victron und LUOX Energy (ehem. Lumenaza).

**Version 1.1 ist die aktuelle Version.** Sie ist in Rust neu geschrieben, hat denselben
Funktionsumfang wie 1.0.x und steuert die Anlage wie die Node-Fassung — braucht aber deutlich weniger
Speicher: Auf der Referenzanlage (Radxa A7S) sind es im Betrieb rund 35 MB RAM für DVhub (gemessen am 17.12.2026).
Der Planer OHMRAKEL (Rust-Port des EOS-Optimierers) läuft im DVhub-Prozess, nicht mehr als eigener EOS-Container.

> [!NOTE]
> **Du hast schon eine Anlage mit 1.0.x?** Paket-Installationen bekommen 1.1 unter Einstellungen → Update im Kanal stable
> angeboten. git-Installationen auf stable stellen sich beim nächsten Dienststart von selbst um, Docker-Anlagen über den
> Installer. Daten und Einstellungen bleiben, der Rückweg ist möglich: [Bestandsanlagen](#bestandsanlagen-10x).
> Der letzte Stand von 1.0.x ist der Tag [`v1.0.12`](https://github.com/chloepriceless/dvhub/tree/v1.0.12).

> [!IMPORTANT]
> **Free & Pro — DVhub ist Source Available unter der [Energy Community License (ECL-1.1)](LICENSE.md).**
> **DVhub Free** kostet nichts und läuft selbst gehostet. Die **Pro-Funktionen** schaltest du mit einem
> Lizenzschlüssel frei — einmalig gekauft (Pro S/M/L) oder im Jahresabo (Pro XS/XL/XXL, 1 Seat = 1 kWp).
>
> | Stufe | Modell | Anlagengröße | Preis |
> |---|---|---|---|
> | **Free** | kostenlos, selbst gehostet | — | 0 € |
> | **Pro S** | Einmalkauf | bis 40 kWp | 149 € |
> | **Pro M** | Einmalkauf | bis 70 kWp | 199 € |
> | **Pro L** | Einmalkauf | bis 100 kWp | 249 € |
> | **Pro XS** | Jahresabo | 10–24 kWp | ab 30 € / Jahr |
> | **Pro XL** | Jahresabo | 25–100 kWp | ab 62,50 € / Jahr |
> | **Pro XXL** | Jahresabo | ab 101 kWp | ab 299 € / Jahr |
>
> **Pro enthält:** DV-Schnittstelle mit VPN-Manager · Optimierung mit EOS/OHMRAKEL (Akku, E-Auto, Geräte) ·
> Wallbox-Steuerung · Historie über den Tag hinaus (Woche bis Gesamtzeitraum) · Familien-Dashboard.
> Für die Lizenzgrenze zählt nur die volle kWp-Zahl: 24,9 kWp gelten als 24 kWp.
> Das Jahresabo enthält zusätzlich bevorzugten Support per E-Mail. Preise inkl. MwSt., Kauf über Polar.
>
> **[Preise und Vergleich auf dvhub.de →](https://dvhub.de/#preise)** ·
> **[Lizenzbedingungen →](https://dvhub.de/lizenzbedingungen/)** ·
> Details: [DVhub Pro](#dvhub-pro) und [Lizenz](#lizenz)

| | |
|---|---|
| **Status** | Version 1.1.1 (Rust), `main` ist der Entwicklungsstand 1.1.2-dev — Änderungen in [`CHANGELOG.md`](CHANGELOG.md) |
| **Getestet mit** | LUOX Energy · Victron Ekrano-GX / Cerbo-GX · Fronius AC-PV |
| **Plattform** | Linux mit systemd: Debian-Paket für arm64 (z. B. Raspberry Pi) und amd64 (64-Bit-PCs mit Intel oder AMD), Release-Paket auch für armhf (armv7) · Docker (Compose) |
| **Laufzeit** | ein Rust-Programm (statisch gebaut, kein Node, kein Python); Datenbank PostgreSQL/TimescaleDB |
| **Lizenz** | Energy Community License (ECL-1.1) · Pro per Lizenzschlüssel · [Drittlizenzen](THIRD-PARTY-LICENSES.md), für 1.1 zusätzlich [`packaging/THIRD-PARTY-1.1.md`](packaging/THIRD-PARTY-1.1.md) |

---

## Funktionen

### Neu in 1.1.1

- **Neue Lizenz:** Energy Community License (ECL-1.1). Der Quelltext bleibt offen und DVhub Free kostenlos. Neu ist, dass die Lizenzprüfung nicht
  entfernt oder umgangen werden darf. Versionen bis 1.1.0 bleiben unter der ECL-1.0.
- **Sicherheit:** EEBUS-Hilfsprogramm mit aktuellem Go; heikle Funktionen fragen auch im Heimnetz nach dem API-Token.
- **Strompreis:** Aufschlag in Prozent auf den Börsenpreis und eine einstellbare feste Einspeisevergütung mit „gilt ab“.
- **Leitstand:** Vorschau über 24 bis 120 Stunden wählbar.
- **Prognose:** Nebelmodus für die PV-Prognose; Forecast.Solar rechnet wieder mit Dächern in mehreren Richtungen.
- **Not-Halt:** zeigt je Gerät, ob das Zurücksetzen angekommen ist, und versucht es sonst erneut.
- **Speicherplatz:** DVhub löscht Messwerte aus Platzmangel nur noch, wenn wirklich wenig Platz frei ist.
- **Historie:** Monat und Jahr öffnen auf schwachen Geräten schneller.

Alles Weitere und was vor dem Update zu beachten ist, steht in [`CHANGELOG.md`](CHANGELOG.md).

### Neu in 1.1.0

Der Funktionsumfang entspricht 1.0.12; die bewussten Abweichungen stehen in
[`docs/ABWEICHUNGEN.md`](docs/ABWEICHUNGEN.md) und [`docs/abweichungen/`](docs/abweichungen/). Neu oder anders:

| Neu | Was es tut | Edition |
|---|---|---|
| **In Rust neu geschrieben** | Ein Programm statt Node mit Hilfsprozessen; gesteuert wird wie mit 1.0.x (nur lesend allein mit `DVHUB_READ_ONLY=1`). Statische Programme für arm64, amd64 und armv7, je unter 32 MiB ([Prüfbericht](docs/reviews/2026-12-16-rust-1.1/release-rc1.md)). Weniger Speicher: rund 35 MB RAM für DVhub auf der Referenzanlage. | Free |
| **Planer OHMRAKEL im Prozess** | Der EOS-Optimierer OHMRAKEL42 läuft als Rust-Port in DVhub selbst (`crates/eos-ohmrakel`); es gibt keinen EOS-Container mehr, weder im Docker-Weg noch im Paket. Die Ergebnisse stimmen in den 96 Vergleichsfällen bitgenau mit der Python-Vorlage überein ([Review](docs/reviews/2026-12-16-rust-1.1/README.md)). | Pro |
| **Zeitvariable Tarife (Zeitzonen)** | Festpreise mit Zeitbändern, etwa Octopus Heat oder Go, HT/NT: Uhrzeit, Wochentage und Monate je Band, höchstens 24 Bänder je Tarif. Die Bänder wirken im Preis-Ausblick, im Leitstand (Zone und nächster Wechsel), in der Historie (Auswertung je Zone, Vergleichspreis) und in der Preisreihe für den Planer. Ein aktives §14a-Modul-3-Fenster geht vor. Details: [A-P14-22/23](docs/abweichungen/P14.md). | Free |
| **Reserve für ungeplanten Verbrauch: Aus / Weich / Fest** | Unter Einstellungen → Akku-Grenzen. „Weich“ ist ein Planungsziel (der Akku darf darunter fallen, die Automatik lädt bei günstigen Zeiten nach, optional mit eigenem Zeitfenster), „Fest“ plant nie darunter. Beschreibung und Tests: [weiche Reserve](docs/reviews/2026-12-16-rust-1.1/weiche-reserve.md). Am echten Wechselrichter noch nicht gemessen. | Pro |
| **Tagesbilanz schätzt Messlücken** | Laufende Tageskosten zählen nur vorwärts. Fällt die Messung aus (ungültiger Poll, Neustart, mehr als 15 Minuten Abstand), schätzt DVhub die Lücke aus Leistung davor und danach und weist die geschätzten Viertelstunden aus (`estimatedSlots`, `missingSeconds`, unbewertete Mengen). Lücken über 24 Stunden bleiben offen. Details: [P12.md Nr. 39](docs/abweichungen/P12.md). | Free |
| **Mehrere E-Autos** | Weitere Autos an weiteren evcc-Ladepunkten plant DVhub mit (`optimizer.evCars`), mit gemeinsamem Leistungsbudget für alle Ladepunkte. Ohne die Liste ändert sich nichts. Details: [mehrere-autos.md](docs/abweichungen/mehrere-autos.md). | Pro |
| **Preise: vollständige Tage, keine Nullpreise aus Lücken** | Der Day-Ahead-Abruf prüft die Vollständigkeit je Tag und Preiszone; ein kürzerer Abruf verdrängt keine bekannten Preise mehr. Ungültige Preise werden verworfen statt zu 0 ct zu werden, echte Null- und Negativpreise bleiben gültig ([A-P14-24/25](docs/abweichungen/P14.md)). | Free |
| **Lastprognose ohne Python** | pvlib ist als Teilmenge nativ in Rust nachgebaut. StatsForecast entfällt; die Lastprognose nutzt das SQL-Wochentagsmittel (VRM oder Konstante als Rückfall), siehe [A-P13-1/2](docs/abweichungen/P13.md). | Free |
| **.deb-Pakete und apt-Quelle** | Ein Debian-Paket `dvhub` mit DVhub, Datenbank, Planer und EEBUS, ohne Docker; getrennte Kanäle `stable` und `dev`, ältere Versionen bleiben in der Quelle für den Rückweg. Siehe [Installation](#installation). | Free |
| **Docker-Weg mit zwei Containern** | DVhub und TimescaleDB, ohne EOS-Container ([`docker/compose.yml`](docker/compose.yml), [Einstieg](docs/DOCKER-EINSTIEG.md)). Gleiche Volumes und Namen wie bei 1.0.x, damit Update und Rückweg nur ein Image-Tausch sind. | Free |
| **Datenplatte am USB** | Die Datenbank lässt sich auf einen USB-Stick oder eine USB-SSD verlegen (`dvhub-datenplatte`); nur die Datenbank zieht um, Konfiguration und Lizenz bleiben auf dem Gerät. Beim .deb enthalten. | Free |

### Grundfunktionen

| Funktion | Edition |
|---|---|
| **Leitstand** mit Energiefluss, Live-Werten, Day-Ahead-Preisen und Steuerung · Explorer | Free |
| **Kleine Börsenautomatik** (Stufe 1 und 2) und **Negativpreis-Schutz** | Free |
| **Sicherheits-Gates**: EEG/§14a-Schreibsperre, SoC-/Entlade-Boden, Not-Halt, Lese-Modus | Free |
| **Akku-Steuerung und Abregelung** für viele Hersteller (Profile in [`dvhub/hersteller/`](dvhub/hersteller/), Reife je Gerät in [`docs/hersteller/`](docs/hersteller/); viele davon Beta, am Gerät ungeprüft) | Free |
| **Peak Shaving** (15-Minuten-Mittel, Leistungsentgelt in €) und **Netzanschluss-Grenze** | Free |
| **Integrationen**: Home Assistant, Loxone, evcc, MQTT, EMHASS, TeslaMate, Shelly, Benachrichtigungen | Free |
| **§14a-Steuerbox (EEBUS)**, Heizstab, Shelly | Free |
| **Prognosen** für PV und Last (Ensemble aus mehreren Anbietern) | Free |
| **Historie** — Tagesansicht | Free |
| **Datenspende** an die RWTH Aachen *(freiwillig)* | Free |
| **DV-Schnittstelle** (Modbus-Server für den Direktvermarkter, PLEXLOG-kompatibel oder LUOX-Belegung) mit **VPN-Manager** | Pro |
| **Optimierung mit EOS/OHMRAKEL** für Akku, E-Auto und planbare Geräte | Pro |
| **Wallbox-Steuerung** nach Plan über evcc, OpenEVSE oder go-e, „Sofort laden“ | Pro |
| **Historie** — Woche, Monat, Jahr und Gesamtzeitraum mit Finanzkarten | Pro |
| **Familien-Dashboard** | Pro |
| **Installateurs-Portal** *(freiwillig, nur mit Kopplung und Freigabe)* | Pro |

Die vollständige Liste steht unter [Funktionsumfang](#funktionsumfang) und [DVhub Pro](#dvhub-pro).
Die Änderungen von 1.0.12 und früher stehen in [`CHANGELOG.md`](CHANGELOG.md).

---

## Bilder

Alle Bilder stammen aus einem lokal gestarteten DVhub 1.0.10 mit synthetischen Messwerten
(Lese-Modus, keine echte Anlage). Die Oberfläche von 1.1 baut darauf auf; neue Bedienelemente (Zeitbänder, Reserve,
mehrere Autos) sind darin noch nicht zu sehen, Bilder von 1.1 folgen. Sie folgen dem hellen oder dunklen Design deines GitHub-Themes.

### Leitstand

Live-Werte, Energiefluss, Day-Ahead-Preise, E-Auto-Plan und Netzanschluss auf einen Blick.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/leitstand-2026-11-13-dunkel.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/leitstand-2026-11-13-hell.png" />
    <img src="assets/screenshots/leitstand-2026-11-13-dunkel.png" alt="DVhub Leitstand mit Energiefluss, Netzanschluss-Grenze und E-Auto-Plan" width="900" />
  </picture>
</p>

### Historie

Monat mit Finanzkarten: Netzbezug, Gestehungskosten, Einnahmen, vermiedene Kosten und Energiebilanz.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/historie-monat-2026-11-13-dunkel.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/historie-monat-2026-11-13-hell.png" />
    <img src="assets/screenshots/historie-monat-2026-11-13-dunkel.png" alt="DVhub Historie, Monatsansicht mit Finanzkarten" width="900" />
  </picture>
</p>

Jahr mit Netto-Analyse je Monat und Energiefluss.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/historie-jahr-2026-11-13-dunkel.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/historie-jahr-2026-11-13-hell.png" />
    <img src="assets/screenshots/historie-jahr-2026-11-13-dunkel.png" alt="DVhub Historie, Jahresansicht mit Netto-Analyse und Energiefluss" width="900" />
  </picture>
</p>

### E-Auto-Wochenplan

Eine Karte je Abfahrtstag: Abfahrt, Mindest-Ladestand, „zuhause ab“ und Verbrauch der Fahrt. Darüber steht in Klartext, was DVhub daraus macht.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/e-auto-wochenplan-2026-11-13-dunkel.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/e-auto-wochenplan-2026-11-13-hell.png" />
    <img src="assets/screenshots/e-auto-wochenplan-2026-11-13-dunkel.png" alt="DVhub E-Auto-Wochenplan mit Karten je Abfahrtstag" width="900" />
  </picture>
</p>

### Einstellungen: Netzanschluss

Bezugsgrenze des Hausanschlusses mit Sicherheitsabstand und Reihenfolge beim Zurücknehmen.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/einstellungen-netzanschluss-2026-11-13-dunkel.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/einstellungen-netzanschluss-2026-11-13-hell.png" />
    <img src="assets/screenshots/einstellungen-netzanschluss-2026-11-13-dunkel.png" alt="DVhub Einstellungen, Netz und Recht, Netzanschluss-Bezugsgrenze" width="900" />
  </picture>
</p>

### Familien-Dashboard

Die vereinfachte Ansicht für den Haushalt, gedacht auch für ein Wanddisplay.

<p align="center">
  <img src="assets/screenshots/familie-2026-11-13.png" alt="DVhub Familien-Dashboard" width="900" />
</p>

### Am Handy

Alle Seiten passen sich an schmale Bildschirme an.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/handy-leitstand-2026-11-13-dunkel.png" />
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/handy-leitstand-2026-11-13-hell.png" />
    <img src="assets/screenshots/handy-leitstand-2026-11-13-dunkel.png" alt="DVhub Leitstand am Handy" width="300" />
  </picture>
</p>

---

## Inhaltsverzeichnis

- [Funktionen](#funktionen) · [Neu in 1.1.1](#neu-in-111) · [Neu in 1.1.0](#neu-in-110)
- [Bilder](#bilder)
- [Installation](#installation)
- [Funktionsumfang](#funktionsumfang)
- [DVhub Pro](#dvhub-pro)
- [Oberflächen](#oberflächen)
- [Prognose, Optimierung &amp; Steuerintelligenz](#prognose-optimierung--steuerintelligenz)
- [Integrationen](#integrationen)
- [DVhub Price Feed](#dvhub-price-feed)
- [Sicherheit &amp; Betrieb](#sicherheit--betrieb)
- [Direktvermarktung kompakt](#direktvermarktung-kompakt)
- [API und Konfiguration](#api-und-konfiguration)
- [Changelog](#changelog)
- [Lizenz](#lizenz)

---

## Installation

> [!NOTE]
> Stand DVhub 1.1.1. Für neue Geräte mit Debian, Ubuntu oder Raspberry Pi OS (arm64, amd64) ist das Debian-Paket der
> einfachste Weg, sonst Docker. Bestandsanlagen mit 1.0.x aktualisieren auf ihrem bisherigen Weg (unten).

### Debian-Paket und apt-Quelle

Das Paket `dvhub` bringt DVhub, PostgreSQL/TimescaleDB, den Planer und EEBUS mit; Docker ist nicht nötig
([`packaging/deb/`](packaging/deb/)).

```bash
sudo curl -fsSLo /usr/share/keyrings/dvhub-archive-keyring.gpg https://apt.dvhub.de/dvhub-archive-keyring.gpg
echo "deb [signed-by=/usr/share/keyrings/dvhub-archive-keyring.gpg] https://apt.dvhub.de stable main" | sudo tee /etc/apt/sources.list.d/dvhub.list
sudo apt update
sudo apt install dvhub
```

Danach läuft die Weboberfläche auf Port 8080 des Geräts.

- **Architekturen:** arm64 und amd64. Für armv7 (armhf) gibt es das Release-Paket (siehe unten), kein .deb.
- **Voraussetzungen:** Debian, Ubuntu oder Raspberry Pi OS mit systemd (≥ 247).
- **Kanäle:** `stable` (Version 1.1.x) und `dev` (Vorabstände, `1.1.1~dev.<Zeit>.<Commit>`). Ein Vorabstand kann nicht in
  `stable` landen. Die letzten fünf Versionen je Architektur bleiben in der Quelle, damit
  `apt install dvhub=<version>` zurückgehen kann.
- **Ablage:** Dienst in `/usr/lib/dvhub`, alle Daten unter `/var/lib/dvhub`. Die Datenbank lässt sich mit
  `dvhub-datenplatte` auf einen USB-Datenträger verlegen.
- **Nicht für Bestandsanlagen:** Läuft auf dem Gerät schon DVhub aus `install.sh` oder Docker, bricht die Installation
  mit Hinweis ab. Diese Anlagen aktualisieren auf ihrem Weg (unten).

### Docker

[`docker/compose.yml`](docker/compose.yml) startet **zwei** Container: DVhub und TimescaleDB (PostgreSQL 17).
Einen EOS-Container gibt es nicht mehr, der Planer läuft in DVhub. Das Image `bikinibottomcapital/dvhub`
(`:1.1.1`, `:1.1`, `:latest`; amd64 und arm64) enthält kein Node.

```bash
curl -fsSL https://raw.githubusercontent.com/chloepriceless/dvhub/main/docker/install.sh | bash
```

- Der Installer legt `./dvhub` mit `compose.yml` und `.env` (zufällige Passwörter) an und startet beide Container.
  Erneut ausgeführt aktualisiert er (Images, `compose.yml`, Datenbank-Version) und behält `.env` und Daten.
- DVhub läuft im Host-Netz (Modbus zur Anlage, DV-Modbus-Server auf Port 502, mDNS-Suche). Webseite: `http://<host>:8080`.
  Die Datenbank ist nur auf `127.0.0.1:5433` erreichbar.
- Speichergrenzen laut Vorgabe: DVhub 192 MB, Datenbank 224 MB (in `docker/.env` änderbar).
- Von Hand: `docker/.env.example` als `.env` kopieren, beide Passwörter setzen (`DVHUB_TAG` leer = `latest`), dann
  `docker compose -f docker/compose.yml --env-file docker/.env up -d`.
- Einsteiger-Anleitung zu Ports und erstem Aufruf: [`docs/DOCKER-EINSTIEG.md`](docs/DOCKER-EINSTIEG.md)
  (Stand 1.0.x, die Hinweise zu EOS gelten in 1.1 nicht mehr); technische Einzelheiten: [`docker/README.md`](docker/README.md).
- Rückweg auf 1.0.x (von Hand, im Installationsordner; 1.0.x braucht seine eigene `compose.yml` mit EOS-Container):
  `curl -fsSL -o compose.yml https://raw.githubusercontent.com/chloepriceless/dvhub/v1.0.12/docker/compose.yml`,
  in `.env` `DVHUB_TAG=1.0.12` und `COMPOSE_PROFILES=eos` setzen (ohne EOS: leer lassen), dann `docker compose up -d`.
  Den Installer auf 1.0.x nicht erneut laufen lassen; zurück auf 1.1 mit dem Installer und `--tag latest`. Daten,
  Konfiguration und Geräte-ID bleiben.

### Release-Paket (für Fortgeschrittene)

Signierte Pakete `dvhub-1.1.1-<arch>.tar.gz` (arm64, amd64, armhf) liegen am
[GitHub-Release v1.1.1](https://github.com/chloepriceless/dvhub/releases/tag/v1.1.1).
`packaging/install.sh <paket.tar.gz> --kanal stable --allowed-signers release-keys/allowed_signers` installiert eines
frisch und ohne Node: Dienst `dvhub.service` unter `/opt/dvhub`, Konfiguration in `/etc/dvhub/config.json`, Daten in
`/var/lib/dvhub`. Läuft ein lokales PostgreSQL, legt das Skript Rolle und Datenbank an und stellt es schreibarm ein.
Die Signatur wird gegen die Datei `--allowed-signers` geprüft (der Release-Schlüssel steht in
[`release-keys/allowed_signers`](release-keys/allowed_signers)).

### Bestandsanlagen (1.0.x)

Daten, Einstellungen, Zugangsschlüssel und Geräte-ID bleiben beim Wechsel auf 1.1 erhalten; der Rückweg auf 1.0.x ist
auf jedem Weg möglich.

- **Paket-Installation** (Standard ab 1.0.9): Einstellungen → Update zeigt 1.1.1 im Kanal stable an. Zurück mit
  „Vorige Version wiederherstellen“ oder `sudo /usr/local/libexec/dvhub-release rollback`.
- **git-Installation auf stable** (`install.sh`): Sie stellt sich wie bisher beim nächsten Dienststart von selbst auf
  das neueste Release-Paket um, jetzt also auf 1.1.1. Danach gilt der Rückweg der Paket-Installation; er führt auf das
  neueste 1.0.x.
- **Docker:** den Installer erneut ausführen (siehe oben); er holt die `compose.yml` von 1.1 (ohne EOS-Container) mit.
  Von Hand gehören wieder beide Teile zusammen: `compose.yml` aus `v1.1.1/docker/compose.yml` holen, `DVHUB_TAG` leer
  bzw. auf `1.1.1` setzen, `docker compose pull && docker compose up -d --remove-orphans`. Zurück auf 1.0.x: siehe
  Docker oben (Handschritte).
- Einstellungen, die nur 1.1 kennt (Zeitbänder, mehrere Autos), ignoriert 1.0.x nach dem Rückweg beziehungsweise
  verliert sie beim Speichern.
- Der Einzeiler `install.sh` im Hauptordner ist der Installer von 1.0.x. Er richtet eine git-Installation ein, die sich
  danach wie oben auf 1.1.1 umstellt; für neue Geräte ist das Debian-Paket der direktere Weg.

### Hardware

Die Referenzanlage ist ein Radxa A7S (rund 35 MB RAM für DVhub). Das Docker-Budget liegt bei 192 MB für DVhub und
224 MB für die Datenbank; für den Autarq PV Controller (512 MB) gibt es ein eigenes, kleineres Datenbankprofil
([`docs/abweichungen/S13-autarq.md`](docs/abweichungen/S13-autarq.md)). Die Python-Prognosemodule entfallen: pvlib ist
nativ nachgebaut, StatsForecast gibt es nicht mehr.

### Erster Aufruf

Standardport ist `8080` (in den Einstellungen änderbar). Beim ersten Aufruf startet der Einrichtungsassistent:
Hersteller wählen, Adresse der Anlage eintragen, fertig.

- Leitstand: `http://<host>:8080/`
- Familie: `http://<host>:8080/family` *(DVhub Pro)*
- Integrationen: `http://<host>:8080/integrations`
- Historie: `http://<host>:8080/history.html`
- Explorer: `http://<host>:8080/explorer.html`
- Einstellungen: `http://<host>:8080/settings.html`
- API-Dokumentation: `http://<host>:8080/api-docs.html`

---

## Funktionsumfang

Funktionen ohne Kennzeichnung sind in **DVhub Free** ohne Lizenzschlüssel nutzbar. Was einen
Lizenzschlüssel braucht, ist mit *(DVhub Pro)* markiert und steht gesammelt unter [DVhub Pro](#dvhub-pro).

### Direktvermarktung &amp; Steuerung

- **DV-Modbus-Server** auf Port `502` mit FC3/FC4 Read und FC6/FC16 Write; Registerbelegung umschaltbar (`dvInterface.profile`): **PLEXLOG-kompatibel** (Standard) oder **LUOX/Lumenaza** *(DVhub Pro — ohne Lizenz startet der Server nicht; der Victron-Modbus-Client und der Steuerpfad bleiben frei)*
- **LAN-only-Zugriffsschutz** für den Modbus-Server: nur Loopback und private Netze, oder eine eigene Liste (`modbusAllowedClients`)
- **EEBUS** — §14a-Steuerbox des Netzbetreibers und EEBUS-Wärmepumpen/-Wallboxen, über den Hilfsprozess `dvhub-eebus` — [EEBUS.md](docs/EEBUS.md)
- **Akku-Steuerung** über das gemeinsame Schreibtor: Victron (Grid Setpoint, Ladestrom, Min-SoC, Entladegrenze), Sungrow (auch zwei Wechselrichter) und weitere Hersteller als Beta. Alle Schreibwege laufen durch dieselben Sperren
- **Abregelung** für Direktvermarkter-Vorgaben und Negativpreise bei vielen Herstellern (Beta), mit Prüfung der Gerätekennung vor dem ersten Write
- **Transport** wahlweise Modbus TCP oder MQTT (Venus OS)
- **Universal-Profile** für Anlagen, deren Werte nur in Home Assistant oder Loxone vorliegen (MQTT `dvhub/input/…` oder HTTP-Push) und für nicht nativ unterstützte Wechselrichter über eine MQTT-Bridge — [MQTT-Schema](docs/MQTT-SCHEMA.md), [Loxone](docs/LOXONE.md), [Deye über Node-RED](docs/DEYE-NODERED-BRIDGE.md)
- **Negativpreis-Schutz** — blockiert die Einspeisung, sobald der Preis unter 0 ct/kWh fällt
- **Rechtliches Schreibgate (EEG/§14a)** — Netzladen und Netzentladung nur bei freigegebenen Flags (`allowGridCharge`/`allowGridDischarge`)
- **Entlade-Boden** — kein entlade-aktivierender Write, wenn der SoC unbekannt, veraltet oder unter `hardFloorSocPct` ist
- **Not-Halt „als ob DVhub aus ist“** — nimmt DVhubs eigene Vorgaben einmal zurück und schreibt danach nichts mehr. Messwerte und Protokoll laufen weiter; der Zustand überlebt einen Neustart
- **Peak Shaving** mit 15-Minuten-Mittel und Leistungsentgelt in €, **Netzanschluss-Grenze** und **§14a nach Bedarf**
- **Day-Ahead-Preise** mit Heute-/Morgen-Daten, **Schedule-System** mit Defaults und Overrides, **kleine Börsenautomatik** (Stufe 1 und 2, `forecastAware`)
- **Kosten- und Preislogik** für Netz, PV und Akku über `userEnergyPricing`, mit datumsbasierten Bezugspreisen, §14a Modul 3 und zeitvariablen Tarifen

### Prognose &amp; Optimierung

- **PV-Prognose** mit nativ in Rust gerechnetem pvlib-Modell, dazu Solcast, pvnode, forecast_solar, Open-Meteo und VRM im **Ensemble**, gewichtet nach dem Prognosefehler; **Nebel-Korrektur** und **Accuracy-Tracking**
- **Lastprognose** aus dem SQL-Wochentagsmittel
- **Planer OHMRAKEL** *(DVhub Pro)* im Prozess: Akku, E-Auto, planbare Geräte, Reserve, Netzanschluss-Grenze
- **Interner Planer** mit MILP (HiGHS) oder Heuristik und **Marktprämien-Modulation** (`optimizer.tariff.feedInIncludeMarketPremium`)
- **Abgeregelte Energie** — strahlungskalibrierte Schätzung — [in einfacher Sprache erklärt](dvhub/docs/ABREGELUNG-ERKLAERT.md)

### Daten, Historie &amp; Betrieb

- **PostgreSQL-Telemetrie**, bei vorhandener Erweiterung mit TimescaleDB; Einzelwerte, Minuten- und 15-Minuten-Stufen
- **Historie** mit Analyse-Karten, CSV- und Parquet-Export; **VRM-Import** zum Füllen von Lücken
- **Prometheus-Metriken** unter `/api/metrics`
- **DB-Backup** per Download und geplant, Ziel lokal oder SMB-Share

### Integrationen &amp; Plattform

- **Home Assistant** (JSON und MQTT-Discovery), **Loxone**, **EOS/EMHASS**, **evcc**, **TeslaMate**, **Shelly**, eingebauter **MQTT-Broker** (nur lokal)
- **E-Auto** *(DVhub Pro)*: Wochenplan mit Mindest-Ladestand je Abfahrtstag, „Max-Ladestand, wenn günstig“, Einmal-Ziel; Wallbox über evcc, OpenEVSE oder go-e; „Sofort laden“ übersteuert den Plan
- **Planbare Verbraucher** und Heizstäbe (MYPV Elwa, AC Thor) — [Anleitung](docs/PLANBARE-GERAETE.md)
- **Datenspende** *(opt-in)* an die COMSYS-Datenspende (RWTH Aachen) und **Ortsnetz-Auslastung** *(opt-in)*
- **Installateurs-Portal** *(opt-in, DVhub Pro)*
- **Benachrichtigungen** über Telegram, Pushover und ntfy; **Uptime-Kuma-Heartbeat**
- **VPN-Manager** *(DVhub Pro)* für OpenVPN, WireGuard und IPsec zum Direktvermarkter
- **Fern-Support** — kundeninitiierter, zeitbegrenzter Tunnel und Support-Bundle

---

## DVhub Pro

**DVhub Free** kannst du ohne Lizenzschlüssel und ohne Zeitlimit nutzen. Ausgewählte Funktionen brauchen eine
**DVhub-Pro-Lizenz**. Sie werden **serverseitig** durchgesetzt, nicht nur in der Oberfläche versteckt, und gelten
**netzwerkunabhängig**: Auch im eigenen LAN sind sie ohne aktive Lizenz aus. Der LAN-Bypass betrifft nur die
API-Token-Anmeldung.

> DVhub entsteht in meiner Freizeit. Der Quelltext ist offen, und das soll so bleiben. Mit einer Pro-Lizenz hilfst du mit,
> dass ich weiter daran arbeiten kann. Bitte umgeh die Lizenzprüfung nicht, das ist nur fair.

Verbindlich ist die [Lizenz](LICENSE.md): Sie verbietet, die Lizenzprüfung zu entfernen oder zu umgehen.

### Was ist Pro?

| Feature (intern) | Funktion | Ohne Lizenz |
|---|---|---|
| `dv-interface` | **DV-Schnittstelle** — Modbus-Server (Port 502) für den Direktvermarkter | Server startet nicht; der Victron-Client und alle anderen Integrationen laufen weiter |
| `eos` | **Optimierung mit EOS/OHMRAKEL** (Arbitrage, Akku, E-Auto, Geräte) | Der Planer steuert nicht; Fallback auf die freie kleine Börsenautomatik, Prognosewerte bleiben sichtbar |
| *(Wallbox-Brücke)* | **Wallbox-Steuerung** — Ladeplan und „Sofort laden“ | Die Brücke schaltet nicht (`pro_required`); die Anzeige im Leitstand bleibt |
| `family-dashboard` | Familien-Dashboard (`/family`, `/api/family/*`) | `403 pro_required` |
| `vpn-manager` | Einstellungen → VPN | `403 pro_required` |
| `forecast-inspector-eos` | EOS-Inspector in den Prognose-Einstellungen | dito |
| `history-multiperiod` | Historie Woche/Monat/Jahr/Alle | `403 pro_required`; die **Tagesansicht bleibt frei** |

> **Frei:** kleine Börsenautomatik Stufe 1 und 2, Leitstand, Historie-Tagesansicht, Prognose-Anzeige,
> Victron-Client und andere Anlagen-Integrationen, Negativpreis-Schutz und alle Sicherheits-Gates.

### Aktivierung

1. Lizenz kaufen auf **https://dvhub.de/#preise** (Einmalkauf oder Jahresabo, Checkout über Polar). Du erhältst einen Lizenzschlüssel im Format `DVHB-XXXX-XXXX-XXXX-XXXX`.
2. **Einstellungen → Lizenz** öffnen (oder `/settings.html#license`).
3. Schlüssel einfügen → **Aktivieren**. DVhub prüft gegen **https://license.dvhub.de**; bei Erfolg steht der Status auf **Aktiv**.
4. DVhub prüft die Lizenz einmal täglich im Hintergrund; manuell mit **Jetzt prüfen**.
5. **Lizenz entfernen** setzt den Status auf **Keine Lizenz** zurück.

Headless-Aktivierung (z. B. für Provisioning):

```bash
curl -X POST http://127.0.0.1:8080/api/license/activate \
  -H "Authorization: Bearer ${DVHUB_API_TOKEN}" \
  -H "Content-Type: application/json" \
  -d '{"key": "DVHB-XXXX-XXXX-XXXX-XXXX"}'
```

### Lizenz-Architektur (Kurzfassung)

- **Source of Truth** ist Keygen auf `license.dvhub.de`. Der Kauf läuft über Polar (Webhook → Keygen).
- **Eine Box je Lizenz:** Der Schlüssel wird an die aktivierte Box gebunden. Bindet eine andere Box die Lizenz an sich, meldet die bisherige Box den Umzug und zeigt den Weg zurück (Einstellungen → Lizenz → „An diese Box binden“).
- **Offline-Kulanz:** Ist `license.dvhub.de` nicht erreichbar, läuft DVhub mit dem zuletzt gespeicherten Status weiter, begrenzt auf 14 Tage.
- **Persistenz:** `license_state.json` im Datenordner (Mode `0600`). Der Klar-Schlüssel verlässt den Server nie über die API.

---

## Oberflächen

Alle Seiten sind card-basiert, nutzen das Aurora Design System und sind bis 430 px Breite responsiv. Die Topbar führt zu
**Leitstand**, **Familie**, **Integrationen**, **Historie**, **Explorer** und **Einstellungen**. DVhub 1.1 bringt dieselben
Seiten mit; neu sind die Bedienelemente für Zeitbänder, die Reserve und mehrere Autos.

- **Leitstand** (`/`): DV-Schaltstatus und Börsenpreis, Energiefluss, Netzleistung je Phase, Akku und PV, Day-Ahead-Chart mit Schedule-Auswahl, Planer-Plan, Kacheln **Netz · Zähler**, **Netzanschluss** und **E-Auto**, **Not-Halt**, letzte Ereignisse
- **Historie** (`/history.html`): Tag frei, Woche/Monat/Jahr/Alle mit Pro; Finanzkarten, Preisvergleich, Analyse-Karten (Sankey, Heatmap, Tagesprofil, Autarkie-Kalender, Lastdauerlinie u. a.), Auswertung je Tarifzone, abgeregelte Energie, CSV- und Parquet-Export
- **Familien-Dashboard** (`/family`, *DVhub Pro*): vereinfachte Haushaltsansicht mit Energiefluss, Fahrzeug- und Geräte-Kacheln und Screensaver-Modus
- **Integrationen** (`/integrations`): Status und Konfiguration aller externen Anbindungen als Karten
- **Explorer** (`/explorer.html`): freies Erkunden der Zeitreihen und Rohdaten
- **Einstellungen** (`/settings.html`): Bereiche nach Aufgabe (Meine Anlage, Strompreise, Betriebsart, Geräte, Netz &amp; Recht, Prognosen, System, Freigaben, Status u. a.), oben die Lizenz-Karte, eine Suche findet jede Einstellung
- **API-Dokumentation** (`/api-docs.html`) und Einrichtungsassistent beim ersten Aufruf

---

## Prognose, Optimierung &amp; Steuerintelligenz

DVhub entscheidet vorausschauend und vollständig lokal, ohne Cloud-Pflicht.

1. **Prognose** — PV-Ertrag mit dem in Rust nachgebauten pvlib-Modell (Standort, Modulausrichtung, Anlagenparameter), dazu Cloud-Anbieter (Solcast, pvnode, forecast_solar, Open-Meteo, VRM) als Eingänge eines nach Prognosefehler gewichteten Ensembles. Die Hauslast kommt aus dem SQL-Wochentagsmittel. Nebel-Korrektur und Accuracy-Tracking gegen die Messwerte. Der Unterschied zu 1.0.x: Python und StatsForecast entfallen ([P13.md](docs/abweichungen/P13.md)).
2. **Optimierung** — Der Planer **OHMRAKEL** plant Akku, E-Auto und Geräte über Viertelstunden-Slots gegen die Day-Ahead-Preise, mit Netzanschluss-Grenze, Reserve und zeitvariablen Tarifen. Ohne Pro-Lizenz fällt DVhub auf die freie kleine Börsenautomatik zurück. Daneben rechnet ein interner Planer mit MILP (HiGHS) oder Heuristik. Die **Marktprämien-Modulation** bewertet die Einspeisung am realen Direktvermarktungs-Margin statt am Rohspot.
3. **Forecast-aware Börsenautomatik** — dimensioniert Reserve und Hoarding-Gate aus dem erwarteten PV-Ertrag der nächsten 24 Stunden.

Hintergrund zur Preisprognose und zum Horizont: [`docs/PREISPROGNOSE-EOS.md`](docs/PREISPROGNOSE-EOS.md).

---

## Integrationen

- **Home Assistant** — JSON-Endpunkt und MQTT-Auto-Discovery
- **Loxone** — Textformat zum Lesen, HTTP-Push als Messwert-Eingang ([Anleitung](docs/LOXONE.md))
- **EOS / EMHASS** — Messwerte und Preise raus, Optimierung rein
- **evcc** — Ladepunkte und Fahrzeug im Leitstand; mit Pro gibt DVhub den Ladeplan an die Wallbox weiter
- **MQTT** — eingebauter Broker (nur lokal) und Publisher
- **TeslaMate**, **Shelly** und Smart Plugs
- **VRM** zum Nachladen historischer Daten; **Benachrichtigungen** über Telegram, Pushover und ntfy; **Uptime-Kuma-Heartbeat**

---

## DVhub Price Feed

DVhub betreibt unter **`dvhub.online`** einen zentralen Preisfeed für EPEX-Day-Ahead-Preise:

- **Alle EPEX Day-Ahead Bidding Zones** (AT, BE, BG, CH, CZ, DE-LU, DK1, DK2, ES, FI, FR, NL, NO1-5, PL, SE1-4, …)
- **Historische Daten** ab 2020, stündlich vor dem 01.10.2024, danach in 15-Minuten-Auflösung
- **Primärquelle:** Energy Charts (Fraunhofer ISE / SMARD.de) · **Fallback:** ENTSO-E Transparency Platform

DVhub holt die Preise automatisch ab; es muss kein Port freigegeben werden. `epex.priceSource` steuert das Verhalten:

- **`dvhub`** (Standard) — Preise von `dvhub.online`, mit Energy Charts als stillem Fallback. Nur in diesem Modus funktionieren Zonen-Liste, Lücken-Anzeige und Backfill.
- **`public`** — direkt von Energy Charts, ohne `dvhub.online`.

Der Endpunkt ist über `epex.priceApiUrl` einstellbar. Neu in 1.1: Der Abruf prüft Vollständigkeit je Tag und Zone und verwirft ungültige Preise ([A-P14-24/25](docs/abweichungen/P14.md)).

| Methode | Pfad (Upstream) | Beschreibung |
|---------|------|--------------|
| `GET` | `/api/zones` | Alle verfügbaren Preiszonen mit Abdeckungsinfo |
| `GET` | `/api/prices?start=...&end=...&zone=DE-LU` | Preise für Zeitraum und Zone |
| `GET` | `/api/prices/gaps?zone=DE-LU` | Fehlende Daten finden |
| `POST` | `/api/backfill` | Backfill für eine Zone anstoßen |

DVhub spiegelt diese als `/api/epex/zones`, `/api/epex/gaps` und `POST /api/epex/backfill`.

---

## Sicherheit &amp; Betrieb

- **DV-Modbus-Server LAN-only** — nur Loopback und private Netze oder eine eigene Liste (`modbusAllowedClients`)
- **LAN-Trust** — `security.lanTrust` (`open`/`restricted`/`strict`) steuert, was Geräte im Heimnetz ohne Token dürfen
- **API-Token** für den Zugriff von außen; Rotation über die API
- **TLS** mit eigenem Zertifikat über `tlsCertPath`/`tlsKeyPath`
- **Schreibtor mit Sperren** — jeder Schreibweg läuft durch dieselben Gates (EEG/§14a, SoC-Boden, Not-Halt, Lese-Modus)
- **Fern-Support unter deiner Kontrolle** — erreichbar ist die Box nur über einen von dir geöffneten, zeitbegrenzten Tunnel
- **Datensicherung** — Download und geplantes Backup, lokal oder per SMB
- **Konfiguration und Geheimnisse** — Zugangsdaten werden in Ausgaben unkenntlich gemacht; die Lizenzbindung liegt im Datenordner

---

## Direktvermarktung kompakt

### Wozu eine DV-Schnittstelle?

Eine Direktvermarktungs-Schnittstelle verbindet den Direktvermarkter mit deiner Anlage, damit:

- Live-Werte abgefragt werden können
- Steuersignale bei negativen Preisen oder Vermarktungsvorgaben ankommen

Der Direktvermarkter kann so Einspeisung bewerten, regeln und wirtschaftlich steuern.

### Warum DVhub statt Plexlog?

Der physische Plexlog kann Live-Daten liefern, aber die Steuerung moderner Victron-Setups ist in der Praxis oft
unflexibel oder nicht vollständig nutzbar. DVhub liest die Daten direkt vom GX-Gerät und beantwortet die
PLEXLOG-kompatiblen Modbus-Anfragen in Software — ohne zusätzliche Hardware.

### Wer braucht das?

Nach dem Solarspitzengesetz benötigen PV-Anlagen ab **25 kWp** typischerweise eine DV-Schnittstelle für die
Direktvermarktung. Kleinere Anlagen können freiwillig teilnehmen.

### Warum ist das auch unter 30 kWp interessant?

Mit der diskutierten **Pauschaloption / MiSpeL** wird Direktvermarktung auch für kleinere Anlagen mit Speicher
attraktiver, weil Speicher flexibler aus PV und Netz geladen werden dürfen und die Vermarktung wirtschaftlich
interessanter wird.

### MiSpeL-Status

Zum Redaktionsstand (Frühjahr 2026):

- die BNetzA-Festlegung soll bis **30. Juni 2026** finalisiert werden
- die **EU-beihilferechtliche Genehmigung** steht noch aus
- die Konsultationsphase wurde im **Oktober 2025** abgeschlossen

### Offizielle Links

- [BNetzA MiSpeL Festlegungsverfahren](https://www.bundesnetzagentur.de/DE/Fachthemen/ElektrizitaetundGas/ErneuerbareEnergien/EEG_Aufsicht/MiSpeL/start.html)
- [BNetzA MiSpeL Artikel/Überblick](https://www.bundesnetzagentur.de/DE/Fachthemen/ElektrizitaetundGas/ErneuerbareEnergien/EEG_Aufsicht/MiSpeL/artikel.html)
- [BNetzA Pressemitteilung (19.09.2025)](https://www.bundesnetzagentur.de/SharedDocs/Pressemitteilungen/DE/2025/20250919_MiSpeL.html)
- [Anlage 2: Pauschaloption Eckpunkte (PDF)](https://www.bundesnetzagentur.de/DE/Fachthemen/ElektrizitaetundGas/ErneuerbareEnergien/EEG_Aufsicht/MiSpeL/DL/Anlage2.pdf)
- [BMWK FAQ Solarspitzengesetz](https://www.bundeswirtschaftsministerium.de/Redaktion/DE/Dossier/ErneuerbareEnergien/faq-zur-energierechtsnovelle-zur-vermeidung-von-stromspitzen-und-zum-biomassepaket.html)

### LUOX-Anbindung

Für LUOX brauchst du in der Praxis:

1. Meldung, dass eine PLEXLOG-kompatible DV-Schnittstelle vorhanden ist
2. VPN-Tunnel zu LUOX (OpenVPN, WireGuard oder IPsec — verwaltbar im VPN-Manager)
3. DVhub lauscht auf Port `502`. Läuft der Tunnel im VPN-Manager von DVhub, fragt LUOX DVhub direkt ab — keine
   Weiterleitung nötig. Ist 502 auf dem Gerät belegt, weicht DVhub auf 1502 aus und leitet am Tunnel-Interface
   502 → 1502 um (`dvhub-modbus-redirect.sh`).

**Tunnel auf dem Router (z. B. Unifi):** Endet der Tunnel nicht bei DVhub, muss der Router Port `502` aus dem
Tunnel an DVhub weiterleiten. Falls die GUI das nicht sauber abbildet, hilft das Skript
[`20-dv-modbus.sh`](20-dv-modbus.sh) für die iptables-Regeln.

---

## API und Konfiguration

Alle Endpunkte mit Zugangsregeln stehen in [`docs/API.md`](docs/API.md) (Stand 1.0.10; die Pfade gelten in 1.1
unverändert, Abweichungen stehen in [`docs/abweichungen/`](docs/abweichungen/)). Die Swagger-Oberfläche unter
`/api-docs.html` zeigt die Kern-Endpunkte mit Beispiel-Antworten.

- Der `apiToken` steht in der Konfiguration; Aufrufe von außen senden `Authorization: Bearer <apiToken>`.
- `POST /api/config` ersetzt die gesamte Konfiguration — immer das vollständige Objekt senden, oder die
  spezialisierten Endpunkte nutzen.
- Die Konfiguration liegt je nach Installationsweg unter `/etc/dvhub/config.json` (Release-Paket) oder im Datenordner
  `/var/lib/dvhub` (Debian-Paket, Docker: Volume `dvhub-config`).
- Prometheus-Metriken liefert `/api/metrics`.

---

## Changelog

Die vollständige Versionshistorie steht in [`CHANGELOG.md`](CHANGELOG.md) (Keep-a-Changelog-Format, SemVer).
Releases entstehen mit `scripts/release/freigabe-1.1.sh` (Trockenlauf, dann `--los`). Immer nur ein Release
gleichzeitig, ältere Tags nicht neu anstoßen: die Docker-Aliase `:1.1` und `:latest` folgen dem höchsten Tag. Bricht
ein Lauf ab, misst das Skript, was draußen ist, und hält an; nach dem Merge wird von Hand wiederhergestellt.
Die Änderungen von 1.1 gegenüber 1.0.x stehen oben unter [Neu in 1.1.0](#neu-in-110) und, jeweils mit Begründung,
in [`docs/abweichungen/`](docs/abweichungen/).

---

## Lizenz

DVhub steht ab Version 1.1.1 unter der **Energy Community License (ECL-1.1)**, siehe [`LICENSE.md`](LICENSE.md). Versionen bis
einschließlich 1.1.0 bleiben unter der [ECL-1.0](LICENSE-ECL-1.0.md). Beide sind nicht die
„Educational Community License“ (SPDX-Kürzel ECL-1.0 und ECL-2.0). Die Lizenz soll die Energie-Community
unterstützen und den Weiterverkauf der Software verhindern. Einzelne Teile haben eine eigene Lizenz:
`crates/eos-genetic` und `crates/eos-ohmrakel` (Apache-2.0), `crates/dvhub-highs` (MIT).

### Erlaubt

- Betrieb von Energieanlagen mit dieser Software, inkl. Einnahmen aus der Energieerzeugung
- Bezahlte Dienstleistungen, zum Beispiel durch Elektriker: Installation, Konfiguration, Wartung und Support
- Quelltext lesen und ändern, Forks anlegen und Versionen kostenlos weitergeben

### Nicht erlaubt (ohne unsere schriftliche Erlaubnis)

- Verkauf der Software selbst oder abgeleiteter Versionen
- Verkauf von Hardware, auf der die Software vorinstalliert ist
- bezahltes Hosting über den reinen Infrastrukturkosten
- Weitergabe als einer der Hauptbestandteile eines kommerziellen Produkts
- die Lizenzprüfung entfernen, abschalten oder umgehen, auch privat und in Forks
- Pro-Funktionen ohne gültige Lizenz freischalten oder dafür Schlüssel, Patches oder Anleitungen weitergeben

Wer die Software in ein kommerzielles Produkt integrieren möchte, fordert eine
**kommerzielle Lizenz** an, siehe [`COMMERCIAL_LICENSE.md`](COMMERCIAL_LICENSE.md).

> **DVhub Pro** (Lizenzschlüssel) und die **ECL-1.1** sind zwei verschiedene Dinge: Pro schaltet einzelne
> Funktionen frei (siehe [DVhub Pro](#dvhub-pro)), die ECL-1.1 regelt die Nutzung der gesamten Software.
> Diese Übersicht ist nur eine Kurzfassung, verbindlich ist [`LICENSE.md`](LICENSE.md).

### Drittanbieter-Software

DVhub bündelt und nutzt Software Dritter (für 1.1 zusätzlich [`packaging/THIRD-PARTY-1.1.md`](packaging/THIRD-PARTY-1.1.md)). Alle eingebundenen Komponenten stehen
unter permissiven Lizenzen (MIT, Apache-2.0, ISC, BSD-3-Clause, 0BSD) — die
vollständige Auflistung mit Lizenztexten steht in
[`THIRD-PARTY-LICENSES.md`](THIRD-PARTY-LICENSES.md).

---

## Why "Sushi"?

Sushi was a young cat who accompanied the development of this software. He spent
countless hours inspecting keyboards, monitoring logs and ensuring that no
developer became too productive. This release is dedicated to him.
