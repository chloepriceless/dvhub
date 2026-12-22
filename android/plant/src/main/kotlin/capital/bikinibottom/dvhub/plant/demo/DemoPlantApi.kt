// DemoPlantApi.kt: die Demo-Anlage antwortet wie eine DVhub-Box. Wie DemoPlant+API.swift.
//
// Dieselben Pfade und dieselbe Form wie die Box (dvhub/routes-api.js, Vorbild der Antworten:
// ios/interop/harness.mjs). Schreibanfragen ändern nur den Zustand der Demo. Geprüft wird wie
// auf der Box, damit auch Ablehnungen zu sehen sind.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.MailboxItem
import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import capital.bikinibottom.dvhub.plant.epochSeconds
import capital.bikinibottom.dvhub.plant.localDate
import capital.bikinibottom.dvhub.plant.parseDateKey
import capital.bikinibottom.dvhub.plant.rounded
import capital.bikinibottom.dvhub.plant.secondsBetween
import capital.bikinibottom.dvhub.plant.startIn
import capital.bikinibottom.dvhub.plant.twoDigits
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import java.net.URLDecoder
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneOffset
import java.time.format.DateTimeFormatter
import java.time.temporal.TemporalAdjusters
import java.util.Locale
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.pow
import kotlin.math.sin

// ── Helfer ──────────────────────────────────────────────────────────────────

private val isoFormat =
    DateTimeFormatter.ofPattern("uuuu-MM-dd'T'HH:mm:ss.SSS'Z'", Locale.ROOT).withZone(ZoneOffset.UTC)

/** „2026-11-24T09:00:00.000Z“, immer mit drei Nachkommastellen wie auf der Box. */
internal fun isoMillis(at: Instant): String = isoFormat.format(at)

/** Zahl mit `digits` Nachkommastellen. */
internal fun num(value: Double, digits: Int = 0): JsonElement {
    if (!value.isFinite()) return JsonNull
    val scale = 10.0.pow(digits)
    return json(rounded(value * scale) / scale)
}

/** Ablehnung einer Anfrage mit dem Fehlertext der Box. */
internal class Rejection(val error: String, val status: Int = 400) : Exception(error)

internal fun reject(error: String, status: Int = 400): Nothing = throw Rejection(error, status)

private fun queryOf(path: String): Map<String, String> {
    // Ein „+“ bleibt ein „+“ (Zeitzonen), anders als in Formularen.
    fun decoded(text: String): String = try {
        URLDecoder.decode(text.replace("+", "%2B"), "UTF-8")
    } catch (_: IllegalArgumentException) {
        text
    }
    val out = HashMap<String, String>()
    for (item in path.substringAfter('?', "").split('&')) {
        val name = decoded(item.substringBefore('='))
        if (name !in out) out[name] = decoded(item.substringAfter('=', ""))
    }
    return out
}

// ── Einstieg ────────────────────────────────────────────────────────────────

internal fun DemoPlant.demoResponse(method: String, path: String, body: JsonElement?, now: Instant): LinkResponse {
    val query = queryOf(path)
    return try {
        val answer = when (method.uppercase(Locale.ROOT) to path.substringBefore('?')) {
            "GET" to "/api/status" -> statusJson(now)
            "GET" to "/api/telemetry/series" -> seriesJson(query, now)
            "GET" to "/api/history/summary" -> historyJson(query, now)
            "GET" to "/api/eos/plan" -> eosPlanJson(query, now)
            "GET" to "/api/price/outlook" -> priceOutlookJson(now)
            "GET" to "/api/costs" -> jsonOf("ok" to true, "netEur" to num(live(now).today.netEur, 2))
            "GET" to "/api/schedule" -> scheduleJson(now)
            "GET" to "/api/schedule/automation/config" -> automationJson()
            "GET" to "/api/ev" -> evJson(now)
            "GET" to "/api/integrations/health" -> healthJson(now)
            "GET" to "/api/integrations/dataflow" -> dataflowJson(now)
            "GET" to "/api/eos/status" -> eosStatusJson(now)
            "GET" to "/api/vpn/status" -> vpnJson(now)
            "GET" to "/api/devices" -> devicesJson(now)
            "GET" to "/api/victron/devices" -> victronDevicesJson(now)
            "GET" to "/api/feed-in-cap/status" -> feedInCapJson()
            "GET" to "/api/storage/status" -> storageJson(now)
            "GET" to "/api/mobile-link/integrations" -> setupJson(now)
            "POST" to "/api/control/stop" -> emergencyStop(true, now)
            "POST" to "/api/control/resume" -> emergencyStop(false, now)
            "POST" to "/api/schedule/rules" -> setRules(body)
            "POST" to "/api/schedule/rules/toggle" -> toggleRules(body, now)
            "POST" to "/api/schedule/config" -> setScheduleConfig(body, now)
            "POST" to "/api/schedule/automation/config" -> setAutomation(body)
            "POST" to "/api/schedule/automation/replan" -> replan(now)
            "POST" to "/api/ev" -> changeEv(body, now)
            "POST" to "/api/ev/override" -> setOverride(body, now)
            "DELETE" to "/api/ev/override" -> clearOverride(now)
            else -> reject("not_found", 404)
        }
        LinkResponse(200, answer)
    } catch (e: Rejection) {
        LinkResponse(e.status, jsonOf("ok" to false, "error" to e.error))
    }
}

// ── Status ──────────────────────────────────────────────────────────────────

internal fun DemoPlant.compactJson(l: DemoPlant.Live): JsonObject = jsonOf(
    "ts" to isoMillis(l.at),
    "soc" to num(l.soc, 1),
    "batteryPowerW" to num(l.batteryW),
    "pvTotalW" to num(l.pvW),
    "gridSetpointW" to num(l.gridSetpointW),
    "gridImportW" to num(l.gridImportW),
    "gridExportW" to num(l.gridExportW),
    "loadW" to num(l.loadW),
    "minSocPct" to num(DemoPlant.MIN_SOC_PCT),
    "alarmsActive" to 0, "alarmsSeverity" to 0, "alarmsStale" to false,
    "emergencyStop" to state.emergencyStop,
    "telemetryFrozen" to false,
    "todayNetEur" to num(l.today.netEur, 2),
    "todayRevenueEur" to num(l.today.revenueEur, 2),
    "todayCostEur" to num(l.today.costEur, 2),
    "version" to DemoPlant.VERSION,
    "controls" to jsonOf(
        "dv" to jsonOf("curtailed" to false, "limitPct" to null),
        "negativePrice" to jsonOf("protection" to true, "active" to l.negativePriceActive),
        "feedInLimit" to jsonOf("limitW" to num(DemoPlant.FEED_IN_LIMIT_W), "blocked" to false),
        "p14a" to jsonOf("active" to false, "limitW" to null),
    ),
)

private class PriceSlot(val start: Instant, val ct: Double)

private fun DemoPlant.statusJson(now: Instant): JsonObject {
    val l = live(now)
    val today = world.dayContaining(now)
    val tomorrow = world.dayAfter(today)
    val (todaySlots, tomorrowSlots) = listOf(today, tomorrow).map { day ->
        // Uhrzeit an der Wand, damit die Preise auch an Tagen mit Zeitumstellung zu Plan und Markt passen.
        (0 until day.slotCount).map { i -> day.slotStart(i).let { PriceSlot(it, world.spotCt(day, day.hourOf(it))) } }
    }
    val slots = todaySlots + tomorrowSlots
    fun comparison(s: PriceSlot) = jsonOf(
        "ts" to s.start.toEpochMilli(),
        "exportPriceCtKwh" to num(s.ct, 2),
        "importPriceCtKwh" to num(DemoWorld.importCt(s.ct), 2),
    )

    val gridW = l.gridImportW - l.gridExportW
    val third = gridW / 3
    val acPv = l.pvW * 0.4
    val t = now.epochSeconds
    val nowMs = now.toEpochMilli()
    return jsonOf(
        "ok" to true, "demo" to true, "now" to nowMs, "timeZone" to world.zone.id,
        "victron" to jsonOf(
            "updatedAt" to nowMs, "connected" to true, "soc" to num(l.soc, 1), "batteryPowerW" to num(l.batteryW),
            "pvPowerW" to num(l.pvW - acPv), "pvAcW" to num(acPv), "pvTotalW" to num(l.pvW),
            "acPvL1W" to num(acPv * 0.34), "acPvL2W" to num(acPv * 0.33), "acPvL3W" to num(acPv * 0.33),
            "gridSetpointW" to num(l.gridSetpointW), "maxDischargeW" to -1, "minSocPct" to num(DemoPlant.MIN_SOC_PCT),
            "gridImportW" to num(l.gridImportW), "gridExportW" to num(l.gridExportW),
            "selfConsumptionW" to num(l.loadW),
            "batteryChargeW" to num(max(0.0, l.batteryW)), "batteryDischargeW" to num(max(0.0, -l.batteryW)),
            "solarDirectUseW" to num(l.solarToHomeW), "solarToBatteryW" to num(l.solarToBatteryW),
            "solarToGridW" to num(l.solarToGridW),
            "gridDirectUseW" to num(l.gridToHomeW), "gridToBatteryW" to num(l.gridToBatteryW),
            "batteryDirectUseW" to num(l.batteryToHomeW), "batteryToGridW" to num(l.batteryToGridW),
        ),
        "meter" to jsonOf(
            "ok" to true, "updatedAt" to nowMs,
            "grid_l1_w" to num(third * 1.12), "grid_l2_w" to num(third * 0.94), "grid_l3_w" to num(third * 0.94),
            "grid_total_w" to num(gridW), "semantics" to jsonOf("positiveMeans" to "grid_import"),
        ),
        "gridVoltage" to jsonOf(
            "ok" to true,
            "l1" to num(231.2 + 0.9 * sin(t / 41), 1),
            "l2" to num(229.9 + 0.8 * sin(t / 53 + 1), 1),
            "l3" to num(232.0 + 0.9 * sin(t / 47 + 2), 1),
            "frequencyHz" to num(50 + 0.015 * sin(t / 19), 2),
            "updatedAt" to nowMs, "source" to "meter",
        ),
        "costs" to jsonOf(
            "day" to today.date.toString(),
            "importKwh" to num(l.today.importKwh, 2), "exportKwh" to num(l.today.exportKwh, 2),
            "costEur" to num(l.today.costEur, 2), "revenueEur" to num(l.today.revenueEur, 2),
            "netEur" to num(l.today.netEur, 2),
            "priceNowCtKwh" to num(l.spotCt, 2), "userImportPriceNowCtKwh" to num(l.importCt, 2),
        ),
        "userEnergyPricing" to jsonOf(
            "configured" to true, "mode" to "dynamic", "usesParagraph14aModule3" to false,
            "dynamicComponents" to jsonOf(
                "energyMarkupCtKwh" to DemoWorld.MARKUP_CT, "gridChargesCtKwh" to DemoWorld.GRID_CHARGES_CT,
                "leviesAndFeesCtKwh" to DemoWorld.LEVIES_CT, "vatPct" to DemoWorld.VAT_PCT,
            ),
            "costs" to jsonOf(
                "pvCtKwh" to DemoPlant.PV_COST_CT, "batteryBaseCtKwh" to 2, "batteryLossMarkupPct" to 20,
                "batteryEffectiveCtKwh" to DemoPlant.BATTERY_COST_CT,
            ),
            "current" to slots.lastOrNull { it.start <= now }?.let(::comparison),
            "slots" to slots.map(::comparison),
        ),
        "epex" to jsonOf(
            "ok" to true, "bzn" to "DE-LU", "date" to today.date.toString(), "nextDate" to tomorrow.date.toString(),
            "updatedAt" to now.minusSeconds(1500).toEpochMilli(), "activeSource" to "dvhub.online",
            "data" to slots.map {
                jsonOf(
                    "ts" to it.start.toEpochMilli(), "day" to it.start.localDate(world.zone).toString(),
                    "eur_mwh" to num(it.ct * 10, 1), "ct_kwh" to num(it.ct, 2),
                )
            },
            "summary" to jsonOf(
                "todayMin" to num(todaySlots.minOf { it.ct } * 10, 1),
                "todayMax" to num(todaySlots.maxOf { it.ct } * 10, 1),
                "tomorrowMin" to num(tomorrowSlots.minOf { it.ct } * 10, 1),
                "tomorrowMax" to num(tomorrowSlots.maxOf { it.ct } * 10, 1),
                "hasFutureNegative" to slots.any { it.ct < 0 && it.start.plusSeconds(900) > now },
            ),
        ),
        "schedule" to scheduleJson(now),
        "emergencyStop" to jsonOf(
            "active" to state.emergencyStop, "pausedAt" to state.emergencyStopSince?.toEpochMilli(), "reason" to null,
        ),
        "victronAlarms" to jsonOf(
            "configured" to true, "active" to emptyList<Any>(), "updatedAt" to isoMillis(now.minusSeconds(2)),
            "ageMs" to 2000, "stale" to false, "severity" to 0,
        ),
        "systemWarnings" to emptyList<Any>(),
        "runtime" to jsonOf("ready" to true, "busy" to false, "mode" to "worker"),
        "telemetry" to jsonOf("enabled" to true, "ok" to true, "lastWriteAt" to now.minusSeconds(4).toEpochMilli()),
    )
}

// ── Verlauf (/api/telemetry/series) ─────────────────────────────────────────

private const val MAX_SERIES_DAYS = 8

private fun DemoPlant.seriesJson(query: Map<String, String>, now: Instant): JsonObject {
    val keys = (query["keys"] ?: "battery_soc_pct").split(',').filter { it.isNotEmpty() }
    val today = world.dayContaining(now)
    val start = parseIsoInstant(query["start"]) ?: today.start
    val end = parseIsoInstant(query["end"]) ?: today.end
    val rows = generateSequence(world.dayContaining(start)) { world.dayAfter(it) }
        .takeWhile { it.start < end && it.start <= now }
        .take(MAX_SERIES_DAYS)
        .flatMap { dayRun(it).slots }
        .filter { it.start >= start && it.start < end && it.start <= now }
        .flatMap { slot -> keys.asSequence().mapNotNull { seriesRow(it, slot) } }
        .toList()
    return jsonOf(
        "ok" to true, "keys" to keys, "start" to isoMillis(start), "end" to isoMillis(end),
        "total" to rows.size, "data" to rows,
    )
}

private fun seriesRow(key: String, slot: DemoSlot): JsonObject? {
    val value = when (key) {
        "pv_total_w" -> slot.pvKw * 1000
        "load_power_w", "self_consumption_w" -> slot.loadKw * 1000
        "grid_import_w" -> slot.flow.importKw * 1000
        "grid_export_w" -> slot.flow.exportKw * 1000
        "battery_power_w" -> slot.flow.batteryKw * 1000
        "battery_soc_pct" -> slot.socStart
        else -> return null
    }
    val percent = key.endsWith("pct")
    return jsonOf(
        "key" to key, "ts" to isoMillis(slot.start), "value" to num(value, if (percent) 1 else 0),
        "unit" to (if (percent) "%" else "W"), "resolution" to 900,
    )
}

// ── Historie (/api/history/summary) ─────────────────────────────────────────

private fun kpis(t: DemoTotals): Map<String, Any?> = buildMap {
    put("pvKwh", num(t.pvKwh, 3))
    put("loadKwh", num(t.loadKwh, 3))
    put("importKwh", num(t.importKwh, 3))
    put("exportKwh", num(t.exportKwh, 3))
    put("solarDirectUseKwh", num(t.solarToHomeKwh, 3))
    put("solarToBatteryKwh", num(t.solarToBatteryKwh, 3))
    put("solarToGridKwh", num(t.solarToGridKwh, 3))
    put("gridDirectUseKwh", num(t.gridToHomeKwh, 3))
    put("gridShareKwh", num(t.gridToHomeKwh, 3))
    put("gridToBatteryKwh", num(t.gridToBatteryKwh, 3))
    put("batteryDirectUseKwh", num(t.batteryToHomeKwh, 3))
    put("batteryToGridKwh", num(t.batteryToGridKwh, 3))
    put("batteryChargeKwh", num(t.batteryChargeKwh, 3))
    put("batteryDischargeKwh", num(t.batteryDischargeKwh, 3))
    put("exportRevenueEur", num(t.revenueEur, 4))
    put("gridCostEur", num(t.costEur, 4))
    put("avoidedImportGrossEur", num(t.avoidedEur, 4))
    // `netEur` der Box zieht auch die Gestehungskosten ab (selfConsumptionCostEur).
    val afterCosts = t.netEur - t.pvCostEur - t.batteryCostEur
    put("netEur", num(afterCosts, 4))
    put("pvCostEur", num(t.pvCostEur, 4))
    put("batteryCostEur", num(t.batteryCostEur, 4))
    put("selfConsumptionCostEur", num(t.costEur + t.pvCostEur + t.batteryCostEur, 4))
    put("avoidedImportPvGrossEur", num(t.avoidedPvEur, 4))
    put("avoidedImportBatteryGrossEur", num(t.avoidedEur - t.avoidedPvEur, 4))
    put("grossReturnEur", num(afterCosts + t.avoidedEur, 4))
    put("pvShareKwh", num(t.solarToHomeKwh, 3))
    put("batteryShareKwh", num(t.batteryToHomeKwh, 3))
    putAll(tariffKpis(t))
    put("exportPvRevenueEur", num(t.revenueEur - t.batteryRevenueEur, 4))
    put("exportBatteryRevenueEur", num(t.batteryRevenueEur, 4))
    put("curtailedPvKwh", num(t.curtailedKwh, 3))
    put("negPriceQuarterHourCount", num(t.negativeSlots, 2))
    put("cycles", num(t.batteryDischargeKwh / DemoPlant.BATTERY_KWH, 2))
    put("pvFullLoadHours", num(t.pvKwh / DemoPlant.KWP, 1))
    t.meanSpotCt?.let { put("avgSpotPriceCtKwh", num(it, 2)) }
    if (t.solarToGridKwh > 0.01) {
        put("exportPvCtKwh", num((t.revenueEur - t.batteryRevenueEur) / t.solarToGridKwh * 100, 2))
    }
}

private fun DemoPlant.historyJson(query: Map<String, String>, now: Instant): JsonObject {
    val view = query["view"] ?: "day"
    val date = query["date"] ?: now.localDate(world.zone).toString()
    val anchor = parseDateKey(date)?.takeIf { date.length == 10 } ?: reject("invalid date")
    val (first, end) = when (view) {
        "day" -> anchor to anchor.plusDays(1)
        "week" -> anchor.minusDays(anchor.dayOfWeek.value - 1L).let { it to it.plusWeeks(1) }
        "month" -> anchor.withDayOfMonth(1).let { it to it.plusMonths(1) }
        "year" -> anchor.with(TemporalAdjusters.firstDayOfYear()).let { it to it.plusYears(1) }
        else -> reject("invalid view")
    }
    val days = generateSequence(first) { it.plusDays(1) }
        .takeWhile { it < end && it.startIn(world.zone) <= now }
        // Wie die Box: Monatsgebühr durch die Tage des Monats, je angefangenem Tag einmal.
        .map { date ->
            val fee = DemoPlant.BASE_FEE_EUR_MONTH / date.lengthOfMonth()
            date to totals(dayRun(world.dayOf(date)), now)
                .let { if (view == "day") it else it.copy(feeEur = fee, feeDays = 1) }
        }
        .toList()

    fun sum(part: List<Pair<LocalDate, DemoTotals>>) = part.fold(DemoTotals()) { total, (_, t) -> total + t }
    fun row(key: String, label: String, totals: DemoTotals) = json(kpis(totals) + mapOf("key" to key, "label" to label))

    val rows = when (view) {
        "week", "month" -> days.map { (date, t) ->
            row(date.toString(), "${twoDigits(date.dayOfMonth)}.${twoDigits(date.monthValue)}.", t)
        }
        "year" -> days.groupBy { (date, _) -> date.monthValue }.map { (month, part) ->
            val total = sum(part)
            json(
                row("${anchor.year}-${twoDigits(month)}", "${twoDigits(month)}/${anchor.year}", total) as JsonObject +
                    ("marketPremiumEur" to num(premiumEur(total), 4)),
            )
        }
        else -> emptyList()
    }
    val total = sum(days)
    // Die Marktprämie kennt die Box nur für Monat und Jahr.
    val premium = when (view) {
        "month" -> premiumEur(total)
        "year" -> days.groupBy { (date, _) -> date.monthValue }.values.sumOf { premiumEur(sum(it)) }
        else -> null
    }
    // Den Speicherunterschied nennt sie nur für den ganzen Zeitraum, nicht je Zeile.
    val summary = kpis(total) + ("batteryStoredDeltaKwh" to num(total.storedDeltaKwh, 3)) +
        premium?.let { marketingKpis(total, it) }.orEmpty()
    return jsonOf(
        "view" to view, "date" to anchor.toString(),
        "range" to jsonOf(
            "startDate" to first.toString(), "endDateExclusive" to end.toString(),
            "start" to isoMillis(first.startIn(world.zone)), "end" to isoMillis(end.startIn(world.zone)),
        ),
        "kpis" to summary,
        "series" to jsonOf("financial" to emptyList<Any>(), "energy" to emptyList<Any>(), "prices" to emptyList<Any>()),
        "charts" to (if (view == "day") dayCharts(dayRun(world.dayOf(anchor)), now) else emptyMap<String, Any>()),
        "rows" to rows, "slots" to emptyList<Any>(),
        "meta" to jsonOf("demo" to true, "unresolved" to jsonOf("slotCount" to num(total.hours * 4))),
    )
}

private fun DemoPlant.dayCharts(run: DemoDayRun, now: Instant): JsonObject {
    // Die laufende Viertelstunde zählt, soweit sie vergangen ist.
    val past = run.slots.takeWhile { it.start < now }.map { it to elapsedShare(it, now) }
    return jsonOf(
        "dayEnergyLines" to past.map { (s, share) ->
            jsonOf(
                "ts" to isoMillis(s.start),
                "pvKwh" to num(s.pvKwh * share, 4), "loadKwh" to num(s.loadKwh * share, 4),
                "importKwh" to num(s.importKwh * share, 4), "exportKwh" to num(s.exportKwh * share, 4),
                "solarDirectUseKwh" to num(s.solarToHomeKwh * share, 4),
                "solarToBatteryKwh" to num(s.solarToBatteryKwh * share, 4),
                "solarToGridKwh" to num(s.solarToGridKwh * share, 4),
                "batteryDirectUseKwh" to num(s.batteryToHomeKwh * share, 4),
                "batteryToGridKwh" to num(s.batteryToGridKwh * share, 4),
                "gridDirectUseKwh" to num(s.gridToHomeKwh * share, 4),
                "gridToBatteryKwh" to num(s.gridToBatteryKwh * share, 4),
                "estimated" to false, "incomplete" to (share < 1),
            )
        },
        "dayFinancialLines" to past.map { (s, share) ->
            val pvCost = s.solarToHomeKwh * DemoPlant.PV_COST_CT / 100
            val batteryCost = s.batteryToHomeKwh * DemoPlant.BATTERY_COST_CT / 100
            val avoidedPv = s.solarToHomeKwh * s.importCt / 100
            jsonOf(
                "ts" to isoMillis(s.start), "gridCostEur" to num(s.costEur * share, 4),
                "exportRevenueEur" to num(s.revenueEur * share, 4),
                "pvCostEur" to num(pvCost * share, 4), "batteryCostEur" to num(batteryCost * share, 4),
                "avoidedImportGrossEur" to num(s.avoidedEur * share, 4),
                "avoidedImportPvGrossEur" to num(avoidedPv * share, 4),
                "avoidedImportBatteryGrossEur" to num((s.avoidedEur - avoidedPv) * share, 4),
                "netEur" to num((s.revenueEur - s.costEur - pvCost - batteryCost) * share, 4),
            )
        },
        "dayPriceLines" to past.map { (s, _) ->
            jsonOf(
                "ts" to isoMillis(s.start), "marketPriceCtKwh" to num(s.spotCt, 2),
                "userImportPriceCtKwh" to num(s.importCt, 2),
            )
        },
    )
}

// ── EOS-Plan ────────────────────────────────────────────────────────────────

private fun planLabel(s: DemoSlot): String? = when (s.mode) {
    is DemoMode.GridCharge -> tr("Akku aus dem Netz laden")
    is DemoMode.FeedIn -> tr("Akku ins Netz entladen")
    DemoMode.Own, DemoMode.Sell -> when {
        s.evKw > 0 -> tr("E-Auto laden")
        s.exportBlocked && s.flow.curtailed > 0.02 -> tr("Einspeisung aussetzen (negativer Preis)")
        else -> null
    }
}

/** Art der Vorgabe wie auf der Box (`zeitplanAction`). */
private fun planAction(s: DemoSlot): String? = when (s.mode) {
    is DemoMode.GridCharge -> "grid_charge"
    is DemoMode.FeedIn -> "battery_export"
    DemoMode.Own, DemoMode.Sell -> if (planLabel(s) == null) "hold" else null
}

private fun DemoPlant.eosPlanJson(query: Map<String, String>, now: Instant): JsonObject {
    val limit = (query["rows"]?.toIntOrNull() ?: 192).coerceIn(1, 384)
    val estimatedFrom = realPricesUntil(now)
    val slots = dayRuns(world.dayContaining(now), 4).flatMap { it.slots }.filter { it.end > now }.take(limit)
    val rows = slots.map { s ->
        jsonOf(
            "ts_utc" to isoMillis(s.start), "socPct" to num(s.socStart),
            "pvWh" to num(s.pvKwh * 1000), "loadWh" to num(s.loadKwh * 1000),
            "gridFeedinWh" to num(s.exportKwh * 1000), "gridConsumptionWh" to num(s.importKwh * 1000),
            // Der Preis im Plan ist der Bezugspreis.
            "priceCtKwh" to num(s.importCt, 2), "zeitplanLabel" to planLabel(s), "zeitplanAction" to planAction(s),
        ) + if (s.start >= estimatedFrom) mapOf("priceEstimated" to json(true), "priceSource" to json("residual_load")) else emptyMap()
    }
    val computedAt = isoMillis(lastPlanRun(now))
    val reachesForecast = slots.lastOrNull()?.let { it.start >= estimatedFrom } == true
    return jsonOf(
        "ok" to true, "available" to true, "reason" to null,
        "output" to jsonOf(
            "slotMinutes" to 15, "generatedAt" to computedAt, "rows" to rows,
            "truncated" to false, "totalCount" to rows.size,
        ),
        "plan" to jsonOf("fetchedAt" to computedAt, "current" to true),
        "control" to if (!reachesForecast) null else jsonOf("reason" to "price_forecast", "estimatedFrom" to isoMillis(estimatedFrom)),
    )
}

/** EOS rechnet alle zwei Stunden. Das ist der letzte Lauf vor `now`. */
internal fun lastPlanRun(now: Instant): Instant =
    Instant.ofEpochSecond(floor((now.epochSeconds - 420) / 7200).toLong() * 7200 + 420)

// ── Zeitplan und Börsenautomatik ────────────────────────────────────────────

private fun DemoPlant.planRules(now: Instant): List<JsonObject> = dayRunAt(now).rules.map {
    jsonOf(
        "id" to it.id, "enabled" to (it.id !in state.disabledPlanRules), "target" to ScheduleEdit.GRID_SETPOINT,
        "start" to it.start, "end" to it.end, "value" to num(it.gridSetpointW), "source" to "forecast_optimizer",
        "optimizer" to "eos",
    )
}

internal fun DemoPlant.scheduleConfigJson(): JsonObject = jsonOf(
    "defaultGridSetpointW" to num(state.defaultGridSetpointW),
    "defaultChargeCurrentA" to num(state.defaultChargeCurrentA),
    "defaultFeedExcessDcPv" to num(state.defaultFeedExcessDcPv),
)

private fun DemoPlant.scheduleJson(now: Instant): JsonObject {
    val l = live(now)
    val at = now.minusSeconds(60).toEpochMilli()
    val current = if (state.emergencyStop) null else activeRule(ScheduleEdit.CHARGE_CURRENT, now, l.soc)
    val grid = num(l.gridSetpointW)
    return jsonOf(
        "config" to scheduleConfigJson(),
        "rules" to state.manualRules + planRules(now) + state.automationRules,
        "active" to jsonOf(
            "gridSetpointW" to jsonOf("value" to grid, "source" to l.setpointSource, "at" to at),
            "minSocPct" to jsonOf("value" to num(DemoPlant.MIN_SOC_PCT), "source" to "default", "at" to at),
            "chargeCurrentA" to jsonOf(
                "value" to num(current?.value ?: state.defaultChargeCurrentA),
                "source" to (current?.source ?: "default"), "at" to at,
            ),
        ),
        "lastWrite" to jsonOf(
            "gridSetpointW" to jsonOf("value" to grid, "source" to l.setpointSource, "writeType" to "holding", "at" to at),
        ),
        "smallMarketAutomation" to jsonOf(
            "lastRunDate" to (state.automationLastRun ?: now).localDate(world.zone).toString(), "lastOutcome" to "ok",
            "generatedRuleCount" to state.automationRules.size,
        ),
    )
}

internal fun DemoPlant.automationConfigJson(): JsonObject = jsonOf(
    "enabled" to state.automationEnabled, "searchWindowStart" to state.automationWindowStart,
    "searchWindowEnd" to state.automationWindowEnd, "maxDischargeW" to num(state.automationMaxDischargeW),
    "minSocPct" to num(state.automationMinSocPct), "maxDischargeFromPlant" to false,
)

private fun DemoPlant.automationJson(): JsonObject = jsonOf(
    "ok" to true, "config" to automationConfigJson(), "optimizerEnabled" to true,
    "globalMinSocPct" to num(DemoPlant.MIN_SOC_PCT),
)

// ── E-Auto ──────────────────────────────────────────────────────────────────

internal const val EV_MIN_POWER_W = 4140.0
internal const val EV_MAX_POWER_W = 11_000.0

internal fun DemoPlant.overrideJson(now: Instant): JsonElement {
    val o = activeOverride(now) ?: return JsonNull
    return jsonOf(
        "kind" to o.kind, "powerW" to num(o.powerW), "requestedW" to num(o.requestedW),
        "startedAt" to isoMillis(o.startedAt), "until" to o.until?.let(::isoMillis), "seenConnected" to true,
        "minPowerW" to EV_MIN_POWER_W, "maxPowerW" to EV_MAX_POWER_W,
    )
}

internal class Departure(val at: Instant, val targetPct: Double, val source: String, val arrival: Instant? = null)

/** Nächste Abfahrt: das Einmal-Ziel, sonst der Wochenplan (wenn er eingeschaltet ist). */
internal fun DemoPlant.nextDeparture(now: Instant): Departure? {
    state.evOnce?.takeIf { it > now }?.let { return Departure(it, state.evOnceMinSocPct ?: state.evMinSocPct, "once") }
    if (!state.evDepartures) return null
    return generateSequence(world.dayContaining(now)) { world.dayAfter(it) }.take(8).firstNotNullOfOrNull { day ->
        weekDepartures(state.evWeek)
            .filter { it.day == day.weekday }
            // Uhrzeit an der Wand, auch an Tagen mit Zeitumstellung.
            .map { row ->
                val home = if (row.homeFromPrevDay) world.dayAfter(day, -1) else day
                Departure(
                    day.atHour(row.minute / 60.0), row.minSocPct ?: state.evMinSocPct, "weekly",
                    arrival = row.homeFromMinute?.let { home.atHour(it / 60.0) },
                )
            }
            .filter { it.at > now }
            .minByOrNull { it.at }
    }
}

private fun DemoPlant.evJson(now: Instant): JsonObject {
    val car = vehicle(now)
    val once = state.evOnce?.takeIf { it > now }
    val next = nextDeparture(now)
    return jsonOf(
        "ok" to true, "optimizeEv" to state.evOptimize, "onlyWhenPlugged" to state.evOnlyWhenPlugged,
        "chargerConfigured" to true, "maxChargeW" to EV_MAX_POWER_W,
        "departure" to jsonOf(
            "enabled" to state.evDepartures, "once" to once?.let(::isoMillis).orEmpty(),
            "onceMinSocPct" to state.evOnceMinSocPct?.takeIf { once != null }?.let { num(it) },
            "maxSocPct" to state.evMaxSocPct?.let { num(it) }, "defaultMinSocPct" to num(state.evMinSocPct),
            "weeklyDepartures" to state.evWeek, "targetMode" to "percent", "targetValue" to num(state.evMinSocPct),
            "resolved" to jsonOf(
                "enabled" to (next != null), "arrivalAt" to next?.arrival?.let(::isoMillis), "departureAt" to next?.let { isoMillis(it.at) },
                "source" to next?.source, "targetSocPct" to next?.let { num(it.targetPct) },
            ),
        ),
        "vehicle" to jsonOf(
            "title" to tr("E-Auto"), "connected" to car.plugged, "charging" to car.charging,
            "chargePowerW" to num(car.chargePowerW), "socPct" to num(car.socPct),
            "rangeKm" to num(car.socPct * 4.1), "plugged" to car.plugged,
        ) + registrationFields(now),
        "plan" to if (state.evOptimize) chargePlanJson(next, car.socPct, now) else null,
        "planError" to null,
        "override" to overrideJson(now),
        "overrideLimits" to jsonOf("minPowerW" to EV_MIN_POWER_W, "maxPowerW" to EV_MAX_POWER_W),
        "lastCommandError" to null,
    )
}

// ── Integrationen ───────────────────────────────────────────────────────────

private fun healthJson(now: Instant): JsonObject {
    fun entry(latency: Double, errors: Int, ago: Long, firmware: String? = null) = jsonOf(
        "latencyMs" to num(latency), "uptimeSec" to 266_400, "errors24h" to errors,
        "lastSampleAt" to isoMillis(now.minusSeconds(ago)), "firmware" to firmware,
        "status" to "ok", "statusReason" to "ok",
    )
    val t = now.epochSeconds
    return jsonOf(
        "victron" to entry(34 + 6 * sin(t / 13), 0, ago = 3, firmware = "v3.62"),
        "epex" to entry(410 + 30 * sin(t / 29), 1, ago = 1500),
        "mqtt" to entry(4.0, 0, ago = 2),
        "featured" to jsonOf("victronHeartbeatSec" to 3, "victronEssMode" to 3),
    )
}

private fun DemoPlant.dataflowJson(now: Instant): JsonObject {
    val l = live(now)
    val at = now.minusSeconds(60).toEpochMilli()
    val grid = num(l.gridSetpointW)
    fun seen(key: String, label: String, value: Double, unit: String) =
        mapOf("key" to key, "label" to label, "value" to num(value), "unit" to unit)
    return jsonOf(
        "ok" to true, "generatedAt" to isoMillis(now), "profile" to "victron",
        "in" to jsonOf(
            "source" to jsonOf("kind" to "modbus", "label" to "Victron GX (Modbus TCP)"),
            "inputs" to emptyList<Any>(),
        ),
        "seen" to listOf(
            seen("grid", tr("Netz"), l.gridImportW - l.gridExportW, "W") + ("note" to tr("Vorzeichen: + = Bezug")),
            seen("pvTotalW", tr("PV gesamt"), l.pvW, "W"),
            seen("batteryPowerW", tr("Akku (Laden +)"), l.batteryW, "W"),
            seen("soc", tr("Ladestand"), l.soc, "%"),
            seen("selfConsumptionW", tr("Hausverbrauch"), l.loadW, "W") +
                ("note" to tr("berechnet aus der Energiebilanz")),
        ),
        "checks" to emptyList<Any>(),
        "out" to jsonOf(
            "control" to jsonOf(
                "source" to "schedule", "rule" to null, "updatedAt" to at, "paused" to state.emergencyStop,
                "rows" to listOf(
                    jsonOf(
                        "key" to "gridSetpointW", "label" to tr("Netz-Sollwert"), "unit" to "W",
                        "value" to grid, "source" to l.setpointSource,
                    ),
                    jsonOf(
                        "key" to "minSocPct", "label" to tr("Mindest-Ladestand"), "unit" to "%",
                        "value" to num(DemoPlant.MIN_SOC_PCT), "source" to "default",
                    ),
                ),
            ),
            "dvSignal" to jsonOf("value" to 1, "forcedOff" to false), "gridLimit" to null,
            "lastWrites" to if (state.emergencyStop) emptyList() else listOf(
                jsonOf(
                    "key" to "gridSetpointW", "value" to grid, "writeType" to "holding",
                    "source" to l.setpointSource, "at" to at,
                ),
            ),
            "channels" to emptyList<Any>(),
        ),
    )
}

private fun eosStatusJson(now: Instant): JsonObject = jsonOf(
    "ok" to true, "status" to "up", "version" to "0.4.0",
    "dvhubEos" to jsonOf(
        "build" to "0.4.0-dvhub.3", "nativeCore" to "0.2.0",
        "label" to "DVhub-EOS 0.4.0-dvhub.3 · Rust-Kern 0.2.0",
    ),
    "enabled" to true, "reachable" to true, "lastOkAt" to isoMillis(now.minusSeconds(20)),
    "solutionAt" to isoMillis(lastPlanRun(now)), "restarts" to 0,
    "push" to jsonOf("active" to true, "count" to 12),
)

private fun DemoPlant.vpnJson(now: Instant): JsonObject = jsonOf(
    "enabled" to true, "status" to "connected", "protocol" to "openvpn",
    "uptimeSeconds" to 93_600 + rounded(max(0.0, secondsBetween(state.startedAt, now))),
    "reconnectAttempts" to 0, "certDaysRemaining" to 284, "watchdogOk" to true,
    "lastModbusActivity" to jsonOf("ts" to now.minusSeconds(41).toEpochMilli(), "fc" to 3, "addr" to 0, "qty" to 2),
)

private fun DemoPlant.devicesJson(now: Instant): JsonElement {
    val day = world.dayContaining(now)
    // Tagesenergie der Wärmepumpe aus den Viertelstunden bis jetzt.
    val heatWh = (0 until day.slotCount).map(day::slotStart).filter { it < now }
        .sumOf { world.heatPumpKw(day, day.hourOf(it.plusSeconds(450))) * 250 }
    return json(
        listOf(
            jsonOf(
                "id" to "d1", "name" to tr("Wärmepumpe"), "powerW" to num(live(now).heatPumpW),
                "energyTodayWh" to num(heatWh), "online" to true, "managed" to true,
            ),
            jsonOf(
                "id" to "d2", "name" to tr("Heizstab Warmwasser"), "powerW" to 0,
                "energyTodayWh" to 0, "online" to true, "managed" to true,
            ),
        ),
    )
}

private fun DemoPlant.victronDevicesJson(now: Instant): JsonObject {
    val car = vehicle(now)
    val status = if (car.charging) tr("lädt") else if (car.plugged) tr("bereit") else tr("kein Fahrzeug")
    return jsonOf(
        "ok" to true, "supported" to true, "scannedAt" to now.minusSeconds(3600).toEpochMilli(),
        "scanning" to false, "scanError" to null,
        "devices" to listOf(
            jsonOf(
                "kind" to "evcharger", "unitId" to 40, "label" to tr("Wallbox"), "statusText" to status,
                "connected" to car.plugged, "charging" to car.charging, "powerW" to num(car.chargePowerW),
                "sessionEnergyKwh" to 0, "error" to null,
            ),
        ),
    )
}

private fun feedInCapJson(): JsonObject = jsonOf(
    "ok" to true, "mode" to "static", "configured" to true, "limitW" to num(DemoPlant.FEED_IN_LIMIT_W),
    "pct" to 60, "kwp" to num(DemoPlant.KWP), "path" to "native", "effectiveW" to num(DemoPlant.FEED_IN_LIMIT_W),
    "monitor" to jsonOf("exceeding" to false, "current" to null, "episodes" to 0, "lastEpisode" to null),
)

private fun storageJson(now: Instant): JsonObject = jsonOf(
    "ok" to true, "at" to now.toEpochMilli(), "freePct" to 61, "freeMb" to 18_200, "totalMb" to 29_800,
    "level" to "ok", "dbMb" to 2350, "actions" to emptyList<Any>(),
)

/** Was eingerichtet ist, in der Form der Sicht für die App (integrations-view.js). */
private fun DemoPlant.setupJson(now: Instant): JsonObject = jsonOf(
    "ok" to true, "timestamp" to now.toEpochMilli(),
    "mqtt" to jsonOf(
        "enabled" to true, "connected" to true, "embedded" to true, "topicCount" to 164,
        "passwordSet" to true, "haDiscovery" to true,
    ),
    "tesla" to jsonOf("enabled" to false, "name" to null, "hasState" to false, "lastUpdate" to null),
    "victron" to jsonOf("configured" to true, "modelId" to "MultiPlus-II 48/5000", "firmware" to "v3.62"),
    "mid" to jsonOf("configured" to true, "firmware" to "1.4"),
    "dveos" to jsonOf("enabled" to true, "active" to !state.emergencyStop, "primarySource" to "eos"),
    "luox" to jsonOf("configured" to false, "firmware" to null),
    "loxone" to jsonOf("configured" to false),
    "devices" to jsonOf("total" to 2, "online" to 2),
    "notifications" to jsonOf("enabled" to true, "providers" to listOf(jsonOf("name" to "ntfy", "enabled" to true))),
    "vrm" to jsonOf("enabled" to true, "portalIdSet" to true, "tokenSet" to true),
    "forecastProviders" to jsonOf(
        "solcast" to jsonOf("enabled" to false, "apiKeySet" to false, "siteIdSet" to false),
        "pvnode" to jsonOf("enabled" to true, "apiKeySet" to true, "siteIdSet" to true, "nowcastEnabled" to true),
    ),
    "evcc" to jsonOf(
        "configured" to true, "reachable" to true, "loadpointCount" to 1, "wallboxType" to "evcc",
        "hasError" to false, "charger" to null,
    ),
    "p14a" to jsonOf(
        "available" to true, "active" to false, "source" to null, "limitW" to null, "pminW" to 4200,
        "devices" to 2, "relayEnabled" to false,
    ),
    "eebus" to jsonOf(
        "enabled" to false, "status" to "disabled", "statusLabel" to null, "gridPeer" to false,
        "gridConnected" to false, "devices" to 0,
    ),
    "schedulable" to jsonOf("total" to 2, "deferrable" to 1, "modulating" to 1, "eosActive" to true),
    "pvStrings" to jsonOf(
        "enabled" to true, "sourceCount" to 3, "groupCount" to 2,
        "lastSyncAt" to now.minusSeconds(600).toEpochMilli(), "hasError" to false,
    ),
)

// ── Briefkasten ─────────────────────────────────────────────────────────────

internal fun mailboxItem(e: DemoState.Event) = MailboxItem(
    id = "demo-${e.at.toEpochMilli()}",
    slot = null,
    ts = e.at,
    message = jsonOf(
        "t" to "event", "ts" to isoMillis(e.at), "kind" to "state", "alarmsActive" to e.alarms,
        "alarmsSeverity" to e.severity, "emergencyStop" to e.emergencyStop,
    ),
)
