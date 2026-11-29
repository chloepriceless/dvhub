// StatusDetail.kt: die Felder der Detailansichten aus GET /api/status. Wie Insights.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.string
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.time.DateTimeException
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId

/** Vorzeichen wie in DVhub: Akku + = Laden. Was die Box nicht liefert, ist null. */
data class StatusDetail(
    val at: Instant? = null,
    // PV
    val pvTotalW: Double? = null,
    val pvDcW: Double? = null,
    val pvAcW: Double? = null,
    val pvAcPhasesW: List<Double?> = emptyList(),
    val pvAc2PhasesW: List<Double?> = emptyList(),
    // Akku
    val soc: Double? = null,
    val batteryPowerW: Double? = null,
    val minSocPct: Double? = null,
    val maxDischargeW: Double? = null,
    val secondSocPct: Double? = null,
    val secondBatteryW: Double? = null,
    // Netz
    val gridImportW: Double? = null,
    val gridExportW: Double? = null,
    val gridSetpointW: Double? = null,
    val gridTotalW: Double? = null,
    val gridPhasesW: List<Double?> = emptyList(),
    /** „grid_import“: Ein positiver Zählerwert bedeutet Bezug. */
    val gridPositiveMeans: String? = null,
    val activeSetpointW: Double? = null,
    val activeSetpointSource: String? = null,
    val activeMinSocPct: Double? = null,
    // Haus
    val loadW: Double? = null,
    // Flüsse (W)
    val solarDirectUseW: Double? = null,
    val solarToBatteryW: Double? = null,
    val solarToGridW: Double? = null,
    val gridDirectUseW: Double? = null,
    val gridToBatteryW: Double? = null,
    val batteryDirectUseW: Double? = null,
    val batteryToGridW: Double? = null,
    // Zähler der Box und der Tag, zu dem sie gehören. Nur über `today` lesen.
    internal val costsDay: LocalDate? = null,
    internal val dayCosts: DayCosts = DayCosts(),
    val spotNowCtKwh: Double? = null,
    val importPriceNowCtKwh: Double? = null,
    val timeZone: String? = null,
    val prices: List<PricePoint> = emptyList(),
    // Netzspannung je Phase (V) und Frequenz, falls ein Zähler sie liefert
    val gridVoltagesV: List<Double?> = emptyList(),
    val gridFrequencyHz: Double? = null,
    // Zustand
    val alarmsConfigured: Boolean = false,
    val alarmsStale: Boolean = false,
    val alarms: List<Alarm> = emptyList(),
    val warnings: List<String> = emptyList(),
    val emergencyStop: Boolean? = null,
) {
    /**
     * Zähler der Box seit Mitternacht. Bezug und Einspeisung werden nie verrechnet. null heißt
     * unbekannt, eine gemessene 0 bleibt 0.
     */
    data class DayCosts(
        val importKwh: Double? = null,
        val exportKwh: Double? = null,
        val costEur: Double? = null,
        val revenueEur: Double? = null,
        val netEur: Double? = null,
    )

    /**
     * Die Zähler von heute. Gehören sie zu keinem oder einem anderen Tag, sind alle Werte null:
     * Ohne Zählerwerte meldet die Box `day: null` und trotzdem überall 0. „Heute“ gilt in der
     * Zeitzone der Box, ohne brauchbare Angabe in Europe/Berlin.
     */
    fun today(now: Instant): DayCosts {
        val zone = try {
            timeZone?.let(ZoneId::of)
        } catch (_: DateTimeException) {
            null
        }
        return if (costsDay == now.localDate(zone ?: MarketTime.zone)) dayCosts else DayCosts()
    }

    data class Alarm(val key: String, val label: String, val severity: Int?)

    /**
     * Phasenleistung des Netzzählers als Bezug (+) und Einspeisung (−). Alles außer
     * „grid_import“ gilt wie auf der Box als „feed_in“ (server-utils.js gridDirection).
     */
    fun gridPhaseAsImport(watts: Double): Double = if (gridPositiveMeans == "grid_import") watts else -watts

    companion object {
        fun from(status: JsonElement?): StatusDetail? {
            if (status !is JsonObject) return null
            val victron = status["victron"]
            val meter = status["meter"]
            val active = status["schedule"]["active"]
            val costs = status["costs"]
            val pricing = status["userEnergyPricing"]
            val voltage = status["gridVoltage"].takeIf { it["ok"].bool == true }
            val alarms = status["victronAlarms"]
            val secondCharge = victron["secondBatteryChargeW"].number
            val secondDischarge = victron["secondBatteryDischargeW"].number
            return StatusDetail(
                at = status["now"].number?.let { Instant.ofEpochMilli(it.toLong()) },
                pvTotalW = victron["pvTotalW"].number,
                pvDcW = victron["pvPowerW"].number,
                pvAcW = victron["pvAcW"].number,
                pvAcPhasesW = phases(victron, "acPvL1W", "acPvL2W", "acPvL3W"),
                pvAc2PhasesW = phases(victron, "acPv2L1W", "acPv2L2W", "acPv2L3W"),
                soc = victron["soc"].number,
                batteryPowerW = victron["batteryPowerW"].number,
                minSocPct = victron["minSocPct"].number,
                maxDischargeW = victron["maxDischargeW"].number,
                secondSocPct = victron["secondBatterySocPct"].number,
                secondBatteryW = if (secondCharge != null && secondDischarge != null) secondCharge - secondDischarge else null,
                gridImportW = victron["gridImportW"].number,
                gridExportW = victron["gridExportW"].number,
                gridSetpointW = victron["gridSetpointW"].number,
                gridTotalW = meter["grid_total_w"].number,
                gridPhasesW = phases(meter, "grid_l1_w", "grid_l2_w", "grid_l3_w"),
                gridPositiveMeans = meter["semantics"]["positiveMeans"].string,
                activeSetpointW = active["gridSetpointW"]["value"].number,
                activeSetpointSource = active["gridSetpointW"]["source"].string,
                activeMinSocPct = active["minSocPct"]["value"].number,
                loadW = victron["selfConsumptionW"].number,
                solarDirectUseW = victron["solarDirectUseW"].number,
                solarToBatteryW = victron["solarToBatteryW"].number,
                solarToGridW = victron["solarToGridW"].number,
                gridDirectUseW = victron["gridDirectUseW"].number,
                gridToBatteryW = victron["gridToBatteryW"].number,
                batteryDirectUseW = victron["batteryDirectUseW"].number,
                batteryToGridW = victron["batteryToGridW"].number,
                costsDay = costs["day"].string?.takeIf { it.length == 10 }?.let(::parseDateKey),
                dayCosts = DayCosts(
                    importKwh = costs["importKwh"].number,
                    exportKwh = costs["exportKwh"].number,
                    costEur = costs["costEur"].number,
                    revenueEur = costs["revenueEur"].number,
                    netEur = costs["netEur"].number,
                ),
                spotNowCtKwh = costs["priceNowCtKwh"].number,
                importPriceNowCtKwh = pricing["current"]["importPriceCtKwh"].number
                    ?: costs["userImportPriceNowCtKwh"].number,
                timeZone = status["timeZone"].string,
                prices = PriceSeries.fromStatus(status),
                gridVoltagesV = if (voltage == null) emptyList() else listOf("l1", "l2", "l3").map { voltage[it].number },
                gridFrequencyHz = voltage["frequencyHz"].number,
                alarmsConfigured = alarms["configured"].bool ?: false,
                alarmsStale = alarms["stale"].bool ?: false,
                alarms = alarms["active"].array.orEmpty().mapNotNull { a ->
                    val key = a["key"].string
                    val label = a["label"].string ?: key ?: return@mapNotNull null
                    Alarm(key ?: label, label, a["severity"].number?.toInt())
                },
                warnings = status["systemWarnings"].array.orEmpty().mapNotNull { it["message"].string },
                emergencyStop = status["emergencyStop"]["active"].bool,
            )
        }

        /** Werte je Phase; leer, wenn die Box keine einzige Phase liefert. */
        private fun phases(source: JsonElement?, vararg keys: String): List<Double?> =
            keys.map { source[it].number }.takeIf { values -> values.any { it != null } }.orEmpty()
    }
}
