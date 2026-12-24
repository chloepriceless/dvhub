# Signierte Release-Pakete für native Installationen

Stand: 05.11.2026 · Branch `feat/release-pakete`, Kanal-Entscheidung `fix/r109-kanal`, Bleeding Edge für Pakete
`feat/r110-lizenz-kanal` (1.0.10)

**Kanäle (Christin, 04./05.11.2026):** 1.0.9 kannte signierte Pakete nur für den stabilen Kanal (Tags `vX.Y.Z`). Ab
1.0.10 können Paket-Boxen auch auf Bleeding Edge (`updateChannel: dev`) wechseln, sobald ein signierter dev-Index
veröffentlicht ist (`channels/index-dev.json` + `.sig`). dev-Pakete baut und veröffentlicht die Eigentümerin vorerst
von Hand aus `main` (Abschnitt 3 und „Einmalig für die Eigentümerin“), später die CI. git-Boxen auf Bleeding Edge
bleiben git und stellen sich nicht um (Abschnitt 5).

Native Boxen (Debian, Raspberry Pi OS, Armbian; arm64, selten armhf und amd64) aktualisieren sich bisher als
git-Checkout: `dvhub-update` holt einen Tag oder `main`, danach `npm install` und `post-update.sh`. Jede Box trägt
so ~73 MB git-Historie und ~1000 Dateien, von denen ~400 zum Laufen gebraucht werden, und `npm install` ist auf
schwachen Boards der langsamste und anfälligste Schritt. Dieses Dokument beschreibt den Ersatz: fertige, signierte
Pakete je Version und Architektur, die die Box nur noch prüft, auspackt und umschaltet.

Docker-Images bleiben, wie sie sind.

## Überblick

```
Mac (lokal)                          GitHub Releases (öffentlich)           Box (root)
build-release.sh v1.0.9  ─►  dvhub-1.0.9-arm64.tar.gz(.sig)   ─►  dvhub-release check|install|rollback
  git archive → Allowlist            dvhub-1.0.9-armhf.tar.gz(.sig)        Download → sha256 → Signatur
  npm ci --omit=dev                  dvhub-1.0.9-amd64.tar.gz(.sig)        → /opt/dvhub/releases/1.0.9
  EEBUS-Binary je Arch (Go quer)     channels/index-stable.json(.sig)       → current umschalten → Neustart
  tar (Node, deterministisch)        channels/index-dev.json(.sig)          → /health → sonst Rückweg
  ssh-keygen -Y sign
publish-release.sh (gh)
```

## 1. Bau auf dem Mac (`scripts/release/`)

`build-release.sh <tag|ref> [--arch arm64,armhf,amd64] [--out DIR] [--key PFAD]`

1. **Export:** `git archive <sha>` in ein leeres Zeitverzeichnis. Der Arbeitsbaum spielt keine Rolle; liegengebliebene
   Dateien, `node_modules` oder lokale Configs können nicht ins Paket rutschen.
2. **Allowlist** (`scripts/release/allowlist.txt`, geprüft von `lib/release-lib.mjs`): nur was eine Box ausführt —
   `dvhub/` ohne `test/`, `docs/`, Lint-Konfiguration und Entwickler-Skripte; die Root-Skripte, die `install.sh`,
   `post-update.sh` und die Hilfsskripte aufrufen (`*-provision.sh`, `dvhub-*.sh`, `pkg-maintain.sh`,
   `stack-update.sh`, `pg-write-tuning.sh`, `20-dv-modbus.sh`); `eos-version.env`, `eos-patches/`,
   `scripts/reconcile-vendor-profiles.mjs`, `scripts/migrate-sqlite-to-pg.sh` mit `db/postgres/migrations`;
   Herstellerprofile und SQL-Migrationen liegen in `dvhub/`; Lizenztexte; `release-keys/allowed_signers`. Nicht
   enthalten: `.git`, `test/`, `tests/`, `docs/`, `assets/`, `installer-portal/`, `support-relay/`, `docker/`,
   `.github/`, Planungsdateien. Die Liste ist „alles verbieten, gezielt erlauben“ (wie `.dockerignore`); eine neue
   Datei im Repo landet erst im Paket, wenn sie dort eingetragen ist. Der Bau bricht ab, wenn eine Datei, die ein
   Skript im Paket aufruft, fehlt (Querprüfung der `$INSTALL_DIR/…`-Aufrufe in `post-update.sh`).
3. **Abhängigkeiten:** `npm ci --omit=dev --ignore-scripts --no-audit --no-fund` im Paketbaum. Vor dem Packen prüft
   der Bau **je Release**, dass keine Produktionsabhängigkeit Lifecycle-Skripte (`preinstall`, `install`,
   `postinstall`), `binding.gyp`, `.node`-Binaries oder `os`/`cpu`-Einschränkungen im Lockfile hat. Schlägt das an,
   bricht der Bau ab — dann wäre `node_modules` nicht mehr architekturneutral (heute: 0 Treffer).
4. **Architekturabhängiges — EEBUS-Binary vorgebaut:** `dvhub-eebus` (Go, enbility eebus-go) wird auf dem Mac quer
   übersetzt (`golang:<GO_VERSION>-alpine`, `CGO_ENABLED=0`, `GOARCH` arm64/amd64/arm mit `GOARM=7`, `-trimpath`,
   `-buildid=`) und liegt im Paket unter `dvhub/eebus/dist/`. Begründung: Das Binary ist statisch und ohne CGO, der
   Querbau braucht keine Emulation und ist reproduzierbar; auf der Box entfallen Go-Download (~70 MB), Übersetzung
   (auf einem Cortex-A53 mehrere Minuten, mit `-p=1` bei < 1,5 GB RAM) und eine weitere Netzabhängigkeit.
   `eebus-provision.sh` nimmt das vorgebaute Binary, wenn es zur Architektur passt (Selbsttest wie bisher), und baut
   nur noch für die C-Fassung (`.eebus-impl-c`) oder ohne passendes Binary selbst.
   EOS und die Python-Prognose bleiben auf der Box (pip-Räder je Plattform und Python-Version, versioniert über
   `eos-version.env` und `requirements.lock`; die venvs liegen außerhalb der Releases und überleben jedes Update).
5. **Format `tar.gz`:** `gzip` ist auf jedem Debian `Priority: required`, `zstd` nicht (auf minimalen Images und
   Raspberry Pi OS Lite nicht garantiert). Der Größenunterschied (~15–20 %) ist bei wenigen MB unerheblich, das
   Entpacken auf schwachen Boards billig.
6. **Reproduzierbar:** Das tar schreibt der Bau selbst (Node, `lib/release-lib.mjs`): Einträge nach Pfad sortiert,
   `mtime` = Commit-Zeit, Besitzer 0/0 `root`, Modi normalisiert (Verzeichnisse 0755, Dateien 0644 bzw. 0755 bei
   gesetztem x-Bit, Symlinks 0777), PAX-Kopf nur für lange Pfade. gzip mit Stufe 9, `mtime` 0 und OS-Byte 3 (Unix).
   Gleiche Ref → gleiche Bytes (Test: zweimal bauen, Hash vergleichen). Grenze: Gleichheit der `.tar.gz`-Bytes gilt
   für denselben zlib-Stand; der Bau protokolliert Node-, npm-, zlib- und Go-Version im Manifest.
7. **Manifest** `.dvhub-release.json` im Paketwurzelordner (damit mitsigniert) und als
   `dvhub-<v>-<arch>.manifest.json` daneben: Format, Version, Kanal, Tag, Git-SHA, Commit-Zeit, Architektur,
   `node_engine` (aus `package.json`), `.node-version`, EOS-Pin, Lockfile-Hash, Werkzeugversionen und die Dateiliste
   mit sha256, Größe und Modus.
8. **Version:** Tag `vX.Y.Z` → `X.Y.Z` (Kanal stable; der Tag muss zur `package.json`-Version passen). Jede andere
   Ref → `<package.json-Version>-dev.<Commit-Zeit UTC JJJJMMTThhmmss>.<sha8>` (Kanal dev). Innerhalb des Kanals
   ordnet die Commit-Zeit. Achtung Semver: `1.0.8-dev.…` sortiert vor `1.0.8`; Kanalwechsel installieren darum
   bewusst „das Neueste des Zielkanals“ (wie heute), nach Rückfrage. Ist dessen Grundversion `X.Y.Z` kleiner als die
   installierte, lehnt die Oberfläche erst mit `downgrade_blocked` ab und installiert nur nach ausdrücklicher
   Bestätigung (`allowDowngrade`, wie beim git-Weg, Strix R-0003). Der Kanal wird gespeichert, sobald der Helfer den
   Auftrag angenommen hat. Scheitert der Auftrag danach oder startet er gar nicht, setzt DVhub ihn zurück (siehe
   „Kanal-Rückfall“ unter 4.).

**Herstellerprofil beim Wechsel der Version:** Wechsle nur auf eine Version, die das eingestellte Herstellerprofil
kennt. Über die Oberfläche und mit `dvhub-release` lehnt DVhub den Wechsel sonst ab. Ist das nicht sicher zu
prüfen (eigenes Profil oder unlesbare Config), geht nur eine sicher neuere Version. Nach einem gescheiterten
Update geht DVhub weiter von selbst zurück. Nur wenn eine unterbrochene Aktualisierung später fortgesetzt wird,
bleibt bei einem Nur-Lese-Profil, das die vorige Version nicht kennt, die neue Version. Bei Docker und einem
git-Checkout von Hand prüft DVhub das nicht: Dort vorher selbst darauf achten. Sungrow gibt es zum Beispiel erst
ab 1.0.10.

**Vergleich mit der letzten Version:** Nach jedem Release `scripts/release/letzte-version.mjs` mit dem neuen Tag
laufen lassen (Aufruf steht im Skript). Solange das fehlt, ist `dvhub/test/rueckweg-profile.test.js` rot, sobald
`package.json` auf der nächsten Nummer steht.

## 2. Signatur: `ssh-keygen -Y`

- **Warum ssh-keygen:** liegt auf jeder Box (openssh-client installieren `install.sh` und `post-update.sh` ohnehin
  für den Fern-Support), kann Ed25519, Namensräume (`-n`) und eine `allowed_signers`-Datei mit mehreren Schlüsseln
  und Gültigkeitsfenstern (`valid-after`/`valid-before`) — genau das, was eine Schlüsselrotation braucht.
  Verworfen: **GnuPG** (auf minimalen Debian-Images nicht installiert, Schlüsselbund-Verwaltung als root schwerfällig),
  **minisign/signify** (kein Debian-Standardpaket), **openssl pkeyutl** (könnte Ed25519, aber ohne Namensräume und
  ohne Mehrschlüssel-Vertrauensdatei — Rotation müssten wir selbst bauen).
- **Schlüssel:** eigener Ed25519-Schlüssel nur für Releases, auf dem Mac unter `~/.config/dvhub-release/` (Ordner
  0700, Datei 0600). Die Skripte nehmen ihn über `--key`; Tests erzeugen Wegwerfschlüssel.
- **Signiert werden** jedes Paket (Namensraum `dvhub-release`) und jeder Kanal-Index (Namensraum
  `dvhub-release-index`; eine Paketsignatur lässt sich so nicht als Index-Signatur ausgeben). Prinzipal:
  `dvhub-release`.
- **Vertrauensanker auf der Box:** `/etc/dvhub-release/allowed_signers` (root:root 0644, bewusst nicht in
  `/etc/dvhub`, das dem Dienstbenutzer gehört). Erstausstattung: `post-update.sh` legt die Datei aus
  `release-keys/allowed_signers` des Checkouts an, wenn sie fehlt — die Vertrauenskette beginnt damit beim heutigen
  git-Update über HTTPS.
- **Rotation:** Ein Paket, das noch mit dem alten Schlüssel signiert ist, liefert eine `allowed_signers` mit altem und
  neuem Schlüssel aus. Die Box übernimmt die Datei nur aus einem Paket, das gegen die *bisherige* Datei geprüft
  wurde, und nur, wenn seine Version neuer ist als die, aus der die Datei zuletzt kam (ein Rückweg auf ein altes Paket
  ändert das Vertrauen nicht). Spätere Pakete mit dem neuen Schlüssel gelten; ein Paket mit neuem Schlüssel liefert
  später die Datei ohne den alten aus.
- **Solange `release-keys/allowed_signers` keinen Schlüssel enthält**, lehnt die Box jedes Paket ab und die
  Umstellung startet nicht. Seit 28.10.2026 steht dort `dvhub-release-2026`
  (`SHA256:ElDpOZLh+Zbish5io+jSOmJmx+TQfWWzG10BMGCbJXY`); ein Test hält die Datei auf bekannte Fingerabdrücke fest.
  Darum vor dem Merge nach main zuerst veröffentlichen (Schritt 4 unter „Einmalig für die Eigentümerin“), sonst zählen git-Boxen im Kanal stable Fehlversuche (Boxen auf Bleeding Edge versuchen es gar nicht).

## 3. Kanäle und Verteilung

- **stable** = Pakete aus `vX.Y.Z`-Tags, als Assets am GitHub-Release des Tags.
- **dev** = Pakete aus `main`, als Assets an einem rollierenden Vorab-Release `dev` (die letzten 3 Stände bleiben
  liegen, ältere räumt `publish-release.sh` weg). Vorerst von Hand: `build-release.sh origin/main` (nach `git fetch`)
  und `publish-release.sh` (siehe „Einmalig für die Eigentümerin“, Schritt 5); später baut die CI bei jedem Push auf
  `main`. Version `<package.json>-dev.<Commit-Zeit JJJJMMTThhmmss UTC>.<sha8>`, z. B.
  `1.0.10-dev.20261105120000.abcdef12`. Damit sie **nach** dem letzten Release sortiert, steht `package.json` auf
  `main` nach jedem Release schon auf der nächsten Nummer (1.0.10 nach 1.0.9; ein Test in
  `test/release-build.test.js` hält das fest, solange `[Unreleased]` Einträge hat). Vierstellige Nummern (1.0.9.1)
  kennt der Box-Helfer nicht (`VERSION_RE`) — sie machten den ganzen Index auf allen Boxen ungültig.
  `publish-release.sh` veröffentlicht ein dev-Paket nur, wenn sein Commit auf `origin/main` liegt (sonst ginge ein
  lokaler, ungepushter Stand an alle Boxen auf Bleeding Edge); im Dry-Run nur ein Hinweis.
  Das Vorab-Release `dev` legt `gh` beim ersten Mal samt Tag `dev` an; der Tag wandert danach nicht mit (die Assets
  sind maßgeblich, nicht der Tag). git-Boxen holen ihn mit `git fetch --tags`, werten aber nur `vX.Y.Z` aus.
- **Index je Kanal** am Vorab-Release `channels` (fester Pfad, nie „latest“):
  `…/releases/download/channels/index-stable.json` und `index-dev.json`, jeweils mit `.sig`. Inhalt: Format, Kanal,
  `latest`, und je Version Tag, Git-SHA, Datum, `node_engine`, Änderungen (CHANGELOG-Abschnitt bzw. Commit-Betreffs) und
  je Architektur `url` (relativ zum Index, z. B. `../v1.0.9/dvhub-1.0.9-arm64.tar.gz`), `sha256`, `size`, `sig`.
  Relative URLs machen Spiegel und den lokalen Test-Server ohne Umschreiben möglich.
- **Quelle auf der Box:** fest im Helfer (`https://github.com/chloepriceless/dvhub/releases/download`), überschreibbar
  nur root-seitig über `/etc/dvhub-release/release.conf` (`base_url=`), nicht aus der Oberfläche.
- `publish-release.sh <build-dir> [--dry-run --dest DIR] [--key …]` legt im Dry-Run genau die GitHub-Struktur
  (`<tag>/<asset>`, `channels/index-*.json`) lokal ab und zeigt die `gh`-Befehle, die es sonst ausführen würde.
  Den bisherigen Index holt es über `gh api …/releases/tags/channels`; nur „gibt es nicht“ (HTTP 404 bzw. kein Index
  des Kanals) heißt erster Index, jeder andere Fehler bricht ab, bevor etwas hochgeht. Den neuen Index lädt es mit
  Signatur unter Zwischennamen (`….new`) hoch und stellt dann um, erst die Signatur, dann den Index. Scheitert das
  Hochladen, bleibt der alte Stand gültig; scheitert das Umstellen (auch mit verlorener Antwort), lädt es das vorher
  geholte alte Paar wieder hoch und prüft es am Release. Fehlt der lebende Index nach einem Abbruch doch, nimmt der
  nächste Lauf den Vorgänger aus `….new` (nie still „erster Index“).

## 4. Box-Seite

### Layout

```
/opt/dvhub/                         root:root 0755  (INSTALL_DIR, bleibt der Bezugspunkt aller Skripte)
├── releases/1.0.9/                 root-eigen, für dvhub nur lesbar (Paketinhalt + .dvhub-release.json)
├── releases/1.0.10/
├── current -> releases/1.0.10      relativer Symlink, atomar per rename(2) umgeschaltet
├── dvhub -> current/dvhub          Kompatibilitäts-Links für jeden Eintrag der obersten Paketebene:
├── post-update.sh -> current/…     andere Units (pkg-maintain, Fern-Support), Hinweise in Doku und Oberfläche
├── eos-provision.sh -> current/…   und alle "$INSTALL_DIR/<skript>"-Aufrufe laufen unverändert über current
├── eos/ eos-venv/ forecast-venv/ bin/   Zustand der Box (venvs, EEBUS-Binary) — außerhalb der Releases
└── .legacy-git/                    der alte git-Checkout nach der Umstellung (Rückweg, später entfernt)
/var/lib/dvhub-release/             root 0755: state.json, status.json, staging/ (0700), Protokolle
/etc/dvhub-release/                 allowed_signers, optional release.conf
/usr/local/libexec/dvhub-release    der Helfer (root, 0755)
```

Die systemd-Unit zeigt ausdrücklich durch `current`:
`WorkingDirectory=/opt/dvhub/current/dvhub`, `ExecStartPre=-+/usr/bin/bash /opt/dvhub/current/post-update.sh`,
`ExecStart=/usr/bin/node /opt/dvhub/current/dvhub/server.js`. Feste Pfade im Code (`/opt/dvhub/forecast-venv`,
`/opt/dvhub/bin/dvhub-eebus`, Hinweise auf `/opt/dvhub/*.sh`) bleiben gültig: venvs und `bin/` sind Box-Zustand,
Skripte erreichen die Kompatibilitäts-Links. `post-update.sh` erkennt das Paket-Layout an `.dvhub-release.json` neben
sich, setzt `INSTALL_DIR` auf den Box-Ordner und `APP_DIR` auf `current/dvhub`, überspringt `npm install`
(`node_modules` ist im Paket) und hält die Unit auf den `current`-Pfaden.

### Helfer `dvhub-release` (Node, nur Bordmittel: `node:*`, `tar`, `ssh-keygen`, `systemctl`, `systemd-run`)

Wie die übrigen `/usr/local/libexec/dvhub-*`: root-eigene Kopie, Platzhalter beim Installieren fest eingetragen,
sudoers nur mit festen Aktionen:

| Aktion | sudo für dvhub | Wirkung |
|---|---|---|
| `check <stable\|dev>` | ja | Index laden, Signatur prüfen, Versionen vergleichen, JSON ausgeben |
| `install <version\|latest> <stable\|dev>` | ja | prüft Argumente, startet den Auftrag als eigene Unit (`systemd-run`), kehrt sofort zurück |
| `rollback` | ja | auf die vorige Version umschalten (ohne Download), als eigene Unit |
| `status` | ja | Fortschritt/Ergebnis des letzten Auftrags (JSON) |
| `migrate [--force]` | nein (root, Zeitgeber) | einmalige Umstellung git → Paket |
| `boot-hook` | nein (aus `post-update.sh`) | Umstellung planen bzw. unterbrochenen Auftrag fortsetzen lassen |
| `recover` | nein (Notfall-Drop-in der Unit) | im Verschieben abgebrochene Umstellung sofort zurücknehmen |

Intern (nicht von Hand): `_job install|rollback|migrate|resume` — der eigentliche Auftrag als eigene Unit; `resume`
prüft nach einem Stromausfall mitten im Update die Gesundheit und bestätigt oder geht zurück. Startet vor dieser
Fortsetzung (Zeitgeber 60 s) schon ein neuer `install`/`rollback`, schließt er den unterbrochenen Auftrag zuerst
auf dieselbe Weise ab.

Ablauf `install`:
1. Sperre (`/run/dvhub-release.lock`), Platz prüfen (Staging und `/opt/dvhub` brauchen je ~3× Paketgröße).
2. Index laden und prüfen (Signatur, Kanal, Architektur), Paket nach `staging/` laden (root 0700; bis zu drei
   Versuche, setzt mit `Range` fort; Größe aus dem Index ist Obergrenze), sha256 und Signatur prüfen.
3. Nach `releases/<v>.partial` entpacken (`tar --no-same-owner --no-same-permissions` als root), jede Datei gegen
   das Manifest prüfen (keine fehlende, keine zusätzliche, Hash stimmt), Version/Architektur im Manifest = Anfrage,
   `node_engine` passt zur installierten Node-Version; dann zu `releases/<v>` umbenennen.
4. `pending` in `state.json` vermerken, `current` atomar umschalten, Kompatibilitäts-Links abgleichen.
5. `post-update.sh` des neuen Releases (Provisionierung, Hilfsskripte, sudoers, Unit; 5 min).
6. `systemctl restart`, Gesundheitsprüfung: `/health` auf `httpPort` (aus der Config) antwortet `ok` mit der neuen
   Version (bis 180 s).
   Startet die neue Version gar nicht (Absturzschleife, ≥ 3 Neustarts laut systemd), bricht die Prüfung sofort ab.
7. Gut → bestätigen, Vertrauensdatei ggf. übernehmen, alte Releases aufräumen (Vorgabe: aktuelles und voriges,
   `keep_releases=2…5` in `release.conf`; entpackt ~93 MB je Release). Schlecht → `current` zurück, Neustart
   (ExecStartPre bringt Hilfsskripte/sudoers des alten Stands zurück), Gesundheit prüfen, Ergebnis `rolled_back`.

`/etc/dvhub` und `/var/lib/dvhub` fasst der Helfer nicht an.

### Oberfläche

`routes/admin-routes.js` erkennt das Paket-Layout (`.dvhub-release.json` über dem App-Ordner) und ruft dann den
Helfer statt git: `check` liefert dieselbe Antwortform wie bisher (`current`, `latest`, `updateAvailable`,
`changelog`); `apply` startet den Auftrag und antwortet sofort; neu `GET /api/admin/update/status` (Fortschritt:
Download, Prüfung, Entpacken, Einrichten, Neustart, Gesundheitsprüfung, Ergebnis) und `POST
/api/admin/update/rollback`. Die Seite fragt den Status alle 2 s ab, überbrückt den Neustart und zeigt das
Ergebnis. Kanalwechsel = Config speichern + `install latest <kanal>`.

**Bleeding Edge auf Paket-Boxen (ab 1.0.10):** Der Wechsel auf `dev` fragt zuerst den Helfer (`check dev`: lädt
`index-dev.json` samt `.sig`, prüft Signatur im Namensraum `dvhub-release-index` und Inhalt). Gibt es keinen
verwertbaren dev-Index (404, Signatur falsch, keine Version, kein Paket für die Architektur der Box), lehnt `POST /api/admin/update/channel` mit 409
`dev_package_unavailable` ab (Config bleibt, kein Auftrag, Protokoll `update_channel_rejected`, Grund im Feld
`detail`); die Oberfläche zeigt „Für Paket-Installationen ist derzeit kein Bleeding-Edge-Paket veröffentlicht. Die
Box bleibt auf Stabil.“ Sonst wie jeder Kanalwechsel: Rückschritt-Prüfung, `install latest dev`, Kanal-Rückfall. Von einem Release
`X.Y.Z` auf einen dev-Stand derselben Grundversion `X.Y.Z-dev.…` gilt als Rückschritt (er stammt nach der
Versionsregel von vor dem Release), außer es ist genau der Release-Commit; mit `allowDowngrade` geht es trotzdem.
`check` und `apply` nehmen den eingestellten Kanal; steht dort `dev`, ist aber kein dev-Index erreichbar (Altbestand,
Import, Index zurückgezogen), prüfen und installieren sie wie in 1.0.9 `stable` und liefern den Hinweis als `notice`
(Protokoll `update_dev_package_unavailable`) — die Rückschritt-Prüfung verhindert dabei, dass ein dev-Stand still auf
ein älteres stabiles Paket zurückfällt. Beta-Funktionen hängen am Kanal (`beta-features.js`) und sind auf einer
Paket-Box im Kanal dev an wie auf einer git-Box. Einen Rückweg Paket → git gibt es nicht: Das Gegenstück der
Umstellung (`revertMigration`) arbeitet nur während der Umstellung selbst, danach ist der alte Checkout in
`.legacy-git/` nicht mehr aktuell und wird beim nächsten Paket-Update entfernt. Docker-Installationen sind nicht
betroffen (kein Manifest, Kanal wie bisher über die Config).

**Kanal-Rückfall:** Nimmt der Helfer einen Kanalwechsel-Auftrag an, speichert DVhub den Kanal und legt einen Vermerk
`<Datenordner>/update-channel-switch.json` an (alter und neuer Kanal, Zeitpunkt vor dem Helfer-Aufruf; überlebt den
Neustart durch den Auftrag). Meldet der Helfer-Status für den ersten `install`-Auftrag danach — oder dessen
Fortsetzung `resume` nach einem Stromausfall — `failed` oder `rolled_back` (Index, Download, Signatur, Gesundheit,
Rücknahme, belegte Sperre), setzt der Server `updateChannel` auf den alten Wert zurück und protokolliert
`update_channel_reverted`; bei `ok` bleibt der neue Kanal. Lässt sich die Config nicht speichern
(`update_channel_revert_error`), bleibt der Vermerk für den nächsten Versuch. Geprüft wird beim Status-Abruf (die
Antwort trägt dann `channelSwitch`), vor jedem neuen Auftrag und — ohne offene Oberfläche — alle 15 s nach dem Start,
solange ein Vermerk liegt. Solange er offen ist, lehnen Update, Rückweg und Kanalwechsel mit 409
`channel_switch_pending` ab (sonst würde das Ergebnis eines zweiten Auftrags dem Wechsel zugerechnet). Wurde der
Kanal inzwischen von Hand geändert, bleibt er (`update_channel_revert_skipped`); nach 6 h ohne passenden Status
verfällt der Vermerk. Ein Auftrag, der 90 min lang seinen Status nicht fortschreibt, gilt nur in den Phasen vor dem
Umschalten (`queued`, `start`, `index`, `download`, `verify`, `unpack`, `verify-files` — Strom weg, bevor der Helfer `pending`
vermerkt, dann gibt es kein `resume`) als verwaist: Rückfall mit Ergebnis `abandoned`, die Sperre ist frei. Ab
`switch` (oder wenn `status` ein offenes Journal meldet, Feld `pending`) wartet der Server auf das Ergebnis von
`resume` — der neue Stand läuft womöglich schon (1.0.10, vorher setzte ein Stromausfall über 90 min den Kanal zu früh
zurück). Kommt 6 h lang kein Lebenszeichen, verfällt der Vermerk ohne Rückfall (`update_channel_switch_expired`).

## 5. Umstellung git → Paket

Einmalig beim nächsten Update einer git-Box:
1. Die Box aktualisiert sich noch einmal auf dem alten Weg (alte Oberfläche: git + `post-update.sh`) auf die erste
   Version mit Paketunterstützung. Deren `post-update.sh` installiert Helfer, sudoers und Vertrauensanker und plant
   die Umstellung als Zeitgeber-Unit (`systemd-run --on-active=120s`), damit sie nicht mit dem Neustart der
   Oberfläche kollidiert.
2. `dvhub-release migrate`: Paket des Kanals stable laden und prüfen (kein Downgrade gegenüber dem Checkout),
   nach `releases/<v>` entpacken, `current` setzen, die versionierten Einträge der obersten Ebene und `.git` nach
   `.legacy-git/` verschieben und an ihrer Stelle Kompatibilitäts-Links anlegen (je Eintrag rename + symlink;
   Journal in `state.json`), Unit sichern und auf `current` umschreiben, `post-update.sh`, Neustart,
   Gesundheitsprüfung.
3. Gesund → fertig; der alte Checkout bleibt in `.legacy-git/` und wird beim nächsten erfolgreichen Paket-Update
   entfernt (abschaltbar mit `/etc/dvhub-release/keep-legacy-git`). Nicht gesund → Links und `current` weg,
   Einträge zurück, Unit zurück, Neustart auf dem git-Stand; erneuter Versuch frühestens nach 24 h, höchstens 5-mal.
4. Ein halb umgestellter Stand bleibt startfähig: die Kompatibilitäts-Links zeigen auf das neue Release, die alte
   Unit (`/opt/dvhub/dvhub/server.js`) startet also schon über `current`.

Nicht automatisch umgestellt (bleiben auf git-Updates, Protokolleintrag und Hinweis in der Oberfläche):
- **Kanal Bleeding Edge** (`updateChannel: dev`, Grund `dev_channel`): kein Index-Abruf, kein Fehlversuch, kein
  Zeitgeber, auch nicht mit `--force`; die Box holt `main` per git wie bisher. Wechselt sie auf stable, stellt der
  nächste Start sie um.
- **eigene `--repo`-Quelle:** `origin` zeigt nicht auf `github.com/chloepriceless/dvhub`. Die Pakete sind aus dem
  offiziellen Repo gebaut und mit dem DVhub-Schlüssel signiert; ein Fork würde stillschweigend durch den offiziellen
  Code ersetzt. Vorschlag: Option `/etc/dvhub-release/release.conf` `migrate_custom_repo=1` bzw.
  `dvhub-release migrate --force` von Hand. Wer eigene Pakete will, baut sie mit eigenem Schlüssel, trägt ihn in
  `allowed_signers` ein und setzt `base_url`.
- **geänderte versionierte Dateien** im Checkout (lokale Patches): nur mit `--force`; sie lägen danach nur noch in
  `.legacy-git/`.
- **`.no-release-packages`** in `/var/lib/dvhub` (Opt-out) und Boxen ohne Schlüssel in `allowed_signers`.

v0.4.x-Boxen: Ihre Oberfläche holt den neuen Stand per git, ruft aber kein `post-update.sh` als root auf (Unit
ohne `ExecStartPre`, keine sudo-Regel), und der neue Stand startet ohne `apiToken` nicht (den erzeugt nur
`install.sh`). Sie brauchen wie beim Sprung auf 1.0 einmal den Installer erneut
(`curl -fsSL https://raw.githubusercontent.com/chloepriceless/dvhub/main/install.sh | sudo bash`; `post-update.sh`
allein reicht nicht); danach läuft die Umstellung wie oben.

## 6. Tests

- Node-Tests (`test/release-*.test.js`): Allowlist, Reproduzierbarkeit (zweimal bauen), Manifest, tar-Leser/-Schreiber,
  Signieren/Prüfen (gut, verändert, falscher Schlüssel, rotierter Schlüssel), Index- und Versionslogik,
  Argumentprüfung des Helfers, Layout-Erkennung, Umschalten/Rückweg im Wegwerf-Wurzelordner.
- Docker-Matrix (`scripts/release/boxsim/`): Debian bookworm mit systemd als PID 1; jede Version v1.0.0…v1.0.8 und
  v0.4.2 mit ihrem eigenen `install.sh` installiert, dann Update über die alte Oberfläche, Umstellung auf das Paket,
  weiteres Paket-Update und Rückweg; Negativfälle. Ergebnisse und Protokolle unter `~/Projects/release-tests/`.

## Ergebnisse (28.10.2026, Prüfstand Debian bookworm arm64, systemd)

Pakete aus diesem Branch (Test-Releases 1.0.9/1.0.10/1.0.11, Wegwerf-Schlüssel), Protokolle und Tabelle unter
`~/Projects/release-tests/` (`RESULTS.md`, `runs/`). Jede Version mit ihrem eigenen `install.sh` installiert, über die
*alte* Oberfläche per git auf die Brücke 1.0.9, automatische Umstellung, Paket-Update auf 1.0.10 über die neue
Oberfläche, Rückweg auf 1.0.9. In jedem Fall fünf Prüfungen (nach Installation, git-Update, Umstellung, Update,
Rückweg) von Markern in Config, Daten, **Datenbank** (gesät → muss wiedergefunden werden) und Box-Zustand, Kanal und
wichtigen Config-Schlüsseln.

- v1.0.0 … v1.0.8 (stable), v1.0.0 und v1.0.8 (dev; seit 04.11. nicht mehr in der Standard-Matrix, dev bleibt git), v0.4.2: alle umgestellt, aktualisiert, zurückgerollt; Datenbank-
  Marker in allen 60 Prüfungen vorhanden, Kanal und Config erhalten. Umstellung ~9–10 s, Paket-Update ~9 s,
  Rückweg ~8 s (lokaler Server; Downloadzeit übers Netz kommt hinzu).
- v0.4.2: braucht wie beim Sprung 0.4 → 1.0 einmal den Installer (die alte Oberfläche ruft kein `post-update.sh`
  als root auf, und der neue Stand startet ohne `apiToken` nicht) — danach normal.
- Negativfälle (v1.0.8), jeweils gegen Zustand, Meldung, aktiven Dienst, erwartetes Release und Marker geprüft:
  verändertes Paket, fremde Signatur, Download bricht immer ab, Vorabprüfung Platz (8-MB-Staging), **Platte läuft
  während des Downloads voll** (echtes ENOSPC: Teil-Download entfernt) → abgelehnt, Box unverändert; Download bricht
  einmal ab → setzt fort; neue Version startet nicht → nach ~20 s zurück.
- Stromausfall mitten im Verschieben (echter Container-Neustart): `recover` läuft vor `post-update.sh`, git-Stand
  gesund, Datenbank erhalten, danach normale Umstellung.
- armv7 (Debian bookworm armhf unter QEMU, v1.0.8 → 1.0.9 per Installer → Paket → 1.0.10 → zurück): ok; unter
  Emulation Umstellung 30 s, Update 30 s, Rückweg 25 s.
- Größe (gleich gemessen, Summe der Dateiblöcke): git-Checkout 1.0.9 164 MB / 8266–8280 Dateien je nach
  Ausgangsversion (v0.4.2: 159 MB / 7502; davon `.git` ~55 MB, `node_modules` ~58 MB) → Release 1.0.9 88 MB / 6858 Dateien (≈420 eigene, Rest `node_modules`, dazu das
  EEBUS-Binary), Download 24–25 MB.

Funde außerhalb der Pakete:
- NodeSource baut für armhf nicht mehr — `install.sh` kann auf armv7 Node 22 nicht selbst holen.
- `install.sh` wartet nicht auf die dpkg-Sperre (`post-update.sh` schon): ein Installer-Neulauf, während die
  Hintergrund-Provisionierung noch apt nutzt, bricht ab (unter QEMU beobachtet).
- Die Oberfläche bis v1.0.8 räumt beim git-Update `forecast-venv/` per `git stash --include-untracked` weg
  (`.gitignore` kannte es nicht); behoben seit 25.10. auf main.

## Einmalig für die Eigentümerin

1. **Schlüssel anlegen** (nur auf dem Mac, nie in ein Repo):
   ```bash
   install -d -m 0700 ~/.config/dvhub-release
   ssh-keygen -t ed25519 -C dvhub-release-2026 -f ~/.config/dvhub-release/release_ed25519   # mit Passphrase
   chmod 600 ~/.config/dvhub-release/release_ed25519
   ```
   Mit Passphrase fragt `ssh-keygen -Y sign` beim Bau danach (oder einmal `ssh-add` in den Agenten).
2. **Sichern:** privaten Schlüssel samt Passphrase in 1Password (Dokument), zusätzlich offline (verschlüsselter
   USB-Stick). Geht er verloren, gibt es keinen Weg zu neuen Paketen außer einem git-Update mit neuer
   `allowed_signers` — Boxen auf Paketen bekommen dann nichts mehr. Wird er kompromittiert: neuen Schlüssel per
   Rotation einführen (mit dem alten signiertes Paket, dann alten entfernen) und `valid-before` setzen.
3. **Öffentlichen Schlüssel eintragen:** Zeile
   `dvhub-release namespaces="dvhub-release,dvhub-release-index" <Inhalt von release_ed25519.pub>` in
   `release-keys/allowed_signers`, committen. Erst ab diesem Commit nehmen Boxen Pakete an.
4. **Erste Veröffentlichung** (Reihenfolge wichtig, sonst finden umstellungsbereite Boxen kein Paket):
   ```bash
   scripts/release/build-release.sh v1.0.9          # baut arm64, armhf, amd64 und signiert
   scripts/release/publish-release.sh ~/Projects/dvhub-release-out/1.0.9 --dry-run --dest /tmp/pub   # ansehen
   scripts/release/publish-release.sh ~/Projects/dvhub-release-out/1.0.9                               # GitHub
   ```
   Danach den Tag wie gewohnt ausrollen: git-Boxen holen v1.0.9 per git und stellen sich nach ~2 min selbst um.
5. **Bleeding Edge (dev-Pakete) von Hand** — überholt, nur für Node-Stände 1.0.x (seit 23.12.2026 baut der Worker in
   Schritt 6 Rust-Pakete; `scripts/release/build-release.sh` baut weiter nur Node). Früher: bis die CI das übernimmt, nach jedem Stand von `main`, der an
   Paket-Boxen auf Bleeding Edge gehen soll:
   ```bash
   git fetch origin
   scripts/release/build-release.sh origin/main     # Version <package.json>-dev.<Zeit>.<sha8>, Kanal dev
   v=$(ls -t ~/Projects/dvhub-release-out | head -1)
   scripts/release/publish-release.sh ~/Projects/dvhub-release-out/$v --dry-run --dest /tmp/pub-dev   # ansehen
   scripts/release/publish-release.sh ~/Projects/dvhub-release-out/$v                                  # GitHub
   ```
   Das erste Mal legt `publish-release.sh` das Vorab-Release `dev` an und lädt `channels/index-dev.json` (+ `.sig`)
   hoch; erst ab dann können Paket-Boxen auf Bleeding Edge wechseln. Vor dem ersten dev-Paket muss `package.json` auf
   `main` über dem letzten Release stehen (nach 1.0.9: 1.0.10), sonst sortiert das dev-Paket vor dem Release.
   `publish-release.sh` nimmt nur Commits an, die auf `origin/main` liegen. Zurückziehen: `index-dev.json` am
   Vorab-Release `channels` löschen — Boxen auf dev prüfen und installieren dann wieder stable (mit Hinweis).
6. **Lokaler Worker statt Handarbeit (seit 24.11.2026)** — `scripts/release/dev-worker.sh` läuft per launchd
   (`zone.bikini.dvhub-dev-worker`, alle 10 min) in einem eigenen Klon unter
   `~/Library/Application Support/dvhub-dev-worker/` und macht Schritt 5 selbst, mit dem **dev-Schlüssel** (unten):
   origin/main holen → Übergang erledigt? → schon in `index-dev-v2.json` (Signatur gültig) und am Release `dev`/
   `dev-bridge`? → CI grün (`scripts/ci-check.py`)? → Signier-Probe → Rust-Paket
   `1.1.1-dev.<Zeit>.<sha8>` für arm64, armhf und amd64 (`packaging/build-release.sh --channel dev`) →
   `publish-release.sh --sig-scope dev`. Gebaut wird in einem eigenen Bau-Checkout `~/.worktrees/dvhub-dev-bau`
   (`DVHUB_DW_BUILD`; die Bau-VM rs-build bindet nur `~/.worktrees` ein) mit eigenem target-Volume
   `rs-target-dvhub-dev-bau`. Ist die Bau-VM aus, wartet der Worker, ohne einen Fehlversuch zu zählen. CI rot, fehlender Übergang und Fehler meldet er einmal als macOS-Mitteilung;
   Protokoll `~/Library/Logs/dvhub-dev-worker.log`, Bau-Protokolle unter `runs/`. Einrichten:
   `scripts/release/dev-worker.sh --install`; Trockenlauf: `… --dry-run [--sha REF]`; anhalten: Datei
   `state/sign-paused` anlegen; stoppen: `launchctl bootout gui/$(id -u)/zone.bikini.dvhub-dev-worker`.

### dev-Schlüssel und Brücke (24.11.2026)

Der Release-Schlüssel liegt im 1Password-SSH-Agenten, und 1Password fragt bei jeder Signatur aus launchd nach — ein
Worker kann damit nicht unbeaufsichtigt veröffentlichen. Darum signiert er dev mit einem **eigenen dev-Schlüssel**
(`~/.config/dvhub-release/dev_ed25519`, Datei 0600 ohne Passphrase, nur auf dem Mac, nicht in 1Password/GitHub/Repo).

- **Nur dev:** In `release-keys/allowed_signers` steht er nur mit `namespaces="dvhub-release-dev,dvhub-release-index-dev"`.
  Die Box prüft stable ausschließlich mit `dvhub-release`/`dvhub-release-index`; dev zuerst mit den dev-Namensräumen,
  dann mit den alten (die nur der Release-Schlüssel hat) — `dvhub-release.cjs` `packageNamespaces`/`indexNamespaces`.
  ssh-keygen lehnt den dev-Schlüssel für die alten Namensräume ab, auch wenn ein Angreifer sie beim Signieren wählt.
  Dazu prüft die Box weiter `channel` im Paket-Manifest. Ergebnis: kein stable-Paket, kein stable-Index und keine
  eingefrorene `index-dev.json` lässt sich mit dem dev-Schlüssel gültig signieren (`test/release-helper.test.js`).
- **Neuer dev-Index:** neue Boxen lesen dev aus `channels/index-dev-v2.json` (dev-Schlüssel, `dvhub-release-index-dev`).
  `index-stable.json` und alles an stable bleibt unverändert.
- **Zwei-Sprung-Übergang** (Boxen mit älterem Prüfcode lesen nur `index-dev.json` und prüfen nur die alten
  Namensräume): `scripts/release/bridge-release.sh` veröffentlicht EINMAL das Brücken-Paket — den ersten main-Stand mit
  diesem Prüfcode und dem dev-Schlüssel in `allowed_signers` — mit dem Release-Schlüssel im Release `dev-bridge`, setzt
  `index-dev.json` auf genau dieses Paket und nimmt es in `index-dev-v2.json` auf. Danach schreibt nichts mehr
  `index-dev.json` (`publish-release.sh` verweigert dev ohne `--sig-scope dev`, eine zweite Brücke nur mit
  `--force-bridge`; der Worker kennt die Datei nicht). Eine alte Box — egal wie lange sie nicht geprüft hat — findet
  dort nur die Brücke, installiert sie (Signatur wie bisher), übernimmt mit ihr die neue `allowed_signers` und den
  neuen Helfer (`post-update.sh` installiert ihn) und folgt ab dann `index-dev-v2.json`. Kein Zurückstufen: eine Box
  auf einem neueren dev-Stand bekommt die Brücke weder angeboten noch installiert (`actionCheck`/`jobInstall`
  vergleichen die Version im selben Kanal); neuere Stände mit altem Prüfcode als die Brücke gibt es nicht, weil die
  Brücke der erste main-Stand mit dem neuen Code ist. Die Assets in `dev-bridge` nie löschen.
- **Rückweg:** Worker anhalten (`state/sign-paused` oder `launchctl bootout …`). Neue Boxen nehmen in dev weiter auch
  Pakete mit dem Release-Schlüssel an (alte Namensräume); im Notfall ein solches Paket wie die Brücke veröffentlichen
  (`publish-release.sh <build> --bridge --release-key-only --force-bridge`: Paket, `index-dev.json` und
  `index-dev-v2.json` mit dem Release-Schlüssel, v2 im alten Namensraum — geht auch ohne den dev-Schlüssel).
  dev-Schlüssel entziehen: Zeile aus `allowed_signers` entfernen und so ein Paket ausliefern; stable ist nie betroffen.

## Offene Entscheidungen

Siehe Abschnitt „Offen“ im Bericht zum Branch; die wichtigsten: Umgang mit eigener `--repo`-Quelle (Vorschlag oben),
ob Neuinstallationen direkt ein Paket ziehen sollen statt zu klonen, Aufbewahrung des alten Checkouts, Anzahl der
liegenbleibenden dev-Stände.
