// BoxData.kt: Pfade und Antworten der größeren Abrufe, Tagesverlauf und Historie. Wie BoxData in
// Models.swift. Gesendet wird hier nichts.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.HistoryFetch
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import java.time.Instant
import java.time.ZoneId

data class SeriesPoint(val key: String, val at: Instant, val value: Double)

/** Messreihen eines Tages aus `/api/telemetry/series`. */
object DayCourse {
    const val PV = "pv_total_w"
    const val LOAD = "load_power_w"

    /** Ältere Reihe für den Hausverbrauch. */
    const val LOAD_OLD = "self_consumption_w"
    const val IMPORT = "grid_import_w"
    const val EXPORT = "grid_export_w"
    const val BATTERY = "battery_power_w"
    const val SOC = "battery_soc_pct"
    private val KEYS = listOf(PV, LOAD, LOAD_OLD, IMPORT, EXPORT, BATTERY, SOC)

    /**
     * 300 s: Die Box fasst in 5-Minuten-Mittel zusammen. Mit 900 käme jeder Einzelwert und
     * sprengte den Kanal. Deshalb 900 nur, wenn 300 leer bleibt (Tag mit nur groben Werten).
     */
    fun path(start: Instant, end: Instant, resolution: Int): String =
        "/api/telemetry/series?keys=${KEYS.joinToString(",")}&start=$start&end=$end&maxResolution=$resolution"

    /** null: nicht lesbar oder mittendrin abgebrochen (HTTP 200 mit `ok:false`). Dann keine halben Kurven. */
    fun points(response: LinkResponse): List<SeriesPoint>? {
        if (response.status != 200 || response.body["ok"].bool == false) return null
        return response.body["data"].array?.mapNotNull { row ->
            val key = row["key"].string ?: return@mapNotNull null
            val at = parseIsoInstant(row["ts"].string) ?: return@mapNotNull null
            SeriesPoint(key, at, row["value"].number ?: return@mapNotNull null)
        }
    }
}

/** Antwort auf `GET /api/history/summary`. */
sealed interface HistoryAnswer {
    data class Ok(val summary: HistorySummary) : HistoryAnswer
    data object ProRequired : HistoryAnswer
    data class Failed(val message: String) : HistoryAnswer

    companion object {
        /** `date`: YYYY-MM-DD, irgendein Tag des Zeitraums. */
        fun path(view: HistoryPeriod, date: String): String = HistoryFetch.path(view.param, date)

        /** Die Anlage rechnet noch und die App fragt nicht weiter. */
        fun stillComputing(): HistoryAnswer = Failed(tr("Die Anlage rechnet noch. Bitte später noch einmal öffnen."))

        fun from(response: LinkResponse, view: HistoryPeriod, date: String, zone: ZoneId): HistoryAnswer = when {
            HistorySummary.isProRequired(response.status, response.body) -> ProRequired
            response.status == 200 -> HistorySummary.from(response.body, view, date, zone)?.let(::Ok)
                ?: Failed(tr("Unerwartete Antwort der Anlage."))
            response.status == 503 -> Failed(tr("Die Anlage hat keine Messwert-Datenbank."))
            // Ältere DVhub-Stände kennen lean=1 nicht und schicken alles.
            response.status == 413 -> Failed(
                tr("Die Auswertung ist für die Übertragung zu groß. Ein neuerer DVhub-Stand schickt sie schlanker."),
            )
            response.status == 429 -> Failed(tr("Gerade zu viele Anfragen. Bitte gleich noch einmal."))
            // Ältere DVhub-Stände kennen wait nicht und geben nach 20 s auf.
            response.status == 502 && response.body["error"].string == "loopback_timeout" -> Failed(
                tr("Die Anlage braucht für diese Auswertung länger, als die Verbindung wartet. Mit einem neueren DVhub-Stand klappt es."),
            )
            else -> Failed(tr("Historie nicht verfügbar (HTTP %@).", response.status))
        }
    }
}
