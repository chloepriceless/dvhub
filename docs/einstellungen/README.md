# DVhub-Anleitung: alle Einstellungen

Diese Anleitung erklärt die Einstellungen von DVhub 1.1. Zu jeder Einstellung steht hier, was sie bewirkt, welche
Vorgabe gilt, ein Beispiel aus der Praxis und wann man sie besser nicht anfasst.

Die Seiten liegen als Markdown im DVhub-Repository unter `docs/einstellungen/`. Die Website
[dvhub.de/anleitung](https://dvhub.de/anleitung/) zeigt immer genau diesen Stand.

## Bereiche

- [Akku und Reserve](akku.md)
- [Tarife und Strompreise](tarife.md)
- [PV-Prognose](prognose.md)
- [Zugang und API-Token](zugang.md)

Weitere Bereiche folgen: Netz und Netzbetreiber, EOS und Planer, Geräte.

## So liest du die Seiten

- **Feld** ist der Name, der in der Oberfläche steht.
- **Konfig-Pfad** ist der Schlüssel in der Konfiguration, z. B. `optimizer.eosReserveSocPct`. Du brauchst ihn nur, wenn
  du die Konfiguration über die Schnittstelle (`/api/config`) setzt oder in einer Sicherung suchst.
- **Vorgabe** gilt, solange du nichts einträgst.
- Jede Einstellung hat eine eigene Sprungmarke. Ein Link auf `akku.md#optimizer.eosReserveSocPct` führt direkt zur
  Erklärung.

## Fehler gefunden?

Stimmt eine Erklärung nicht mit dem überein, was DVhub tut, ist das ein Fehler in der Anleitung oder in DVhub. Bitte
melde ihn als [Issue auf GitHub](https://github.com/chloepriceless/dvhub/issues).
