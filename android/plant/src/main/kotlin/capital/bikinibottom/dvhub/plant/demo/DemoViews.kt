// DemoViews.kt: Daten der Demo für die neuen Ansichten (ios/docs/ANSICHTEN.md): Ladeplan,
// Arbeitspreis, Bezugspreis-Prognose und geschätzte Preise im EOS-Plan, in der Form der Box.
//
// VORLÄUFIG: Der iOS-Zweig hat seine Demo dafür noch nicht erweitert. Sobald er es tut, wird
// diese Datei an ihn angeglichen. Alles ist aus der Beispielanlage abgeleitet und passt deshalb
// zu Leitstand, Historie, Fahrplan und Markt.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.plant.rounded
import kotlinx.serialization.json.JsonObject
import java.time.Instant

// ── Preise ──────────────────────────────────────────────────────────────────

/** Ende der festen Börsenpreise: Die Box kennt heute und morgen. */
internal fun DemoPlant.realPricesUntil(now: Instant): Instant =
    world.dayAfter(world.dayContaining(now)).end

/** Wie price-outlook.js buildPriceOutlookPayload. */
internal fun DemoPlant.priceOutlookJson(now: Instant): JsonObject {
    val market = DemoMarket(world)
    val realUntil = realPricesUntil(now)
    val hours = market.hourForecasts(now).filter { it.at >= realUntil }
    val issuedAt = isoMillis(market.issuedAt(now))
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

private const val PLAN_DAYS = 4
private const val HORIZON_SECONDS = 24 * 3600L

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

/** Ladung laut Fahrplan, zusammengefasst wie ev-departure.js summarizeEvPlan. */
internal fun DemoPlant.chargePlanJson(departure: Departure?, now: Instant): JsonObject {
    val leaving = departure?.at
    val horizon = listOfNotNull(now.plusSeconds(HORIZON_SECONDS), leaving?.plusSeconds(3600)).max()
    val slots = dayRuns(world.dayContaining(now), PLAN_DAYS).flatMap { it.slots }
        .filter { it.end > now && it.start < horizon }
    fun soc(slot: DemoSlot): Double = rounded(plannedCarSoc(slot.start))

    val before = slots.filter { leaving == null || it.start < leaving }
    val windows = before.filter { it.evKw > 0 }.fold(emptyList<List<DemoSlot>>()) { done, slot ->
        val last = done.lastOrNull()
        if (last != null && last.last().end == slot.start) done.dropLast(1) + listOf(last + slot)
        else done + listOf(listOf(slot))
    }
    fun energyKwh(part: List<DemoSlot>) = num(part.sumOf { it.evKw * it.hours }, 1)
    return jsonOf(
        "hasEv" to true,
        "slotMinutes" to 15,
        "slots" to slots.map {
            jsonOf("ts" to isoMillis(it.start), "powerW" to num(it.evKw * 1000), "socPct" to soc(it))
        },
        "energyKwh" to energyKwh(before),
        "socAtDeparture" to slots.firstOrNull { leaving != null && it.start <= leaving && leaving < it.end }?.let(::soc),
        "targetReachedAt" to before.firstOrNull { departure != null && soc(it) >= departure.targetPct }
            ?.let { isoMillis(it.start) },
        "windows" to windows.map { part ->
            jsonOf(
                "start" to isoMillis(part.first().start), "end" to isoMillis(part.last().end),
                "maxW" to num(part.maxOf { it.evKw } * 1000), "kwh" to energyKwh(part),
            )
        },
    )
}

private fun DemoPlant.plannedCarSoc(at: Instant): Double {
    val day = world.dayContaining(at)
    val planned = world.evSocPct(day, day.hourOf(at), world.dayAfter(day, -1), state.evMinSocPct)
    return (planned + extraPct(at)).coerceAtMost(100.0)
}

// ── Arbeitspreis ────────────────────────────────────────────────────────────

/** Vergleichs-Festpreis der Demo (ct/kWh brutto). */
private const val COMPARE_CT = 29.9

/** Kennzahlen des Netzbezugs wie history-tariff.js finalizeTariffRow. Die Demo hat nur einen dynamischen Tarif. */
internal fun tariffKpis(t: DemoTotals): Map<String, Any?> {
    val slots = t.slotCount
    val importKwh = num(t.importKwh, 2)
    val costEur = rounded(t.costEur * 100) / 100
    val fixedEur = rounded(t.importKwh * COMPARE_CT) / 100
    val averageCt = if (t.importKwh > 0) num(t.costEur / t.importKwh * 100, 2) else null
    return mapOf(
        "userImportPriceWeightKwh" to importKwh,
        "importPricedCostEur" to costEur,
        "userImportPriceWeightedCtKwh" to averageCt,
        // Die Beispielanlage bekommt keine Marktprämie.
        "marketPremiumEur" to null,
        "variableTariffSlotCount" to slots,
        "variablePriceSlotCount" to slots,
        "tariff" to jsonOf(
            "excludeEstimated" to false,
            "variableSlots" to slots, "unpricedSlots" to 0, "pricedSlots" to slots,
            "estimatedSlots" to 0, "estimatedImportKwh" to 0,
            "estimatedSharePct" to if (t.importKwh > 0) 0 else null,
            "importKwh" to importKwh, "importCostEur" to costEur,
            "avgImportCtKwh" to averageCt,
            "avgSlotCtKwh" to t.meanSpotCt?.let(DemoWorld::importCt),
            "fixedCompare" to if (slots == 0) null else jsonOf(
                "slots" to slots, "importKwh" to importKwh,
                "ctKwh" to if (t.importKwh > 0) COMPARE_CT else null,
                "actualEur" to costEur, "fixedEur" to fixedEur,
                "savingsEur" to rounded((fixedEur - costEur) * 100) / 100,
            ),
            "p14a" to null, "baseFee" to null, "allCostWithFeeEur" to null,
        ),
    )
}
