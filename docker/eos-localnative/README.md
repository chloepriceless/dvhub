# DVhub-EOS im local-native-Modus (nur 1.0.x)

**Seit DVhub 1.1 gibt es keinen EOS-Container mehr**: Der Planer rechnet in DVhub. Dieses Rezept und
[`../compose.eos-localnative.yml`](../compose.eos-localnative.yml) gehören zur `compose.yml` von 1.0.x.

## Umstieg auf 1.1

Wer die Überlagerung über `COMPOSE_FILE` in `.env` oder in der Umgebung einbindet, streicht den Eintrag
`compose.eos-localnative.yml` vor dem Update; der Installer bricht sonst ab und nennt die Stelle. Wer sie mit `-f`
auf der Befehlszeile angibt, lässt sie ab 1.1 weg. Einzelheiten: [`../README.md`](../README.md), Abschnitt „Umstieg von
1.0.x“.

## Für den Rückweg auf 1.0.x

Das Image `bikinibottomcapital/dvhub-eos-localnative:0.2.0-dev2611211058` bleibt der Stand aus `eos-version.env`.
Bedienung und Bauanleitung stehen in der
[Fassung des Tags v1.0.12](https://github.com/chloepriceless/dvhub/blob/v1.0.12/docker/eos-localnative/README.md).
