// DemoViews.kt: Daten der Demo für die neuen Ansichten (ios/docs/ANSICHTEN.md): Ladeplan,
// Arbeitspreis, Direktvermarktung und Bezugspreis-Prognose, in der Form der Box. Wie
// DemoPlant+API.swift.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.plant.isoSeconds
import capital.bikinibottom.dvhub.plant.rounded
import capital.bikinibottom.dvhub.plant.secondsBetween
import kotlinx.serialization.json.JsonObject
import java.time.Instant
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.min

// ── Preise ──────────────────────────────────────────────────────────────────

/** Ende der festen Börsenpreise: Die Box kennt heute und morgen. */
internal fun DemoPlant.realPricesUntil(now: Instant): Instant =
    world.dayAfter(world.dayContaining(now)).end

/** Wie price-outlook.js buildPriceOutlookPayload. */
internal fun DemoPlant.priceOutlookJson(now: Instant): JsonObject {
    val market = DemoMarket(world)
    val realUntil = realPricesUntil(now)
    val hours = market.hourForecasts(now).filter { it.at >= realUntil }
    val issuedAt = isoSeconds(market.issuedAt(now))
    return jsonOf(
        "ok" to true, "status" to "live", "reason" to null, "zone" to "DE-LU", "source" to "dvhub.online",
        "unit" to "ct/kWh", "issuedAt" to issuedAt, "fetchedAt" to issuedAt, "unavailableSince" to null,
        "lastKnownDay" to world.dayAfter(world.dayContaining(now)).date.toString(), "modelVersion" to "demo",
        "realUntil" to isoMillis(realUntil),
        "hours" to hours.map {
            jsonOf(
                "ts" to it.at.toEpochMilli(), "p50" to num(it.p50, 2), "p10" to num(it.p10, 2),
                "p90" to num(it.p90, 2), "leadDays" to it.lead,
            )
        },
        "importSlots" to hours.flatMap { hour ->
            (0L..3L).map { quarter ->
                jsonOf(
                    "ts" to hour.at.plusSeconds(quarter * 900).toEpochMilli(),
                    "p50" to DemoWorld.importCt(hour.p50),
                    "p10" to DemoWorld.importCt(hour.p10),
                    "p90" to DemoWorld.importCt(hour.p90),
                )
            }
        },
        "eosTail" to null,
    )
}

// ── E-Auto ──────────────────────────────────────────────────────────────────

/** Ist das Auto unterwegs, kommt es um 08:30 zurück. */
internal fun DemoPlant.nextArrival(now: Instant): Instant? =
    if (vehicle(now).plugged) null else world.dayContaining(now).atHour(DemoWorld.EV_AWAY_UNTIL)

/** Wie ev-registration.js: Vor der Ankunft wird vorgeplant, sonst ist das Auto angesteckt. */
internal fun DemoPlant.registrationFields(now: Instant): JsonObject {
    val arrival = nextArrival(now)
    val mode = if (arrival == null) "plugged" else "preplan"
    return jsonOf(
        "registered" to state.evOptimize,
        "registrationReason" to if (state.evOptimize) null else "eosOptimizeEv=false",
        "registrationMode" to mode.takeIf { state.evOptimize },
        "chargeStartAt" to arrival?.takeIf { state.evOptimize }?.let(::isoMillis),
        "preplanBlocked" to null,
    )
}

/**
 * Ladeplan in der Form der Box (ev-departure.js summarizeEvPlan). Geladen wird, bis das Ziel
 * erreicht ist: erst in den Zeiten, die der Tageslauf vorsieht, dann zum günstigsten
 * Bezugspreis, nie während das Auto unterwegs ist.
 */
internal fun DemoPlant.chargePlanJson(departure: Departure?, socNow: Double, now: Instant): JsonObject {
    val leaving = departure?.at
    val target = departure?.targetPct ?: state.evMinSocPct
    val horizon = listOfNotNull(now.plusSeconds(86_400), leaving?.plusSeconds(3600)).max()
    val days = max(2, ceil(secondsBetween(now, horizon) / 86_400).toInt() + 1)
    val slots = dayRuns(world.dayContaining(now), days)
        .flatMap { run -> run.slots.map { run.day to it } }
        .filter { (_, s) -> s.end > now && s.start < horizon }
    fun away(i: Int) = slots[i].let { (day, s) -> world.evAway(day, day.hourOf(s.start.plusSeconds(1))) }

    val power = DoubleArray(slots.size)
    var need = max(0.0, target - socNow) / 100 * DemoWorld.EV_BATTERY_KWH
    fun add(i: Int, upToKw: Double) {
        // Die laufende Viertelstunde zählt ganz, wie auf der Box.
        val extra = min(max(0.0, upToKw - power[i]), need * 4)
        power[i] += extra
        need -= extra / 4
    }
    val usable = slots.indices.filter { !away(it) && (leaving == null || slots[it].second.end <= leaving) }
    for (i in usable) if (need > 0.01 && slots[i].second.evKw > 0) add(i, slots[i].second.evKw)
    for (i in usable.sortedBy { slots[it].second.importCt }) if (need > 0.01) add(i, EV_MAX_POWER_W / 1000)

    class Window(val start: Instant, var end: Instant, var maxW: Double, var wh: Double)
    val windows = ArrayList<Window>()
    var level = socNow
    var wh = 0.0
    var atDeparture: Double? = null
    var reached: Instant? = null
    val rows = slots.mapIndexed { i, (_, s) ->
        val w = rounded(power[i] * 1000)
        val shown = rounded(level * 10) / 10
        if (leaving != null && s.start <= leaving && leaving < s.end) atDeparture = shown
        if (leaving == null || s.start < leaving) {
            wh += w / 4
            if (reached == null && shown >= target) reached = s.start
            val last = windows.lastOrNull()
            when {
                w <= 0 -> Unit
                last != null && last.end == s.start -> {
                    last.end = s.end
                    last.maxW = max(last.maxW, w)
                    last.wh += w / 4
                }
                else -> windows += Window(s.start, s.end, w, w / 4)
            }
        }
        val row = jsonOf("ts" to isoMillis(s.start), "powerW" to num(w), "socPct" to num(level, 1))
        level = min(100.0, level + w / 4000 / DemoWorld.EV_BATTERY_KWH * 100)
        if (away(i)) {
            val quarters = (DemoWorld.EV_AWAY_UNTIL - DemoWorld.EV_AWAY_FROM) * 4
            level = max(0.0, level - DemoWorld.EV_TRIP_PCT / quarters)
        }
        row
    }
    return jsonOf(
        "hasEv" to true, "slotMinutes" to 15, "generatedAt" to isoMillis(lastPlanRun(now)), "slots" to rows,
        "energyKwh" to num(wh / 1000, 1), "socAtDeparture" to atDeparture?.let { num(it, 1) },
        "targetReachedAt" to reached?.let(::isoMillis),
        "windows" to windows.map {
            jsonOf(
                "start" to isoMillis(it.start), "end" to isoMillis(it.end),
                "maxW" to num(it.maxW), "kwh" to num(it.wh / 1000, 1),
            )
        },
    )
}

// ── Arbeitspreis und Direktvermarktung ──────────────────────────────────────

private fun cents(euro: Double): Double = rounded(euro * 100) / 100

/**
 * Kennzahlen des Netzbezugs wie history-tariff.js finalizeTariffRow. Die Demo hat durchgehend
 * den dynamischen Tarif, ohne geschätzte Preise.
 */
internal fun tariffKpis(t: DemoTotals): Map<String, Any?> {
    fun ct(sumCt: Double) = if (t.importKwh > 0) num(sumCt / t.importKwh, 2) else null
    val slots = num(t.hours * 4)
    val importKwh = num(t.importKwh, 2)
    val actual = cents(t.costEur)
    val fixed = cents(t.importKwh * DemoPlant.COMPARE_FIXED_CT / 100)
    val average = ct(t.costEur * 100)
    return mapOf(
        "userImportPriceWeightedCtKwh" to average, "userImportPriceWeightKwh" to importKwh,
        "importPricedCostEur" to num(actual, 2),
        "variableTariffSlotCount" to slots, "variablePriceSlotCount" to slots, "fixedCompareSources" to emptyList<Any>(),
        "tariff" to jsonOf(
            "excludeEstimated" to false, "variableSlots" to slots, "pricedSlots" to slots, "unpricedSlots" to 0,
            "estimatedSlots" to 0, "estimatedImportKwh" to 0,
            "estimatedSharePct" to if (t.importKwh > 0) 0 else null,
            "importKwh" to importKwh, "importCostEur" to num(actual, 2), "avgImportCtKwh" to average,
            "avgSlotCtKwh" to if (t.hours > 0) num(t.importPriceHours / t.hours, 2) else null,
            "avgSpotWeightedCtKwh" to ct(t.spotImportCt),
            "fixedCompare" to if (rounded(t.hours * 4) <= 0) null else jsonOf(
                "slots" to slots, "importKwh" to importKwh,
                "ctKwh" to if (t.importKwh > 0) DemoPlant.COMPARE_FIXED_CT else null,
                "actualEur" to num(actual, 2), "fixedEur" to num(fixed, 2), "savingsEur" to num(fixed - actual, 2),
                "withoutP14a" to null,
            ),
            "p14a" to null,
            "baseFee" to jsonOf("eur" to num(t.feeEur, 2), "days" to t.feeDays, "missingDays" to 0),
            "allCostWithFeeEur" to if (t.feeDays > 0) num(t.costEur + t.feeEur, 2) else null,
        ),
    )
}

private val DemoTotals.solarRevenueEur: Double get() = revenueEur - batteryRevenueEur

/** Marktprämie eines Monats: anzulegender Wert minus Marktwert Solar, auf die Einspeisung vom Dach. */
internal fun premiumEur(t: DemoTotals): Double {
    if (t.solarToGridKwh <= 0.01) return 0.0
    val marketValueCt = t.solarRevenueEur / t.solarToGridKwh * 100
    return max(0.0, DemoPlant.APPLICABLE_VALUE_CT - marketValueCt) * t.solarToGridKwh / 100
}

/** Direktvermarktung: Börsenerlös plus Prämie, daneben die feste Vergütung, die es sonst gäbe. */
internal fun marketingKpis(t: DemoTotals, premiumEur: Double): Map<String, Any?> {
    if (t.exportKwh <= 0.01 || t.solarToGridKwh <= 0.01) return emptyMap()
    val total = t.revenueEur + premiumEur
    val fixed = t.solarToGridKwh * DemoPlant.FIXED_FEED_IN_CT / 100
    return mapOf(
        "dvRevenueEur" to num(total, 4), "dvRevenueCtKwh" to num(total / t.exportKwh * 100, 2),
        "marketPremiumEur" to num(premiumEur, 4),
        "marketPremiumCtKwh" to num(premiumEur / t.solarToGridKwh * 100, 2),
        "periodMarketValueCtKwh" to num(t.solarRevenueEur / t.solarToGridKwh * 100, 2),
        "weightedApplicableValueCtKwh" to num(DemoPlant.APPLICABLE_VALUE_CT, 2),
        "hypSurplusFeedInEur" to num(fixed, 4), "dvExcessEur" to num(total - fixed, 4),
    )
}
