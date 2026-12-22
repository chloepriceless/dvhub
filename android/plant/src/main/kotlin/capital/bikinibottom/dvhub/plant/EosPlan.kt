// EosPlan.kt: der Fahrplan von EOS (GET /api/eos/plan). Beschreibung: ios/docs/ANSICHTEN.md,
// „EOS-Plan, Leistung“. Rechnung wie leitstand-charts.js eosPlanSeries.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.time.Instant

/** Was die Box auf `GET /api/eos/plan` antwortet. */
sealed interface EosPlanAnswer {
    data class Plan(val plan: EosPlan) : EosPlanAnswer
    data object ProRequired : EosPlanAnswer

    /** EOS ist ausgeschaltet. */
    data object Off : EosPlanAnswer
    data object NotAnswering : EosPlanAnswer
    data object NoPlan : EosPlanAnswer
    data class Unavailable(val status: Int) : EosPlanAnswer

    companion object {
        fun from(response: LinkResponse): EosPlanAnswer {
            val body = response.body
            val output = body["output"]
            return when {
                HistorySummary.isProRequired(response.status, body) -> ProRequired
                response.status != 200 -> Unavailable(response.status)
                body["available"].bool != false && output is JsonObject ->
                    EosPlan.from(body, output)?.let(::Plan) ?: NoPlan
                body["reason"].string == "eos_off" -> Off
                body["reason"].string == "eos_not_answering" -> NotAnswering
                else -> NoPlan
            }
        }
    }
}

data class EosPlan(
    /** Nach Zeit geordnet. Fehlt im Plan ein Abschnitt, fehlt er auch hier. */
    val rows: List<Row>,
    /** Wann EOS gerechnet hat. */
    val generatedAt: Instant?,
    /** Wann DVhub den Plan geholt hat. */
    val fetchedAt: Instant?,
    /** false: Nach einem Neustart rechnet EOS neu. Das ist noch der vorige Plan. */
    val isCurrent: Boolean,
    /** Ab hier sind die Preise geschätzt. */
    val estimatedFrom: Instant?,
) {
    /** Ein Abschnitt des Plans. Leistungen sind Mittelwerte in kW. */
    data class Row(
        val start: Instant,
        val end: Instant,
        val socPct: Double?,
        val pvKw: Double?,
        val loadKw: Double?,
        val feedInKw: Double?,
        val importKw: Double?,
        val priceCt: Double?,
        val priceEstimated: Boolean,
        val label: String?,
        /** Art der Vorgabe (`zeitplanAction`), z. B. „grid_charge“. */
        val action: String? = null,
    ) {
        operator fun contains(at: Instant): Boolean = at >= start && at < end

        /** Energie dieses Abschnitts zu einer seiner Leistungen. */
        fun kwh(kw: Double?): Double? = kw?.let { it * secondsBetween(start, end) / 3600 }
    }

    /**
     * Die Linienstücke einer Reihe, z. B. `runs { it.pvKw }`. Ein fehlender Wert oder eine
     * fehlende Zeile trennt sie.
     */
    fun runs(value: (Row) -> Double?): List<List<Row>> =
        splitAtGaps(rows.filter { value(it) != null }, { it.start }, { it.end })

    companion object {
        internal fun from(body: JsonElement, output: JsonObject): EosPlan? {
            val minutes = slotMinutes(output)
            val estimatedFrom = parseIsoInstant(body["control"]["estimatedFrom"].string)
            val rows = output["rows"].array.orEmpty().mapNotNull { row ->
                val start = parseIsoInstant(row["ts_utc"].string) ?: return@mapNotNull null
                fun kw(key: String): Double? = row[key].number?.let { it / (minutes / 60) / 1000 }
                Row(
                    start = start,
                    end = start.plusSec(minutes * 60),
                    socPct = row["socPct"].number,
                    pvKw = kw("pvWh"),
                    loadKw = kw("loadWh"),
                    feedInKw = kw("gridFeedinWh"),
                    importKw = kw("gridConsumptionWh"),
                    priceCt = row["priceCtKwh"].number,
                    priceEstimated = row["priceEstimated"].bool == true ||
                        (estimatedFrom != null && start >= estimatedFrom),
                    label = row["zeitplanLabel"].string,
                    action = row["zeitplanAction"].string,
                )
            }.sortedBy { it.start }
            if (rows.isEmpty()) return null
            return EosPlan(
                rows = rows,
                generatedAt = parseIsoInstant(output["generatedAt"].string),
                fetchedAt = parseIsoInstant(body["plan"]["fetchedAt"].string),
                isCurrent = body["plan"]["current"].bool != false,
                estimatedFrom = estimatedFrom,
            )
        }
    }
}

/** Länge eines Planabschnitts in Minuten, ohne brauchbare Angabe 15. */
internal fun slotMinutes(plan: JsonElement?): Double = plan["slotMinutes"].number?.takeIf { it > 0 } ?: 15.0
