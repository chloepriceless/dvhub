# Energy Community License (ECL-1.1)

Copyright (c) 2026 Bikini Bottom Capital GmbH (chloepriceless)

*English version first, German version below. If they differ, the German version applies (section 12).*
*Zuerst Englisch, darunter Deutsch. Bei Abweichungen gilt die deutsche Fassung (Ziffer 12).*

*This is not the "Educational Community License" (SPDX identifiers ECL-1.0 and ECL-2.0) and not a version of it.*
*Dies ist nicht die „Educational Community License“ (SPDX-Kürzel ECL-1.0 und ECL-2.0) und auch keine Fassung davon.*

Permission is granted, free of charge, to any person or organization to use, copy, modify, and distribute this software and its
source code, subject to the terms below. "We" means Bikini Bottom Capital GmbH. "You" means the person or organization using this
permission.

By using, copying, modifying, or distributing the software you accept these terms. They are both obligations you take on and limits
of the permission. Section 7 says when the permission ends. You receive the permission directly from us, even if you got your copy from someone else.

---

## 1. Purpose

This software is intended to enable operators of energy systems (e.g. photovoltaic systems, energy storage systems or similar
installations) to communicate with external interfaces such as direct marketing (DV) interfaces or grid operator requirements.

## 2. Permitted use

Within the limits of sections 3 and 4, the following uses are permitted:

**a) Operation of energy systems.** Operators of energy installations may use this software to operate their systems and generate
revenue from energy production.

**b) Community development.** Individuals and organizations may study the software, modify the source code, create forks, and
redistribute modified versions.

**c) Professional services.** Third parties may offer professional services related to the software, including installation,
configuration, integration, maintenance, administration, consulting, and support. Charging fees for labor and professional services
is explicitly allowed.

## 3. Commercial restrictions

The following is not permitted without our explicit written permission:

**a) Selling the software.** Selling the software itself or derivative versions of it as a commercial product.

**b) Commercial redistribution.** Redistributing the software as part of a commercial product, bundle, or appliance where the software
itself represents a primary component of the product.

**c) Preinstalled hardware.** Selling hardware devices (including but not limited to Raspberry Pi, industrial controllers, gateways, or
similar devices) with this software preinstalled.

**d) Commercial hosting beyond infrastructure costs.** Offering the software as a paid hosted service is only allowed if the prices
charged do not, in total, exceed the underlying infrastructure costs required to operate the service (e.g. VPS hosting costs).

## 4. License check and Pro features

Some features only run with a valid DVhub Pro license ("Pro features"). The "license check" means all parts of the software and of our servers that check
license keys, their validity, their binding to a device, or the licensed plant size, or that keep Pro features switched off without a
valid license.

Without our explicit written permission you may not

* remove, change, disable, or bypass the license check,
* knowingly use Pro features, or make them usable, without a valid license or beyond its limits, or
* publish or pass on versions, patches, license keys, tools, or instructions intended for this.

This applies to everyone, including private and non-commercial use, and to every fork. It does not matter how it is done, for example
through the source code, stored data, the system clock, or a fake license server, or whether you do it yourself, have it done, or use AI
tools. Versions that break this section are not covered by the permission in this license. They may not be used, copied, or shared.

A license is valid as long as it currently entitles you to run Pro features on that installation, including its term, plant size, and
device. This also covers trial licenses, licenses lawfully transferred to you, and the grace periods we built into the software.

You remain free to change everything else. You may also

* port the license check or fix errors in it, as long as it still does what it is meant to do,
* simulate a license in automated tests, as long as neither the tests nor their results are used to run a real installation, and
* add features that you wrote independently, even if they do something similar to a Pro feature, as long as they do not unlock the Pro
  features contained in this software.

## 5. Community contributions and redistribution

Community contributions, forks, and modifications are encouraged. Redistributions must

* include this license,
* retain the original copyright notice, and
* clearly indicate any modifications made.

## 6. Commercial licenses and DVhub Pro

We may grant commercial licenses or additional permissions on request: info@bikinibottom.capital.

If you have a DVhub Pro license, its own contract applies in addition. If that contract and these terms differ, the contract takes
priority for you.

## 7. If you break these terms

Any use that breaks these terms is not permitted.

If you break section 3 or 4, your permission ends automatically. After a first violation it returns as soon as you have fully stopped the
violation and removed what you published in breach of these terms wherever you can. You must do this before you receive our notice or within
30 calendar days after. If you miss this deadline, or break section 3 or 4 again, you need a new written permission from us. We will not
refuse it without a good reason.

If you break any other term, for example by leaving out a notice required by section 5, your permission only ends if you have not fixed this
within 30 calendar days after you receive our notice. It returns once you have fixed it.

People who received the software from you keep their permission as long as they follow these terms themselves. Our rights under
statutory law, including for the time of the violation, are not affected.

## 8. Rights you always keep

These terms do not limit rights that the law gives you and that cannot be excluded by contract. In Germany these are in particular the
rights under sections 69d and 69e of the Copyright Act (Urheberrechtsgesetz) that section 69g protects, for example making a backup copy,
observing and testing the software, and interoperability.

You may also report security flaws (please tell us first) and publish lawful reports, criticism, and research, as long as they are not
instructions intended for bypassing the license check. Describing a weakness or its effects is not such an instruction.

## 9. Parts under other licenses

Third-party components, and parts of the repository that carry their own license, are governed only by that license. Examples are
`crates/eos-genetic` and `crates/eos-ohmrakel` (Apache-2.0), `crates/dvhub-highs` (MIT), and the components listed in
`THIRD-PARTY-LICENSES.md`. These terms do not limit your rights under those licenses.

The contributions by others listed in `THIRD-PARTY-LICENSES.md` under "Contributions under the ECL-1.0" are governed only by the Energy
Community License ECL-1.0. Anyone who passes on the software together with one or more of these contributions must also include
`LICENSE-ECL-1.0.md` and `THIRD-PARTY-LICENSES.md`.

## 10. Warranty and liability

The software is provided free of charge and "as is". We and the contributors give no guarantee that it is free of errors or fit for a
particular purpose.

We and the contributors are liable only for intent and gross negligence. This limit does not apply to injury to life, body, or health, to
defects concealed in bad faith, or to liability under the Product Liability Act (Produkthaftungsgesetz) or other mandatory law.
For DVhub Pro, the liability rules of the Pro contract apply instead.

## 11. Versions

These terms apply to every version of the software that contains them. Versions published under the Energy Community License ECL-1.0, up
to and including version 1.1.0 and the development versions before the change, remain available under that license. Later versions may come with different terms.
That does not change the permission for versions you already have.

## 12. Language and law

These terms exist in German and English. If they differ, the German version applies. German law applies. If you are a consumer, you also
keep the protection of the mandatory rules of the country in which you live. If a clause is invalid, the others remain in force and
statutory law takes its place. Explanations elsewhere, for example in the README or on the website, do not change these terms.

---
---

# Deutsche Fassung

Copyright (c) 2026 Bikini Bottom Capital GmbH (chloepriceless)

Jede Person und jede Organisation darf diese Software und ihren Quelltext kostenlos nutzen, kopieren, ändern und weitergeben, wenn sie
die folgenden Bedingungen einhält. „Wir“ ist die Bikini Bottom Capital GmbH. „Du“ ist die Person oder Organisation, die von dieser
Erlaubnis Gebrauch macht.

Wenn du die Software nutzt, kopierst, änderst oder weitergibst, nimmst du diese Bedingungen an. Sie sind zugleich Pflichten, die du
übernimmst, und Grenzen der Erlaubnis. Wann die Erlaubnis endet, steht in Ziffer 7. Du bekommst die Erlaubnis direkt von uns, auch wenn du deine Kopie von jemand anderem hast.

---

## 1. Zweck

Die Software soll es Betreibern von Energieanlagen (z. B. Photovoltaikanlagen, Speicher oder ähnliche Anlagen) ermöglichen, mit externen
Schnittstellen zu kommunizieren, etwa für die Direktvermarktung (DV) oder für Vorgaben des Netzbetreibers.

## 2. Erlaubte Nutzung

In den Grenzen der Ziffern 3 und 4 ist erlaubt:

**a) Betrieb von Energieanlagen.** Betreiber dürfen ihre Anlagen mit der Software betreiben und mit der Energieerzeugung Geld verdienen.

**b) Weiterentwicklung.** Einzelpersonen und Organisationen dürfen die Software untersuchen, den Quelltext ändern, Forks anlegen und
geänderte Fassungen weitergeben.

**c) Dienstleistungen.** Dritte dürfen Dienstleistungen rund um die Software anbieten, etwa Installation, Einrichtung, Einbindung, Wartung,
Verwaltung, Beratung und Support. Für Arbeit und Dienstleistungen darf ausdrücklich Geld verlangt werden.

## 3. Kommerzielle Einschränkungen

Ohne unsere ausdrückliche schriftliche Erlaubnis ist nicht erlaubt:

**a) Verkauf der Software.** Die Software selbst oder abgeleitete Fassungen als kommerzielles Produkt zu verkaufen.

**b) Kommerzielle Weitergabe.** Die Software als Teil eines kommerziellen Produkts, Pakets oder Geräts weiterzugeben, wenn sie einer
der Hauptbestandteile davon ist.

**c) Vorinstallierte Hardware.** Hardware (z. B. Raspberry Pi, Industriesteuerungen, Gateways oder ähnliche Geräte) zu verkaufen, auf der
diese Software vorinstalliert ist.

**d) Bezahltes Hosting über den reinen Infrastrukturkosten.** Die Software darf als bezahlter gehosteter Dienst nur angeboten werden, wenn
die Preise zusammen die Infrastrukturkosten für den Betrieb (z. B. Kosten eines VPS) nicht übersteigen.

## 4. Lizenzprüfung und Pro-Funktionen

Einige Funktionen laufen nur mit einer gültigen DVhub-Pro-Lizenz („Pro-Funktionen“). „Lizenzprüfung“ sind alle Teile der Software und unserer Server, die
Lizenzschlüssel, deren Gültigkeit, die Bindung an ein Gerät oder die lizenzierte Anlagengröße prüfen oder Pro-Funktionen ohne gültige
Lizenz gesperrt halten.

Ohne unsere ausdrückliche schriftliche Erlaubnis darfst du nicht

* die Lizenzprüfung entfernen, ändern, abschalten oder umgehen,
* Pro-Funktionen ohne gültige Lizenz oder über deren Grenzen hinaus bewusst nutzen oder nutzbar machen oder
* Fassungen, Patches, Lizenzschlüssel, Werkzeuge oder Anleitungen veröffentlichen oder weitergeben, die dazu bestimmt sind.

Das gilt für alle, auch bei privater und nicht kommerzieller Nutzung, und für jeden Fork. Es kommt nicht darauf an, wie es geschieht, zum
Beispiel über den Quelltext, gespeicherte Daten, die Systemuhr oder einen nachgemachten Lizenzserver, und auch nicht darauf, ob du es selbst
tust, machen lässt oder KI-Werkzeuge dafür nutzt. Fassungen, die gegen diese Ziffer verstoßen, sind von der Erlaubnis dieser Lizenz nicht
gedeckt. Sie dürfen nicht genutzt, kopiert oder weitergegeben werden.

Gültig ist eine Lizenz, solange sie dich aktuell berechtigt, Pro-Funktionen auf dieser Installation zu nutzen, also nach Laufzeit,
Anlagengröße und Gerät. Das gilt auch für Testlizenzen, für rechtmäßig auf dich übertragene Lizenzen und während der Kulanzfristen, die wir
in die Software eingebaut haben.

Alles andere darfst du weiterhin ändern. Du darfst außerdem

* die Lizenzprüfung portieren oder Fehler darin beheben, solange sie weiter tut, wofür sie gedacht ist,
* in automatischen Tests eine Lizenz simulieren, solange weder die Tests noch ihre Ergebnisse eine echte Anlage betreiben, und
* eigene Funktionen ergänzen, die du unabhängig geschrieben hast, auch wenn sie einer Pro-Funktion ähneln, solange sie nicht die in dieser
  Software enthaltenen Pro-Funktionen freischalten.

## 5. Beiträge und Weitergabe

Beiträge, Forks und Änderungen sind willkommen. Wer die Software weitergibt, muss

* diese Lizenz beilegen,
* den ursprünglichen Copyright-Hinweis erhalten und
* Änderungen deutlich kennzeichnen.

## 6. Kommerzielle Lizenzen und DVhub Pro

Kommerzielle Lizenzen oder weitere Erlaubnisse können wir auf Anfrage erteilen: info@bikinibottom.capital.

Hast du eine DVhub-Pro-Lizenz, gilt dafür zusätzlich der eigene Vertrag. Weichen er und diese Bedingungen voneinander ab, geht für
dich der Vertrag vor.

## 7. Wenn du gegen diese Bedingungen verstößt

Eine Nutzung, die gegen diese Bedingungen verstößt, ist nicht erlaubt.

Verstößt du gegen Ziffer 3 oder 4, endet deine Erlaubnis automatisch. Nach einem ersten Verstoß lebt sie wieder auf, sobald du ihn vollständig
abgestellt und das entgegen diesen Bedingungen Veröffentlichte überall entfernt hast, wo du es kannst. Das muss geschehen, bevor dich unser
Hinweis erreicht oder innerhalb von 30 Kalendertagen danach. Versäumst du diese Frist oder verstößt du erneut gegen Ziffer 3 oder 4, brauchst
du eine neue schriftliche Erlaubnis von uns. Ohne sachlichen Grund verweigern wir sie nicht.

Verstößt du gegen eine andere Bedingung, fehlt zum Beispiel ein Hinweis nach Ziffer 5, endet deine Erlaubnis nur, wenn du das nicht innerhalb
von 30 Kalendertagen nach Erhalt unseres Hinweises behebst. Sie lebt wieder auf, sobald du es behoben hast.

Wer die Software von dir bekommen hat, behält seine Erlaubnis, solange er diese Bedingungen selbst einhält. Unsere gesetzlichen Ansprüche,
auch für die Zeit des Verstoßes, bleiben unberührt.

## 8. Rechte, die dir immer bleiben

Diese Bedingungen schränken keine Rechte ein, die dir das Gesetz gibt und die ein Vertrag nicht ausschließen kann. In Deutschland sind das
vor allem die Rechte aus den §§ 69d und 69e des Urheberrechtsgesetzes, die § 69g schützt, zum Beispiel die Sicherungskopie, das Beobachten und
Testen der Software und die Zusammenarbeit mit anderen Programmen.

Du darfst auch Sicherheitslücken melden (bitte zuerst uns) und rechtmäßige Berichte, Kritik und Forschung veröffentlichen, solange sie
keine Anleitung sind, die zum Umgehen der Lizenzprüfung bestimmt ist. Eine Schwachstelle oder ihre Folgen zu beschreiben, ist keine solche
Anleitung.

## 9. Teile unter anderen Lizenzen

Für Bausteine Dritter und für Teile des Repositorys mit eigener Lizenz gilt nur deren Lizenz. Beispiele sind `crates/eos-genetic` und
`crates/eos-ohmrakel` (Apache-2.0), `crates/dvhub-highs` (MIT) und die Bausteine in `THIRD-PARTY-LICENSES.md`. Deine Rechte aus diesen
Lizenzen schränken diese Bedingungen nicht ein.

Für die Beiträge anderer, die in `THIRD-PARTY-LICENSES.md` unter „Beiträge unter der ECL-1.0“ stehen, gilt nur die Energy Community License
ECL-1.0. Wer die Software zusammen mit einem oder mehreren dieser Beiträge weitergibt, legt auch `LICENSE-ECL-1.0.md` und
`THIRD-PARTY-LICENSES.md` bei.

## 10. Gewährleistung und Haftung

Die Software wird kostenlos und so bereitgestellt, wie sie ist. Wir und die Beitragenden garantieren nicht, dass sie fehlerfrei oder für
einen bestimmten Zweck geeignet ist.

Wir und die Beitragenden haften nur für Vorsatz und grobe Fahrlässigkeit. Diese Grenze gilt nicht bei Verletzung von Leben, Körper oder
Gesundheit, bei arglistig verschwiegenen Mängeln, nach dem Produkthaftungsgesetz und bei anderer zwingender gesetzlicher Haftung.
Für DVhub Pro gelten stattdessen die Haftungsregeln des Pro-Vertrags.

## 11. Versionen

Diese Bedingungen gelten für jede Version der Software, der sie beiliegen. Versionen, die unter der Energy Community License ECL-1.0
veröffentlicht wurden, also bis einschließlich Version 1.1.0 und die Entwicklungsstände vor der Umstellung, bleiben unter dieser Lizenz verfügbar. Spätere Versionen können
unter anderen Bedingungen erscheinen. An der Erlaubnis für Versionen, die du schon hast, ändert das nichts.

## 12. Sprache und Recht

Diese Bedingungen gibt es auf Deutsch und Englisch. Weichen sie voneinander ab, gilt die deutsche Fassung. Es gilt deutsches Recht. Bist du
Verbraucher, behältst du außerdem den Schutz der zwingenden Vorschriften des Landes, in dem du lebst. Ist eine Klausel unwirksam, bleiben
die übrigen wirksam, und an ihre Stelle tritt das Gesetz. Erläuterungen an anderer Stelle, zum Beispiel in der README oder auf der Website,
ändern diese Bedingungen nicht.
