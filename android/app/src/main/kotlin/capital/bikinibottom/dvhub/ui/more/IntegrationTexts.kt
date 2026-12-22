// IntegrationTexts.kt: was die Seiten „Integrationen“ und „System“ aus den Antworten der Anlage
// machen, ohne Oberfläche. Gelesen werden nur benannte Felder. Fehlt ein Wert, fehlt seine Zeile.
// Vorlage: IntegrationsView.swift und SystemInfoView.swift.

package capital.bikinibottom.dvhub.ui.more

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.double
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.plan.targetName
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import java.time.Instant

enum class Tone { GOOD, INFO, WARN, BAD, OFF, PRO }

data class InfoRow(val label: String, val value: String, val hint: String? = null, val tone: Tone? = null)

/** `id` bestimmt auch das Symbol. */
data class InfoCard(val id: String, val title: String, val state: String, val tone: Tone, val rows: List<InfoRow> = emptyList())

data class SetupRow(val id: String, val title: String, val state: String, val tone: Tone, val detail: String? = null)

private fun JsonElement?.text(): String? = string?.trim()?.takeIf { it.isNotEmpty() }
private fun JsonElement?.on(): Boolean = bool == true
private fun JsonElement?.present(): Boolean = this != null && this !is JsonNull
private fun whole(v: Double) = Format.number(v, 0)
private fun join(vararg parts: String?): String? = parts.filterNotNull().joinToString(" · ").takeIf { it.isNotEmpty() }
private fun yesNo(v: Boolean) = if (v) tr("ja") else tr("nein")
private fun onOff(v: Boolean) = if (v) tr("an") else tr("aus")

/** Zeit als ISO-Text oder Unix-Millisekunden. */
fun instantOf(v: JsonElement?): Instant? =
    v.string?.let(::parseIsoInstant) ?: v.double?.takeIf { it > 1e11 }?.let { Instant.ofEpochMilli(it.toLong()) }

/** Was die App je Anfrage von der Anlage bekam: der Körper nur bei 200, sonst allein der Status. */
class IntegrationAnswers(private val bodies: Map<String, JsonElement> = emptyMap(), private val codes: Map<String, Int> = emptyMap()) {
    operator fun get(key: String): JsonElement? = bodies[key]
    fun code(key: String): Int? = codes[key]
    fun with(key: String, status: Int, body: JsonElement) =
        IntegrationAnswers(if (status == 200) bodies + (key to body) else bodies - key, codes + (key to status))

    companion object {
        val PATHS = listOf(
            "health" to "/api/integrations/health", "dataflow" to "/api/integrations/dataflow", "eos" to "/api/eos/status",
            "vpn" to "/api/vpn/status", "devices" to "/api/devices", "victronDevices" to "/api/victron/devices", "ev" to "/api/ev",
            "feedInCap" to "/api/feed-in-cap/status", "storage" to "/api/storage/status", "setup" to "/api/mobile-link/integrations",
        )
    }
}

fun integrationCards(a: IntegrationAnswers, now: Instant): List<InfoCard> = buildList {
    val at = { v: JsonElement? -> instantOf(v)?.let { Format.dateTime(it, now) } }
    a["health"]?.let { h ->
        for ((key, title) in listOf("victron" to tr("Wechselrichter"), "epex" to tr("Börsenpreise (EPEX)"), "mqtt" to tr("MQTT"))) {
            val s = h[key] as? JsonObject ?: continue
            val (state, tone) = health(s["status"].string, s["statusReason"].string)
            add(
                InfoCard(
                    key, title, state, tone,
                    listOfNotNull(
                        s["latencyMs"].double?.let { InfoRow(tr("Antwortzeit"), tr("%@ ms", whole(it))) },
                        s["errors24h"].double?.let { InfoRow(tr("Fehler in 24 h"), whole(it)) },
                        at(s["lastSampleAt"])?.let { InfoRow(tr("Letzter Wert"), it) },
                        s["firmware"].text()?.let { InfoRow(tr("Firmware"), it) },
                        if (key == "victron") h["featured"]["victronEssMode"].double?.let { InfoRow(tr("ESS-Modus"), whole(it)) } else null,
                    ),
                ),
            )
        }
    }
    val e = a["eos"]
    if (e != null) {
        val (state, tone) = when (e["status"].string) {
            "up" -> tr("läuft") to Tone.GOOD
            "busy" -> tr("rechnet") to Tone.INFO
            "down" -> tr("antwortet nicht") to Tone.BAD
            "disabled" -> tr("aus") to Tone.OFF
            else -> tr("unbekannt") to Tone.OFF
        }
        add(
            InfoCard(
                "eos", tr("EOS-Optimierer"), state, tone,
                listOfNotNull(
                    eosVersion(e)?.let { InfoRow(tr("Version"), it) },
                    at(e["solutionAt"])?.let { InfoRow(tr("Letzter Plan"), it) },
                    at(e["lastOkAt"])?.let { InfoRow(tr("Zuletzt erreichbar"), it) },
                    e["restarts"].double?.takeIf { it > 0 }?.let { InfoRow(tr("Neustarts"), whole(it)) },
                ),
            ),
        )
    } else if (a.code("eos") == 403) {
        add(InfoCard("eos", tr("EOS-Optimierer"), "Pro", Tone.PRO))
    }
    val v = a["vpn"]
    if (v != null) {
        val (state, tone) = when {
            !v["enabled"].on() -> tr("aus") to Tone.OFF
            v["status"].string in listOf("connected", "up") -> tr("verbunden") to Tone.GOOD
            v["status"].string == "connecting" -> tr("verbindet") to Tone.INFO
            v["status"].string == "disconnected" -> tr("getrennt") to Tone.WARN
            v["status"].string == "error" -> tr("Störung") to Tone.BAD
            else -> tr("unbekannt") to Tone.WARN
        }
        add(
            InfoCard(
                "vpn", tr("DV-VPN"), state, tone,
                listOfNotNull(
                    v["uptimeSeconds"].double?.takeIf { it > 0 }?.let { InfoRow(tr("Verbunden seit"), Format.hours(it / 3600)) },
                    v["certDaysRemaining"].double?.let {
                        if (it < 0) InfoRow(tr("Zertifikat"), tr("abgelaufen"), tone = Tone.BAD)
                        else InfoRow(tr("Zertifikat gültig"), tr("noch %@ Tage", whole(it)))
                    },
                    at(v["lastModbusActivity"]["ts"])?.let { InfoRow(tr("Letzte Abfrage des Direktvermarkters"), it) },
                    v["reconnectAttempts"].double?.takeIf { it > 0 }?.let { InfoRow(tr("Neuverbindungen"), whole(it)) },
                    if (v["watchdogOk"].bool == false) InfoRow(tr("Wächter"), tr("meldet Störung"), tone = Tone.WARN) else null,
                ),
            ),
        )
    } else if (a.code("vpn") == 403) {
        add(InfoCard("vpn", tr("DV-VPN"), "Pro", Tone.PRO))
    }
    a["ev"]?.let { ev ->
        val car = ev["vehicle"]
        val (state, tone) = when {
            car["charging"].on() -> tr("lädt") to Tone.GOOD
            car["connected"].on() -> tr("verbunden") to Tone.INFO
            else -> tr("nicht verbunden") to Tone.OFF
        }
        add(
            InfoCard(
                "ev", car["title"].text() ?: tr("E-Auto"), state, tone,
                listOfNotNull(
                    car["socPct"].double?.let { InfoRow(tr("Ladestand"), Format.percent(it)) },
                    car["rangeKm"].double?.let { InfoRow(tr("Reichweite"), tr("%@ km", whole(it))) },
                    car["chargePowerW"].double?.takeIf { it > 0 }?.let { InfoRow(tr("Ladeleistung"), Format.power(it)) },
                    car["plugged"].bool?.let { InfoRow(tr("Angesteckt"), yesNo(it)) },
                    ev["optimizeEv"].bool?.let { InfoRow(tr("Planung"), onOff(it)) },
                ),
            ),
        )
    }
    a["victronDevices"]["devices"].array.orEmpty().forEachIndexed { i, d ->
        val failed = d["error"].present()
        add(
            InfoCard(
                "device.${d["kind"].string.orEmpty()}.$i", d["label"].text() ?: d["name"].text() ?: tr("Gerät"),
                d["statusText"].text() ?: d["stateText"].text() ?: if (failed) tr("Fehler") else tr("erkannt"),
                if (failed) Tone.WARN else Tone.INFO,
                listOfNotNull(
                    d["powerW"].double?.let { InfoRow(tr("Leistung"), Format.power(it)) },
                    d["sessionEnergyKwh"].double?.takeIf { it > 0 }?.let { InfoRow(tr("Ladung"), Format.energy(it)) },
                    d["temperatureC"].double?.let { InfoRow(tr("Temperatur"), "${Format.number(it)} °C") },
                    d["targetTemperatureC"].double?.let { InfoRow(tr("Soll"), "${Format.number(it)} °C") },
                ),
            ),
        )
    }
    a["devices"].array?.takeIf { it.isNotEmpty() }?.let { list ->
        val online = list.count { it["online"].on() }
        add(
            InfoCard(
                "devices", tr("Schaltbare Geräte"), tr("%@ von %@ online", online, list.size), if (online == list.size) Tone.GOOD else Tone.WARN,
                list.take(8).map { InfoRow(it["name"].text() ?: tr("Gerät"), if (it["online"].on()) Format.power(it["powerW"].double) else tr("offline")) },
            ),
        )
    }
    a["feedInCap"]?.takeIf { it["configured"].on() }?.let { f ->
        val exceeding = f["monitor"]["exceeding"].on()
        add(
            InfoCard(
                "cap", tr("Einspeisegrenze"), if (exceeding) tr("überschritten") else tr("eingehalten"), if (exceeding) Tone.BAD else Tone.GOOD,
                listOfNotNull(
                    f["limitW"].double?.let { InfoRow(tr("Grenze"), Format.power(it)) },
                    f["pct"].double?.let { InfoRow(tr("Anteil der Anlagenleistung"), Format.percent(it)) },
                    f["effectiveW"].double?.let { InfoRow(tr("Wirksam"), Format.power(it)) },
                    f["monitor"]["episodes"].double?.takeIf { it > 0 }?.let { InfoRow(tr("Überschreitungen"), whole(it)) },
                ),
            ),
        )
    }
    a["storage"]?.let { s ->
        val level = s["level"].text() ?: tr("unbekannt")
        add(
            InfoCard(
                "storage", tr("Speicherplatz"), level,
                when (level) { "ok" -> Tone.GOOD; "kritisch" -> Tone.BAD; else -> Tone.WARN },
                listOfNotNull(
                    s["freePct"].double?.let { InfoRow(tr("Frei"), Format.percent(it)) },
                    s["freeMb"].double?.let { InfoRow(tr("Freier Platz"), space(it)) },
                    s["dbMb"].double?.let { InfoRow(tr("Messwert-Datenbank"), space(it)) },
                ),
            ),
        )
    }
}

private fun space(mb: Double) = if (mb >= 1024) tr("%@ GB", Format.number(mb / 1024)) else tr("%@ MB", whole(mb))

private fun health(status: String?, reason: String?): Pair<String, Tone> = when {
    status == "ok" -> tr("verbunden") to Tone.GOOD
    status == "warn" && reason == "errors" -> tr("instabil") to Tone.WARN
    status == "warn" -> tr("Werte verzögert") to Tone.WARN
    status == "err" -> tr("keine Werte") to Tone.BAD
    else -> tr("unbekannt") to Tone.OFF
}

/**
 * `dvhubEos` nennt den Stand des DVhub-EOS samt Rust-Kern. Das rohe `version` ist nur die
 * Paketnummer von Upstream, wirkt wie ein alter Stand und ist deshalb der Rückfall.
 */
internal fun eosVersion(e: JsonElement?): String? {
    val d = e["dvhubEos"]
    val build = d["build"].text()
    val core = d["nativeCore"].text()
    return d["label"].text() ?: (if (build != null && core != null) tr("%@ · Rust-Kern %@", build, core) else build) ?: e["version"].text()
}

/** Zeilen aus der Sicht für die App (integrations_view.rs). Dort stehen keine Adressen und Zugangsdaten. */
fun setupRows(c: JsonElement?, now: Instant): List<SetupRow> = buildList {
    fun switched(on: Boolean) = if (on) Tone.GOOD else Tone.OFF
    fun configured(id: String, title: String, on: Boolean, detail: String?) =
        add(SetupRow(id, title, if (on) tr("eingerichtet") else tr("nicht eingerichtet"), switched(on), detail))
    val firmware = { v: JsonElement? -> v["firmware"].text()?.let { tr("Firmware %@", it) } }
    val since = { v: JsonElement? -> instantOf(v)?.let { tr("zuletzt %@", Format.dateTime(it, now)) } }
    val devices = { n: Double? -> n?.takeIf { it > 0 }?.let { if (it == 1.0) tr("1 Gerät") else tr("%@ Geräte", whole(it)) } }

    val mqtt = c["mqtt"]
    val mqttOn = mqtt["enabled"].on()
    val linked = mqtt["connected"].on()
    add(
        SetupRow(
            "mqtt", "MQTT", if (!mqttOn) tr("aus") else if (linked) tr("verbunden") else tr("nicht verbunden"),
            if (!mqttOn) Tone.OFF else if (linked) Tone.GOOD else Tone.WARN,
            if (!mqttOn) null else join(
                if (mqtt["embedded"].on()) tr("Broker auf der Anlage") else tr("eigener Broker"),
                mqtt["topicCount"].double?.let { tr("%@ Themen", whole(it)) },
                if (mqtt["passwordSet"].on()) tr("Passwort gesetzt") else tr("ohne Passwort"),
                if (mqtt["haDiscovery"].on()) tr("Home-Assistant-Erkennung an") else null,
            ),
        ),
    )
    configured("victron", tr("Wechselrichter"), c["victron"]["configured"].on(), join(c["victron"]["modelId"].text(), firmware(c["victron"])))
    configured("mid", tr("Netzzähler"), c["mid"]["configured"].on(), firmware(c["mid"]))
    val eos = c["dveos"]
    add(
        when {
            eos["active"].on() -> SetupRow("dveos", tr("EOS-Optimierer"), tr("plant"), Tone.GOOD)
            eos["enabled"].on() -> SetupRow("dveos", tr("EOS-Optimierer"), tr("an, plant nicht"), Tone.WARN)
            else -> SetupRow("dveos", tr("EOS-Optimierer"), tr("aus"), Tone.OFF)
        },
    )
    val evcc = c["evcc"]
    val charger = evcc["charger"] as? JsonObject
    if (evcc["configured"].on() || charger != null) {
        val reachable = (if (charger != null) charger["reachable"] else evcc["reachable"]).on()
        add(
            SetupRow(
                "evcc", tr("Wallbox"), if (reachable) tr("erreichbar") else tr("nicht erreichbar"), if (reachable) Tone.GOOD else Tone.WARN,
                join(
                    evcc["wallboxType"].text(),
                    evcc["loadpointCount"].double?.takeIf { it > 0 }?.let { if (it == 1.0) tr("1 Ladepunkt") else tr("%@ Ladepunkte", whole(it)) },
                    charger["mode"].text()?.let { tr("Modus %@", it) },
                    if (evcc["hasError"].on() || charger["hasError"].on()) tr("meldet einen Fehler") else null,
                ),
            ),
        )
    }
    val tesla = c["tesla"]
    if (tesla["enabled"].on()) {
        val state = tesla["hasState"].on()
        add(
            SetupRow(
                "tesla", tesla["name"].text() ?: "TeslaMate", if (state) tr("liefert Werte") else tr("noch keine Werte"),
                if (state) Tone.GOOD else Tone.WARN, since(tesla["lastUpdate"]),
            ),
        )
    }
    val vrm = c["vrm"]
    val vrmOn = vrm["enabled"].on()
    add(
        SetupRow(
            "vrm", tr("VRM-Import"), onOff(vrmOn), switched(vrmOn),
            if (!vrmOn) null else if (vrm["tokenSet"].on() && vrm["portalIdSet"].on()) tr("Zugang hinterlegt") else tr("Zugang unvollständig"),
        ),
    )
    for ((key, name) in listOf("solcast" to "Solcast", "pvnode" to "pvnode")) {
        val p = c["forecastProviders"][key]
        if (!p["enabled"].on() && !p["apiKeySet"].on()) continue
        add(
            SetupRow(
                key, tr("PV-Prognose %@", name), onOff(p["enabled"].on()), switched(p["enabled"].on()),
                join(
                    if (p["apiKeySet"].on()) tr("Schlüssel hinterlegt") else tr("Schlüssel fehlt"),
                    if (p["nowcastEnabled"].on()) "Nowcast" else null,
                ),
            ),
        )
    }
    val news = c["notifications"]
    add(
        SetupRow(
            "notifications", tr("Benachrichtigungen"), onOff(news["enabled"].on()), switched(news["enabled"].on()),
            news["providers"].array.orEmpty().filter { it["enabled"].on() }.mapNotNull { it["name"].text() }.joinToString(", ").takeIf { it.isNotEmpty() },
        ),
    )
    val p14a = c["p14a"]
    if (p14a["available"].on()) {
        val active = p14a["active"].on()
        add(
            SetupRow(
                "p14a", tr("§ 14a"), if (active) tr("begrenzt gerade") else tr("bereit"), if (active) Tone.WARN else Tone.GOOD,
                join(devices(p14a["devices"].double), p14a["limitW"].double?.let { tr("Grenze %@", Format.power(it)) }),
            ),
        )
    }
    val eebus = c["eebus"]
    if (eebus["enabled"].on()) {
        add(
            SetupRow(
                "eebus", "EEBUS", eebus["statusLabel"].text() ?: tr("an"), if (eebus["status"].string == "running") Tone.GOOD else Tone.WARN,
                join(
                    if (!eebus["gridPeer"].on()) null
                    else if (eebus["gridConnected"].on()) tr("Netzbetreiber verbunden") else tr("Netzbetreiber nicht verbunden"),
                    devices(eebus["devices"].double),
                ),
            ),
        )
    }
    for ((key, name) in listOf("loxone" to "Loxone", "luox" to "LUOX")) if (c[key]["configured"].on()) configured(key, name, true, null)
    val planned = c["schedulable"]
    planned["total"].double?.takeIf { it > 0 }?.let {
        add(
            SetupRow(
                "schedulable", tr("Planbare Verbraucher"), whole(it), Tone.INFO, if (planned["eosActive"].on()) tr("EOS plant sie ein") else null,
            ),
        )
    }
    val pv = c["pvStrings"]
    if (pv["enabled"].on()) {
        val failed = pv["hasError"].on()
        add(
            SetupRow(
                "pvStrings", tr("PV-Strings"), if (failed) tr("Fehler") else tr("an"), if (failed) Tone.WARN else Tone.GOOD,
                join(
                    pv["sourceCount"].double?.let { if (it == 1.0) tr("1 Quelle") else tr("%@ Quellen", whole(it)) }, since(pv["lastSyncAt"]),
                ),
            ),
        )
    }
}

/** Wert im Datenfluss mit seiner Einheit. Beim Netz und beim Akku sagt das Vorzeichen die Richtung. */
fun flowValue(v: Double?, unit: String?): String = when {
    v == null -> Format.NONE
    unit == "W" -> Format.signedPower(v)
    unit == "%" -> Format.percent(v)
    else -> listOfNotNull(whole(v), unit?.takeIf { it.isNotEmpty() }).joinToString(" ")
}

/** „Zuletzt geschrieben“: höchstens sechs. */
fun lastWrites(dataflow: JsonElement?, now: Instant): List<InfoRow> = dataflow["out"]["lastWrites"].array.orEmpty().take(6).map { w ->
    InfoRow(targetName(w["key"].string), w["value"].double?.let(::whole) ?: Format.NONE, instantOf(w["at"])?.let { Format.dateTime(it, now) })
}

// ── System ──────────────────────────────────────────────────────────────────

fun operationRows(raw: JsonElement?, now: Instant): List<InfoRow> {
    val db = raw["telemetry"]
    return listOfNotNull(
        raw["timeZone"].text()?.let { InfoRow(tr("Zeitzone"), it) },
        raw["runtime"]["ready"].bool?.let { InfoRow(tr("Regelung"), if (it) tr("bereit") else tr("startet"), tone = if (it) Tone.GOOD else Tone.WARN) },
        db["enabled"].bool?.let { on ->
            val (text, tone) = when {
                !on -> tr("aus") to Tone.OFF
                db["ok"].bool == false -> tr("Störung") to Tone.BAD
                else -> tr("läuft") to Tone.GOOD
            }
            InfoRow(tr("Messwert-Datenbank"), text, instantOf(db["lastWriteAt"])?.let { tr("Letzter Eintrag %@", Format.dateTime(it, now)) }, tone)
        },
        raw["emergencyStop"]["active"].bool?.let { InfoRow(tr("Not-Halt"), if (it) tr("aktiv") else tr("aus"), tone = if (it) Tone.BAD else null) },
    )
}

/** Strompreise; null, wenn die Anlage keine nennt. */
fun pricingRows(raw: JsonElement?): List<InfoRow>? {
    val p = raw["userEnergyPricing"] as? JsonObject ?: return null
    val mode = p["mode"].string
    fun ct(label: String, v: JsonElement?, hint: String? = null) = v.double?.let { InfoRow(label, Format.ct(it), hint) }
    val tariff = when {
        p["configured"].bool != true -> tr("nicht eingerichtet")
        mode == "fixed" -> tr("Festpreis")
        mode == "dynamic" -> tr("dynamisch (Börse + Aufschläge)")
        mode == "provider" -> tr("Preis vom Anbieter")
        else -> Format.NONE
    }
    val parts = p["dynamicComponents"].takeIf { mode == "dynamic" }
    val windows = p["module3Windows"].array.orEmpty()
    return listOfNotNull(
        InfoRow(tr("Bezugstarif"), tariff),
        if (mode == "fixed") ct(tr("Festpreis brutto"), p["fixedGrossImportCtKwh"]) else null,
        ct(tr("Aufschlag des Anbieters"), parts["energyMarkupCtKwh"]),
        ct(tr("Netzentgelte"), parts["gridChargesCtKwh"]),
        ct(tr("Umlagen und Abgaben"), parts["leviesAndFeesCtKwh"]),
        parts["vatPct"].double?.let { InfoRow(tr("Mehrwertsteuer"), Format.percent(it)) },
        ct(tr("Bezugspreis jetzt"), p["current"]["importPriceCtKwh"]),
        ct(tr("Einspeisepreis jetzt"), p["current"]["exportPriceCtKwh"]),
        ct(tr("Gestehungskosten Solar"), p["costs"]["pvCtKwh"]),
        ct(tr("Kosten Akku-Strom"), p["costs"]["batteryEffectiveCtKwh"], tr("mit Verlusten")),
        if (p["usesParagraph14aModule3"].on()) {
            InfoRow(tr("§ 14a Modul 3"), if (windows.size == 1) tr("1 Zeitfenster") else tr("%@ Zeitfenster", windows.size))
        } else {
            null
        },
    ) + windows.mapNotNull { w ->
        val from = w["start"].string ?: return@mapNotNull null
        val to = w["end"].string ?: return@mapNotNull null
        InfoRow(w["label"].text() ?: tr("Zeitfenster"), "$from–$to · ${Format.ct(w["priceCtKwh"].double)}")
    }
}

/** Börsenpreise; null, wenn die Anlage keine nennt. */
fun exchangeRows(raw: JsonElement?, now: Instant): List<InfoRow>? {
    val e = raw["epex"] as? JsonObject ?: return null
    val s = e["summary"]
    // Die Anlage meldet €/MWh, gezeigt werden ct/kWh.
    fun range(label: String, low: String, high: String): InfoRow? {
        val lo = s[low].double ?: return null
        val hi = s[high].double ?: return null
        return InfoRow(label, tr("%@ bis %@", Format.number(lo / 10), Format.ct(hi / 10)))
    }
    val ok = e["ok"].on()
    return listOfNotNull(
        e["bzn"].text()?.let { InfoRow(tr("Gebotszone"), it) },
        InfoRow(tr("Zustand"), if (ok) tr("aktuell") else tr("Störung"), tone = if (ok) Tone.GOOD else Tone.WARN),
        instantOf(e["updatedAt"])?.let { InfoRow(tr("Zuletzt geholt"), Format.dateTime(it, now)) },
        range(tr("Heute"), "todayMin", "todayMax"),
        range(tr("Morgen"), "tomorrowMin", "tomorrowMax"),
        if (s["hasFutureNegative"].on()) InfoRow(tr("Negative Preise"), tr("stehen bevor"), tone = Tone.BAD) else null,
    )
}

/** Steuerung; null, wenn die Anlage keinen Zeitplan nennt. */
fun controlRows(raw: JsonElement?, minSocPct: Double?): List<InfoRow>? {
    val s = raw["schedule"] as? JsonObject ?: return null
    val auto = s["smallMarketAutomation"]
    return listOfNotNull(
        s["config"]["defaultGridSetpointW"].double?.let { InfoRow(tr("Standard-Sollwert am Netzpunkt"), Format.signedPower(it)) },
        s["config"]["defaultChargeCurrentA"].double?.let { InfoRow(tr("Standard-Ladestrom"), "${whole(it)} A") },
        s["rules"].array?.let { rules -> InfoRow(tr("Regeln im Zeitplan"), tr("%@ aktiv von %@", rules.count { it["enabled"].bool != false }, rules.size)) },
        auto["lastRunDate"].text()?.let { day ->
            InfoRow(
                tr("Börsenautomatik zuletzt"), dayText(day),
                auto["generatedRuleCount"].double?.let { if (it == 1.0) tr("1 Regel erzeugt") else tr("%@ Regeln erzeugt", whole(it)) },
            )
        },
        minSocPct?.let { InfoRow(tr("Min-SoC"), Format.percent(it)) },
    )
}

/** „2026-12-22“ → „22.12.2026“. */
private fun dayText(key: String): String =
    Regex("""(\d{4})-(\d{2})-(\d{2})""").matchEntire(key)?.destructured?.let { (y, m, d) -> "$d.$m.$y" } ?: key
