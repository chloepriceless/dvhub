# Zugang und API-Token

Die Einstellungen dieser Seite stehen in den Einstellungen unter **System**.

Zurück zur [Übersicht](README.md).

<a id="apiToken"></a>
## API-Token

- **Feld:** System → **Zugang**
- **Konfig-Pfad:** `apiToken`

Das Token ist der Zugangsschlüssel deiner DVhub-Box. Du brauchst es für Skripte und Integrationen, für Zugriffe von
außerhalb des Heimnetzes, für heikle Aktionen (Sicherung mit Zugangsdaten, Datenbank holen oder einspielen) und, je nach
Zugriffsschutz, auch im Heimnetz. Die Handy-App wird eigens gekoppelt und bleibt von einem neuen Token unberührt.

**Token neu erzeugen:** DVhub zeigt das neue Token an. Kopiere es in deinen Passwort-Manager. Der Browser, in dem du es
erzeugst, bleibt angemeldet. Alle anderen Browser, Skripte und Integrationen brauchen das neue Token.

**Eigenes Token eintragen:** mindestens 32 Zeichen, keine Leerzeichen und keine Umlaute. Eine Box, die noch gar kein
Token hat, muss ihr erstes selbst erzeugen (**Token neu erzeugen**).

**Token zurückziehen** (oder das Feld leeren) geht nur beim Zugriffsschutz **Offen**.

<a id="security.lanTrust"></a>
## Zugriffsschutz im Heimnetz

- **Konfig-Pfad:** `security.lanTrust`
- **Werte:**
  - **Offen** (`open`): Geräte im Heimnetz brauchen kein Token, außer für heikle Aktionen.
  - **Eingeschränkt** (`restricted`): Im Heimnetz sind nur Übersicht, Historie und Prognose ohne Token lesbar.
  - **Strikt** (`strict`): Jeder Zugriff braucht das Token, außer auf der Box selbst.
- **Vorgabe:** Offen

Umstellen kannst du nur, wenn es ein Token gibt, und nur mit diesem Token. Fragt DVhub danach, gib es ein; der Browser
merkt es sich.

<a id="ausgesperrt"></a>
## Ausgesperrt?

Auf der Box selbst (Konsole oder SSH) hilft der Befehl `dvhub token`:

| Befehl | Wirkung |
|---|---|
| `dvhub token` | zeigt das Token. Gib es in der Oberfläche ein. |
| `dvhub token new` | erzeugt ein neues Token und zeigt es. |
| `dvhub token open` | stellt den Zugriffsschutz auf **Offen** und hebt Eingrenzungen des Heimnetzes (`lanCidrs`, `trustedClientIps`) auf; die alten Werte werden angezeigt. |

Nach `new` und `open` muss DVhub neu gestartet werden. Gib das Token niemandem weiter.

- **Installiert mit install.sh:**
  `sudo /opt/dvhub/current/bin/dvhub token`, Neustart mit `sudo systemctl restart dvhub`
- **Debian-Paket:**
  `sudo dvhub token`, Neustart mit `sudo systemctl restart dvhub`
- **Docker Compose:** im Installationsordner
  `docker compose exec dvhub dvhub token`, Neustart mit `docker compose restart dvhub`
- **EnergyLink:** Die Befehle laufen im DVhub-Container, z. B. `docker exec <container> dvhub token`, danach den
  Container neu starten. Dafür brauchst du eine Konsole auf dem Gerät. Hast du keine, wende dich an den Support.

Ohne den Befehl geht es auch von Hand: Das Token steht unter `apiToken` in der `config.json`
(`/etc/dvhub/config.json`, Debian-Paket `/var/lib/dvhub/config/config.json`, Kombi-Container und EnergyLink
`/data/config/config.json`).
