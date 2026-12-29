// AppLogic.kt: verständliche Fehlertexte, Status tolerant lesen, Briefkasten-Zustand,
// Abstand beim Wiederverbinden, Tag eines gespeicherten Stands, Falz. Wie AppLogic.swift.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.CancellationException
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.time.DateTimeException
import java.time.Instant
import java.time.OffsetDateTime
import java.time.ZoneId
import kotlin.math.abs
import kotlin.math.floor
import kotlin.math.min

// ── Fehlertexte ─────────────────────────────────────────────────────────────

/**
 * Text für die Oberfläche. Gründe vom Relay oder von der Box werden nur übersetzt, wenn sie
 * bekannt sind. Fremder Text wird nie angezeigt.
 */
fun userMessage(error: Throwable): String = when (error) {
    is LinkException.Closed -> closedMessage(error.code, error.reason)
    is LinkException.Timeout -> tr("Keine Antwort (Zeitüberschreitung).")
    is LinkException.BoxOffline -> tr("Die Anlage ist gerade nicht verbunden.")
    is LinkException.ProtocolError, is LinkException.Handshake ->
        tr("Unerwartete Antwort der Gegenstelle.")
    is LinkException -> error.message
    is CancellationException -> tr("Abgebrochen.")
    else -> tr("Unbekannter Fehler.")
}

private fun closedMessage(code: Int, reason: String): String = when (reason) {
    "device_not_allowed" -> tr("Dieses Gerät wurde in DVhub entkoppelt. Bitte neu koppeln.")
    "box_not_allowed" -> tr("Unter der gespeicherten Adresse antwortet eine andere Anlage.")
    "mobile_link_disabled" -> tr("Die Handy-App ist in DVhub ausgeschaltet. Einschalten unter Einstellungen → Freigaben → „Handy-App“.")
    "pairing_not_open" ->
        tr("Dieser QR-Code ist schon verbraucht oder abgelaufen. Bitte in DVhub einen neuen erzeugen.")
    "auth_failed", "auth_timeout" -> tr("Anmeldung abgelehnt. Bitte neu koppeln.")
    "rate_limited", "too_many_devices", "relay_full" -> tr("Das Relay ist gerade ausgelastet. Gleich erneut.")
    "replaced", "shutdown", "box_offline" -> tr("Die Anlage ist gerade nicht verbunden.")
    else -> when (code) {
        4002 -> tr("Anmeldung abgelehnt. Bitte neu koppeln.")
        4003 -> tr("Zugriff nicht erlaubt (Code 4003).")
        4008 -> tr("Das Relay hat die Verbindung begrenzt. Gleich erneut.")
        4011 -> tr("Das Relay startet neu.")
        else -> tr("Verbindung getrennt (Code %@).", code)
    }
}

// ── Tolerant lesen ──────────────────────────────────────────────────────────

/** Ein Feld mit unerwartetem Typ wird null, nie 0. */
internal object Loose {
    fun num(v: JsonElement?): Double? = v.double
        ?: v.string?.trim()?.replace(',', '.')?.takeIf { decimal.matches(it) }?.toDoubleOrNull()?.takeIf { it.isFinite() }

    fun int(v: JsonElement?): Int? = num(v)?.takeIf { it == floor(it) && abs(it) < 1e9 }?.toInt()

    fun bool(v: JsonElement?): Boolean? = v.bool ?: when (v.double) {
        1.0 -> true
        0.0 -> false
        else -> when (v.string?.lowercase()) {
            "true", "1" -> true
            "false", "0" -> false
            else -> null
        }
    }

    private val decimal = Regex("""[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?""")
}

fun parseIsoInstant(s: String?): Instant? = s?.let {
    try {
        OffsetDateTime.parse(it).toInstant()
    } catch (_: DateTimeException) {
        null
    }
}

// ── Kompakt-Status ──────────────────────────────────────────────────────────

/** Kompakt-Status (live und im Briefkasten). Vorzeichen wie in DVhub: Akku + = Laden. */
data class LiveStatus(
    val ts: String? = null,
    val soc: Double? = null,
    val batteryPowerW: Double? = null,
    val pvTotalW: Double? = null,
    val gridSetpointW: Double? = null,
    val gridImportW: Double? = null,
    val gridExportW: Double? = null,
    val loadW: Double? = null,
    val minSocPct: Double? = null,
    val alarmsActive: Int? = null,
    val alarmsSeverity: Int? = null,
    val alarmsStale: Boolean? = null,
    val emergencyStop: Boolean? = null,
    val telemetryFrozen: Boolean? = null,
    val todayNetEur: Double? = null,
    val todayRevenueEur: Double? = null,
    val todayCostEur: Double? = null,
    val version: String? = null,
    val controls: Controls? = null,
    /** Not-Halt: Geräte, die DVhub noch nicht zurückgesetzt hat. null: Die Box meldet nichts Offenes. */
    val haltRelease: HaltRelease? = null,
) {
    data class Controls(
        val dv: Dv? = null,
        val negativePrice: NegativePrice? = null,
        val feedInLimit: FeedInLimit? = null,
        val p14a: P14a? = null,
    )

    data class Dv(val curtailed: Boolean?, val limitPct: Double?)
    data class NegativePrice(val protection: Boolean?, val active: Boolean?)
    data class FeedInLimit(val limitW: Double?, val blocked: Boolean?)
    data class P14a(val active: Boolean?, val limitW: Double?)

    companion object {
        fun from(v: JsonElement?): LiveStatus? {
            if (v !is JsonObject) return null
            return LiveStatus(
                ts = v["ts"].string,
                soc = Loose.num(v["soc"]),
                batteryPowerW = Loose.num(v["batteryPowerW"]),
                pvTotalW = Loose.num(v["pvTotalW"]),
                gridSetpointW = Loose.num(v["gridSetpointW"]),
                gridImportW = Loose.num(v["gridImportW"]),
                gridExportW = Loose.num(v["gridExportW"]),
                loadW = Loose.num(v["loadW"]),
                minSocPct = Loose.num(v["minSocPct"]),
                alarmsActive = Loose.int(v["alarmsActive"]),
                alarmsSeverity = Loose.int(v["alarmsSeverity"]),
                alarmsStale = Loose.bool(v["alarmsStale"]),
                emergencyStop = Loose.bool(v["emergencyStop"]),
                telemetryFrozen = Loose.bool(v["telemetryFrozen"]),
                todayNetEur = Loose.num(v["todayNetEur"]),
                todayRevenueEur = Loose.num(v["todayRevenueEur"]),
                todayCostEur = Loose.num(v["todayCostEur"]),
                version = v["version"].string,
                controls = (v["controls"] as? JsonObject)?.let(::controls),
                haltRelease = HaltRelease.from(v["emergencyStopRelease"]),
            )
        }

        private fun controls(c: JsonObject) = Controls(
            dv = (c["dv"] as? JsonObject)?.let { Dv(Loose.bool(it["curtailed"]), Loose.num(it["limitPct"])) },
            negativePrice = (c["negativePrice"] as? JsonObject)
                ?.let { NegativePrice(Loose.bool(it["protection"]), Loose.bool(it["active"])) },
            feedInLimit = (c["feedInLimit"] as? JsonObject)
                ?.let { FeedInLimit(Loose.num(it["limitW"]), Loose.bool(it["blocked"])) },
            p14a = (c["p14a"] as? JsonObject)?.let { P14a(Loose.bool(it["active"]), Loose.num(it["limitW"])) },
        )
    }
}

// ── Briefkasten ─────────────────────────────────────────────────────────────

data class MailboxEvent(
    val id: String,
    val at: Instant,
    val kind: String,
    val alarmsActive: Int,
    val alarmsSeverity: Int,
    val emergencyStop: Boolean,
) {
    val text: String get() = text(alarmsActive, emergencyStop)

    companion object {
        fun text(alarms: Int, emergencyStop: Boolean): String {
            val parts = buildList {
                if (emergencyStop) add(tr("Not-Halt aktiv"))
                if (alarms == 1) add(tr("1 Alarm aktiv")) else if (alarms > 1) add(tr("%@ Alarme aktiv", alarms))
            }
            return if (parts.isEmpty()) tr("Alles wieder normal") else parts.joinToString(" · ")
        }
    }
}

/**
 * Was die App aus dem Briefkasten übernommen hat. Wird gespeichert, bevor quittiert wird; so
 * geht kein Ereignis verloren. Frische zählt nur nach dem verschlüsselten `ts`: Das Relay kann
 * alte, gültige Einträge erneut ausliefern.
 */
data class MailboxState(
    val latest: JsonElement? = null,
    val latestAt: Instant? = null,
    val events: List<MailboxEvent> = emptyList(),
    val newestEventAt: Instant? = null,
) {
    class Merge(val state: MailboxState, val ack: List<String>)

    /**
     * Übernimmt neue Einträge. `ack` sind die IDs, die quittiert werden dürfen (übernommene und
     * veraltete Ereignisse; den letzten Stand nie).
     */
    fun merge(items: List<MailboxItem>): Merge {
        var status = latest
        var statusAt = latestAt
        val added = ArrayList<MailboxEvent>()
        val ack = ArrayList<String>()
        for (item in items) {
            val m = item.message
            val at = parseIsoInstant(m["ts"].string)
            if (item.slot == "latest") {
                val s = m["status"]
                val seen = statusAt
                if (at != null && s is JsonObject && (seen == null || at > seen)) {
                    status = s
                    statusAt = at
                }
                continue
            }
            ack += item.id
            if (at == null || m["t"].string != "event") continue
            if (newestEventAt != null && at <= newestEventAt) continue
            added += MailboxEvent(
                id = "${at.toEpochMilli()}-${item.id}",
                at = at,
                kind = m["kind"].string ?: "event",
                alarmsActive = Loose.int(m["alarmsActive"]) ?: 0,
                alarmsSeverity = Loose.int(m["alarmsSeverity"]) ?: 0,
                emergencyStop = Loose.bool(m["emergencyStop"]) ?: false,
            )
        }
        val all = (events + added).sortedByDescending { it.at }.take(MAX_EVENTS)
        val newest = listOfNotNull(newestEventAt, all.firstOrNull()?.at).maxOrNull()
        return Merge(MailboxState(status, statusAt, all, newest), ack)
    }

    fun toJson(): JsonObject = jsonOf(
        "latest" to latest,
        "latestAt" to latestAt?.toString(),
        "newestEventAt" to newestEventAt?.toString(),
        "events" to events.map {
            jsonOf(
                "id" to it.id, "at" to it.at.toString(), "kind" to it.kind, "alarmsActive" to it.alarmsActive,
                "alarmsSeverity" to it.alarmsSeverity, "emergencyStop" to it.emergencyStop,
            )
        },
    )

    companion object {
        const val MAX_EVENTS = 50

        fun fromJson(v: JsonElement?) = MailboxState(
            latest = v["latest"] as? JsonObject,
            latestAt = parseIsoInstant(v["latestAt"].string),
            newestEventAt = parseIsoInstant(v["newestEventAt"].string),
            events = v["events"].array.orEmpty().mapNotNull { e ->
                MailboxEvent(
                    id = e["id"].string ?: return@mapNotNull null,
                    at = parseIsoInstant(e["at"].string) ?: return@mapNotNull null,
                    kind = e["kind"].string ?: "event",
                    alarmsActive = Loose.int(e["alarmsActive"]) ?: 0,
                    alarmsSeverity = Loose.int(e["alarmsSeverity"]) ?: 0,
                    emergencyStop = Loose.bool(e["emergencyStop"]) ?: false,
                )
            },
        )
    }
}

// ── Wiederverbinden ─────────────────────────────────────────────────────────

/**
 * Sekunden bis zum nächsten Verbindungsversuch (1, 2, 4 … 30). Eine Verbindung, die nach
 * weniger als zehn Sekunden wieder endet, zählt wie ein Fehlschlag. Gilt nur fürs Verbinden:
 * Anfragen werden nie von selbst wiederholt.
 */
class ReconnectBackoff {
    private var current = 0L

    fun afterFailure(): Long {
        current = if (current == 0L) 1 else min(current * 2, MAX_SECONDS)
        return current
    }

    fun afterConnection(lastedSeconds: Double): Long {
        if (lastedSeconds >= STABLE_AFTER) current = 0
        return afterFailure()
    }

    private companion object {
        const val MAX_SECONDS = 30L
        const val STABLE_AFTER = 10.0
    }
}

// ── Tag eines gespeicherten Stands (Widgets) ────────────────────────────────

enum class SnapshotDay {
    TODAY, YESTERDAY, OLDER;

    /** Wort vor den Tagessummen: „Heute verdient“, „Gestern verdient“ … */
    val word: String
        get() = when (this) {
            TODAY -> tr("Heute")
            YESTERDAY -> tr("Gestern")
            OLDER -> tr("Zuletzt")
        }

    companion object {
        /** Maßgeblich ist der Zeitpunkt des Eintrags (`now`), nie die Uhr beim Zeichnen. */
        fun of(at: Instant, now: Instant, zone: ZoneId = ZoneId.systemDefault()): SnapshotDay {
            val day = at.atZone(zone).toLocalDate()
            val today = now.atZone(zone).toLocalDate()
            return when (day) {
                today -> TODAY
                today.minusDays(1) -> YESTERDAY
                else -> OLDER
            }
        }
    }
}

// ── Falz ────────────────────────────────────────────────────────────────────

/**
 * Senkrechter Falz: rückt den Inhalt so ein, dass seine Mitte auf dem Falz liegt. Bei zwei
 * Spalten liegt dann der Spaltenabstand dort und keine Karte darüber. Maße in dp.
 */
object FoldRule {
    private const val MIN_SIDE = 240.0

    /** Zusätzlicher Rand links und rechts, (0, 0) ohne Einzug. */
    fun insets(width: Double, foldLeft: Double, foldRight: Double, minContent: Double = 0.0): Pair<Double, Double> {
        val none = 0.0 to 0.0
        if (width <= 0 || !foldLeft.isFinite() || !foldRight.isFinite() || foldLeft > foldRight) return none
        val right = width - foldRight
        if (foldLeft < MIN_SIDE || right < MIN_SIDE) return none
        val half = min(foldLeft, right)
        if (half * 2 + (foldRight - foldLeft) < minContent) return none
        return (foldLeft - half) to (right - half)
    }
}
