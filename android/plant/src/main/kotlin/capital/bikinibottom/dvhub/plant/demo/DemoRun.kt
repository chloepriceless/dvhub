// DemoRun.kt: was in der Beispielanlage fließt und der Lauf eines Tages in Viertelstunden.
// Wie der erste Teil von DemoPlant.swift.

package capital.bikinibottom.dvhub.plant.demo

import java.time.Instant
import kotlin.math.max
import kotlin.math.min

/** Was der Akku in einer Viertelstunde tun soll. */
sealed interface DemoMode {
    /** Eigenverbrauch: Überschuss in den Akku, Bedarf aus dem Akku. */
    data object Own : DemoMode

    /** Den Akku mit dieser Leistung aus dem Netz laden (kW). Das Haus läuft am Netz. */
    data class GridCharge(val kw: Double) : DemoMode

    /** Mit dieser Leistung am Netzpunkt einspeisen (kW). */
    data class FeedIn(val kw: Double) : DemoMode

    /** Überschuss einspeisen. Der Akku lädt später, wenn die Einspeisung weniger bringt. */
    data object Sell : DemoMode
}

/** Leistungen zwischen PV, Akku, Netz und Haus (kW). */
data class DemoFlow(
    val solarToHome: Double,
    val solarToBattery: Double,
    val solarToGrid: Double,
    val batteryToHome: Double,
    val batteryToGrid: Double,
    val gridToHome: Double,
    val gridToBattery: Double,
    /** Abgeregelt: negative Preise oder Einspeisegrenze. */
    val curtailed: Double,
) {
    val batteryKw: Double get() = solarToBattery + gridToBattery - batteryToHome - batteryToGrid
    val importKw: Double get() = gridToHome + gridToBattery
    val exportKw: Double get() = solarToGrid + batteryToGrid

    /** Änderung des Ladestands nach `hours` Stunden (%). */
    fun socDelta(hours: Double): Double {
        val stored = (solarToBattery + gridToBattery) * CHARGE_EFFICIENCY -
            (batteryToHome + batteryToGrid) / DISCHARGE_EFFICIENCY
        return stored * hours / DemoPlant.BATTERY_KWH * 100
    }

    companion object {
        internal const val BATTERY_MAX_KW = 9.0
        internal const val CHARGE_EFFICIENCY = 0.96
        internal const val DISCHARGE_EFFICIENCY = 0.96

        /**
         * Verteilt Erzeugung und Verbrauch für `hours` Stunden. `exportBlocked` ist der
         * Negativpreis-Schutz: Nichts wird eingespeist, der Rest abgeregelt. `chargeLimitKw` ist
         * die höchste Ladeleistung aus dem geltenden Ladestrom.
         */
        internal fun split(
            pv: Double,
            load: Double,
            soc: Double,
            mode: DemoMode,
            exportBlocked: Boolean,
            hours: Double,
            chargeLimitKw: Double = BATTERY_MAX_KW,
        ): DemoFlow {
            val room = max(0.0, (100 - soc) / 100 * DemoPlant.BATTERY_KWH / CHARGE_EFFICIENCY / hours)
            val stored = max(0.0, (soc - DemoPlant.MIN_SOC_PCT) / 100 * DemoPlant.BATTERY_KWH * DISCHARGE_EFFICIENCY / hours)
            val maxCharge = minOf(BATTERY_MAX_KW, max(0.0, chargeLimitKw), room)
            val maxDischarge = min(BATTERY_MAX_KW, stored)
            val solarToHome = min(pv, load)
            val surplus = pv - solarToHome
            val deficit = load - solarToHome

            var solarToBattery = if (mode == DemoMode.Sell && !exportBlocked) 0.0 else min(surplus, maxCharge)
            var batteryToHome = min(deficit, maxDischarge)
            var batteryToGrid = 0.0
            var gridToBattery = 0.0
            when (mode) {
                DemoMode.Own, DemoMode.Sell -> Unit
                is DemoMode.GridCharge -> {
                    batteryToHome = 0.0
                    gridToBattery = max(0.0, min(mode.kw, maxCharge - solarToBattery))
                }
                is DemoMode.FeedIn -> if (!exportBlocked) {
                    // Sollwert am Netzpunkt: Der Solar-Überschuss zählt mit, der Akku legt den
                    // Rest dazu und lädt nur, was über den Sollwert hinausgeht.
                    solarToBattery = min(max(0.0, surplus - mode.kw), maxCharge)
                    batteryToGrid = max(0.0, min(mode.kw - (surplus - solarToBattery), maxDischarge - batteryToHome))
                }
            }
            return limited(
                solarToHome, solarToBattery, surplus - solarToBattery, batteryToHome, batteryToGrid,
                gridToHome = deficit - batteryToHome, gridToBattery, exportBlocked,
            )
        }

        /**
         * Regelt auf einen Sollwert am Netzpunkt (kW: + beziehen, − einspeisen). Der Akku gleicht
         * aus, soweit er kann.
         */
        internal fun hold(
            gridKw: Double,
            pv: Double,
            load: Double,
            soc: Double,
            exportBlocked: Boolean,
            chargeLimitKw: Double,
        ): DemoFlow {
            val target = if (exportBlocked) max(0.0, gridKw) else gridKw
            val lowest = if (soc > DemoPlant.MIN_SOC_PCT + 0.1) -BATTERY_MAX_KW else 0.0
            val highest = if (soc < 99.9) min(BATTERY_MAX_KW, max(0.0, chargeLimitKw)) else 0.0
            val battery = max(lowest, min(highest, pv - load + target))
            val solarToHome = min(pv, load)
            val surplus = pv - solarToHome
            val deficit = load - solarToHome
            if (battery >= 0) {
                val solarToBattery = min(surplus, battery)
                return limited(
                    solarToHome, solarToBattery, surplus - solarToBattery, batteryToHome = 0.0, batteryToGrid = 0.0,
                    gridToHome = deficit, gridToBattery = battery - solarToBattery, exportBlocked,
                )
            }
            val batteryToHome = min(deficit, -battery)
            return limited(
                solarToHome, solarToBattery = 0.0, surplus, batteryToHome,
                batteryToGrid = if (exportBlocked) 0.0 else -battery - batteryToHome,
                gridToHome = deficit - batteryToHome, gridToBattery = 0.0, exportBlocked,
            )
        }

        /** `solarRest` einspeisen, soweit Preis und Einspeisegrenze es zulassen, den Rest abregeln. */
        private fun limited(
            solarToHome: Double,
            solarToBattery: Double,
            solarRest: Double,
            batteryToHome: Double,
            batteryToGrid: Double,
            gridToHome: Double,
            gridToBattery: Double,
            exportBlocked: Boolean,
        ): DemoFlow {
            val allowed = if (exportBlocked) 0.0 else max(0.0, DemoPlant.FEED_IN_LIMIT_W / 1000 - batteryToGrid)
            val solarToGrid = min(solarRest, allowed)
            return DemoFlow(
                solarToHome, solarToBattery, solarToGrid, batteryToHome, batteryToGrid,
                gridToHome, gridToBattery, curtailed = solarRest - solarToGrid,
            )
        }
    }
}

/** Eine Viertelstunde der Anlage. Energien in kWh, Leistungen als Mittel in kW. */
data class DemoSlot(
    val start: Instant,
    val end: Instant,
    val index: Int,
    /** Erzeugung nach Abregelung. */
    val pvKw: Double,
    /** Verbrauch mit Wallbox. */
    val loadKw: Double,
    val evKw: Double,
    val spotCt: Double,
    val importCt: Double,
    val socStart: Double,
    val socEnd: Double,
    val mode: DemoMode,
    val exportBlocked: Boolean,
    val flow: DemoFlow,
) {
    val hours: Double get() = (end.epochSecond - start.epochSecond) / 3600.0
    val solarToHomeKwh: Double get() = flow.solarToHome * hours
    val solarToBatteryKwh: Double get() = flow.solarToBattery * hours
    val solarToGridKwh: Double get() = flow.solarToGrid * hours
    val batteryToHomeKwh: Double get() = flow.batteryToHome * hours
    val batteryToGridKwh: Double get() = flow.batteryToGrid * hours
    val gridToHomeKwh: Double get() = flow.gridToHome * hours
    val gridToBatteryKwh: Double get() = flow.gridToBattery * hours
    val curtailedKwh: Double get() = flow.curtailed * hours
    val pvKwh: Double get() = pvKw * hours
    val loadKwh: Double get() = loadKw * hours
    val importKwh: Double get() = gridToHomeKwh + gridToBatteryKwh
    val exportKwh: Double get() = solarToGridKwh + batteryToGridKwh

    /** DVhub rechnet die Einspeisung zum Börsenpreis und den Bezug zum eigenen Tarif. */
    val revenueEur: Double get() = exportKwh * spotCt / 100
    val costEur: Double get() = importKwh * importCt / 100
    val avoidedEur: Double get() = (solarToHomeKwh + batteryToHomeKwh) * importCt / 100
}

/** Vorgabe des Optimierers für ein Zeitfenster des Tages. */
data class DemoPlanRule(
    val id: String,
    val firstSlot: Int,
    val slotCount: Int,
    /** Sollwert am Netzpunkt in W: + beziehen, − einspeisen. */
    val gridSetpointW: Double,
    /** Beginn und Ende als „HH:MM“ nach der Uhr der Anlage. */
    val start: String,
    val end: String,
) {
    internal operator fun contains(slot: DemoSlot): Boolean = slot.index in firstSlot until firstSlot + slotCount
}

data class DemoDayRun(val day: DemoWorld.Day, val slots: List<DemoSlot>, val rules: List<DemoPlanRule>) {
    val endSoc: Double get() = slots.last().socEnd

    /** Die Viertelstunde, in der `at` liegt. */
    internal fun slotAt(at: Instant): DemoSlot = slots.lastOrNull { it.start <= at } ?: slots.first()
}

/** Summen über Viertelstunden. Die laufende zählt anteilig (`share`). */
data class DemoTotals(
    val pvKwh: Double = 0.0,
    val loadKwh: Double = 0.0,
    val importKwh: Double = 0.0,
    val exportKwh: Double = 0.0,
    val solarToHomeKwh: Double = 0.0,
    val solarToBatteryKwh: Double = 0.0,
    val solarToGridKwh: Double = 0.0,
    val batteryToHomeKwh: Double = 0.0,
    val batteryToGridKwh: Double = 0.0,
    val gridToHomeKwh: Double = 0.0,
    val gridToBatteryKwh: Double = 0.0,
    val curtailedKwh: Double = 0.0,
    val revenueEur: Double = 0.0,
    val costEur: Double = 0.0,
    val avoidedEur: Double = 0.0,
    val batteryRevenueEur: Double = 0.0,
    /** Viertelstunden mit negativem Preis. */
    val negativeSlots: Double = 0.0,
    /** Summe aus Börsenpreis mal Stunden, für das zeitgewichtete Mittel. */
    private val spotHours: Double = 0.0,
    internal val hours: Double = 0.0,
    /** Um so viel ist der Akku am Ende voller als am Anfang. */
    val storedDeltaKwh: Double = 0.0,
    /** Vermiedener Bezug: Anteil des Solarstroms (der Rest kam aus dem Akku). */
    val avoidedPvEur: Double = 0.0,
    /** Bezugspreis mal Stunden (Mittel je Viertelstunde) und Börsenpreis mal Bezug. */
    internal val importPriceHours: Double = 0.0,
    internal val spotImportCt: Double = 0.0,
    /** Grundgebühr für die angefangenen Tage. */
    internal val feeEur: Double = 0.0,
    internal val feeDays: Int = 0,
) {
    /** Gestehungskosten des selbst verbrauchten Stroms, wie die Box sie ansetzt. */
    internal val pvCostEur: Double get() = solarToHomeKwh * DemoPlant.PV_COST_CT / 100
    internal val batteryCostEur: Double get() = batteryToHomeKwh * DemoPlant.BATTERY_COST_CT / 100

    val netEur: Double get() = revenueEur - costEur
    val batteryChargeKwh: Double get() = solarToBatteryKwh + gridToBatteryKwh
    val batteryDischargeKwh: Double get() = batteryToHomeKwh + batteryToGridKwh

    val meanSpotCt: Double? get() = if (hours > 0) spotHours / hours else null

    operator fun plus(t: DemoTotals) = DemoTotals(
        pvKwh = pvKwh + t.pvKwh,
        loadKwh = loadKwh + t.loadKwh,
        importKwh = importKwh + t.importKwh,
        exportKwh = exportKwh + t.exportKwh,
        solarToHomeKwh = solarToHomeKwh + t.solarToHomeKwh,
        solarToBatteryKwh = solarToBatteryKwh + t.solarToBatteryKwh,
        solarToGridKwh = solarToGridKwh + t.solarToGridKwh,
        batteryToHomeKwh = batteryToHomeKwh + t.batteryToHomeKwh,
        batteryToGridKwh = batteryToGridKwh + t.batteryToGridKwh,
        gridToHomeKwh = gridToHomeKwh + t.gridToHomeKwh,
        gridToBatteryKwh = gridToBatteryKwh + t.gridToBatteryKwh,
        curtailedKwh = curtailedKwh + t.curtailedKwh,
        revenueEur = revenueEur + t.revenueEur,
        costEur = costEur + t.costEur,
        avoidedEur = avoidedEur + t.avoidedEur,
        batteryRevenueEur = batteryRevenueEur + t.batteryRevenueEur,
        negativeSlots = negativeSlots + t.negativeSlots,
        spotHours = spotHours + t.spotHours,
        hours = hours + t.hours,
        storedDeltaKwh = storedDeltaKwh + t.storedDeltaKwh,
        avoidedPvEur = avoidedPvEur + t.avoidedPvEur,
        importPriceHours = importPriceHours + t.importPriceHours,
        spotImportCt = spotImportCt + t.spotImportCt,
        feeEur = feeEur + t.feeEur,
        feeDays = feeDays + t.feeDays,
    )

    companion object {
        /** Anteil `share` einer Viertelstunde. */
        internal fun of(s: DemoSlot, share: Double) = DemoTotals(
            pvKwh = s.pvKwh * share,
            loadKwh = s.loadKwh * share,
            importKwh = s.importKwh * share,
            exportKwh = s.exportKwh * share,
            solarToHomeKwh = s.solarToHomeKwh * share,
            solarToBatteryKwh = s.solarToBatteryKwh * share,
            solarToGridKwh = s.solarToGridKwh * share,
            batteryToHomeKwh = s.batteryToHomeKwh * share,
            batteryToGridKwh = s.batteryToGridKwh * share,
            gridToHomeKwh = s.gridToHomeKwh * share,
            gridToBatteryKwh = s.gridToBatteryKwh * share,
            curtailedKwh = s.curtailedKwh * share,
            revenueEur = s.revenueEur * share,
            costEur = s.costEur * share,
            avoidedEur = s.avoidedEur * share,
            batteryRevenueEur = s.batteryToGridKwh * s.spotCt / 100 * share,
            negativeSlots = if (s.spotCt < 0) share else 0.0,
            spotHours = s.spotCt * s.hours * share,
            hours = s.hours * share,
            storedDeltaKwh = (s.socEnd - s.socStart) / 100 * DemoPlant.BATTERY_KWH * share,
            avoidedPvEur = s.solarToHomeKwh * s.importCt / 100 * share,
            importPriceHours = s.importCt * s.hours * share,
            spotImportCt = s.spotCt * s.importKwh * share,
        )
    }
}

/**
 * Fertige Läufe je Tagesnummer, dazu der Ladestand am Ende jedes Tages. Beides hängt nur von
 * der Zeit ab, nie vom bedienten Zustand.
 */
internal class DemoRunCache {
    private val runs = HashMap<Int, DemoDayRun>()
    private val ends = HashMap<Int, Double>()

    @Synchronized
    fun run(day: Int): DemoDayRun? = runs[day]

    @Synchronized
    fun end(day: Int): Double? = ends[day]

    @Synchronized
    fun add(run: DemoDayRun) {
        if (runs.size > MAX_RUNS) runs.clear()
        runs[run.day.number] = run
        ends[run.day.number] = run.endSoc
    }

    private companion object {
        const val MAX_RUNS = 800
    }
}
