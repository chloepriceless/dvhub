// ImportOutlook.kt: Prognose des eigenen Bezugspreises (GET /api/price/outlook). Beschreibung:
// ios/docs/ANSICHTEN.md, „Bezugspreis-Prognose“.
//
// Der Server rechnet je Viertelstunde mit Tarif, §14a-Fenstern und Anbieterpreisen
// (services/optimizer/price-outlook.js). Die App rechnet keinen Preis selbst aus.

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
import kotlin.math.abs

data class ImportOutlook(
    val status: Status,
    /** Stand der Prognose. */
    val issuedAt: Instant?,
    val unavailableSince: Instant?,
    /** Ende der festen Börsenpreise. */
    val realUntil: Instant?,
    val slots: List<Slot>,
) {
    enum class Status(internal val id: String) {
        LIVE("live"),

        /** Gespeichert, eine neue Prognose ist gerade nicht abrufbar. */
        CACHED("cached"),
        UNAVAILABLE("unavailable"),

        /** In DVhub abgeschaltet. */
        OFF("off"),
    }

    /** Eine Viertelstunde der Prognose (ct/kWh brutto). */
    data class Slot(
        val start: Instant,
        /** null: Kein Bezugspreis ermittelbar. Das bleibt eine Lücke, der Börsenpreis ist kein Ersatz. */
        val ct: Double?,
        /** Spanne 10–90 %. Null, wenn der Preis nicht von der Börse abhängt oder ihr Band fehlt. */
        val band: CtRange?,
    ) {
        val end: Instant get() = start.plusSeconds(SLOT_SECONDS)
    }

    /** Es gibt etwas zu zeigen. */
    val hasPrices: Boolean
        get() = (status == Status.LIVE || status == Status.CACHED) && slots.any { it.ct != null }

    /**
     * Die Linienstücke der Prognose. Viertelstunden mit festem Bezugspreis (`fixed`) fallen weg,
     * fehlende Preise trennen die Linie.
     */
    fun runs(fixed: List<PricePoint>): List<List<Slot>> {
        if (!hasPrices) return emptyList()
        val known = fixed.filter { it.importCtKwh != null }
        val open = slots.filter { slot -> slot.ct != null && known.none { slot.start in it } }
        return splitAtGaps(open, { it.start }, { it.end })
    }

    companion object {
        /** Der Server liefert immer Viertelstunden (SLOT_MS). */
        const val SLOT_SECONDS = 900L

        /** Ab diesem Abstand zeichnet die Weboberfläche eine Spanne (app.js priceChartImportBandSeries). */
        private const val MIN_BAND_CT = 0.005

        /**
         * null: keine Prognose und auch kein Fehler. Das gilt ohne Verbindung (`response` null)
         * und bei DVhub-Versionen, die den Pfad nicht freigeben (403).
         */
        fun from(response: LinkResponse?): ImportOutlook? {
            val body = response?.takeIf { it.status == 200 }?.body as? JsonObject ?: return null
            if (body["ok"].bool == false) return null
            return ImportOutlook(
                status = Status.entries.firstOrNull { it.id == body["status"].string } ?: Status.UNAVAILABLE,
                issuedAt = parseIsoInstant(body["issuedAt"].string),
                unavailableSince = parseIsoInstant(body["unavailableSince"].string),
                realUntil = parseIsoInstant(body["realUntil"].string),
                slots = body["importSlots"].array.orEmpty().mapNotNull(::slot)
                    .distinctBy { it.start }.sortedBy { it.start },
            )
        }

        private fun slot(row: JsonElement): Slot? {
            val start = PriceSeries.timestampMs(row["ts"])?.let(Instant::ofEpochMilli) ?: return null
            val ct = row["p50"].number
            val low = row["p10"].number
            val high = row["p90"].number
            val hasBand = ct != null && low != null && high != null && abs(high - low) >= MIN_BAND_CT
            return Slot(start, ct, if (hasBand) CtRange(low, high) else null)
        }
    }
}
