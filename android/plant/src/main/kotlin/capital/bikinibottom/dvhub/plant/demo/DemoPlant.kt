// DemoPlant.kt: die Beispielanlage der Demo. Victron mit 20 kWp Photovoltaik, 20 kWh Akku,
// Wallbox und dynamischem Tarif. Wie DemoPlant.swift.
//
// Zwei Teile:
//   • Der Lauf der Anlage: je Tag in Viertelstunden gerechnet, allein aus der Zeit (DemoWorld).
//     Leitstand, Historie, Fahrplan und Widgets zeigen denselben Lauf. Ein vergangener Tag
//     ändert sich nicht mehr.
//   • Der bediente Zustand (DemoState): Er wirkt von jetzt an auf die Anzeige.
// Die Antworten im Format der Box stehen in DemoPlantApi.kt. Es gibt keine Netzverbindung und
// keinen Zufall.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.MailboxItem
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import capital.bikinibottom.dvhub.plant.changed
import capital.bikinibottom.dvhub.plant.epochSeconds
import capital.bikinibottom.dvhub.plant.number
import capital.bikinibottom.dvhub.plant.secondsBetween
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.time.Instant
import java.time.ZoneId
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sin

/**
 * `zone` ist die Zeitzone des Geräts. Die Uhrzeit kommt bei jedem Aufruf herein. Der Zustand ist
 * nicht gegen gleichzeitiges Ändern geschützt: Geschrieben wird nur über `DemoBox`. Wer nur
 * lesen will (Widgets), nimmt ein eigenes Exemplar mit dem gespeicherten Zustand.
 */
class DemoPlant(state: DemoState, zone: ZoneId) {
    var state: DemoState = state
        internal set

    val world = DemoWorld(zone, state.startedAt)
    private val cache = DemoRunCache()

    companion object {
        /** Kennung der Demo-Anlage. Echte Kennungen sind 22 Zeichen lang (keyId) und können nie so heißen. */
        const val BOX_ID = "demo"

        /** DVhub-Stand, den die Demo-Anlage meldet. */
        const val VERSION = "1.0.10"
        const val KWP = 20.0
        const val BATTERY_KWH = 20.0
        const val MIN_SOC_PCT = 10.0

        /** Einspeisegrenze: 60 % der Anlagenleistung. */
        const val FEED_IN_LIMIT_W = 12_000.0

        /** Festpreis (ct/kWh), mit dem die Historie vergleicht, und Grundgebühr des Tarifs (€ im Monat). */
        internal const val COMPARE_FIXED_CT = 29.9
        internal const val BASE_FEE_EUR_MONTH = 11.9

        /** Gestehungskosten je kWh. Dieselben Werte nennt die Demo unter /api/status → costs. */
        internal const val PV_COST_CT = 6.4
        internal const val BATTERY_COST_CT = 10.1

        /** Direktvermarktung: anzulegender Wert und die feste Vergütung zum Vergleich. */
        internal const val APPLICABLE_VALUE_CT = 7.8
        internal const val FIXED_FEED_IN_CT = 6.9

        /** Spannung des Akkus (48-V-System). Sie rechnet den Ladestrom in Leistung um. */
        private const val BATTERY_VOLTS = 52.0

        /** Ladestand, mit dem die Kette der Tagesläufe beginnt. */
        private const val WARMUP_SOC = 35.0

        /** Liegt `minute` im Fenster? Ein Fenster über Mitternacht (22:00–06:00) zählt durch. */
        internal fun inWindow(minute: Int, start: Int, end: Int): Boolean =
            if (start <= end) minute in start until end else minute >= start || minute < end
    }

    // ── Antworten wie von der Box ───────────────────────────────────────────

    /** Antwort auf eine Anfrage der App. Vorher erledigt sich, was die Zeit erledigt (`settle`). */
    fun respond(method: String, path: String, body: JsonElement? = null, now: Instant): LinkResponse {
        settle(now)
        return demoResponse(method, path, body, now)
    }

    /** Kompakt-Status (Live-Wert). */
    fun compactStatus(now: Instant): JsonObject = compactJson(live(now))

    /** Meldungen, wie die Box sie im Briefkasten hinterlegt (Alarme, Not-Halt). */
    fun mailbox(): List<MailboxItem> = state.events.map(::mailboxItem)

    // ── Lauf eines Tages ────────────────────────────────────────────────────

    /** Lauf eines Tages. Er schließt an den Vortag an (`startSoc`). */
    fun dayRun(day: DemoWorld.Day): DemoDayRun =
        cache.run(day.number) ?: simulate(day, startSoc(day)).also(cache::add)

    fun dayRunAt(at: Instant): DemoDayRun = dayRun(world.dayContaining(at))

    /** Läufe ab `first` für `count` Tage (Fahrplan über Mitternacht). */
    internal fun dayRuns(first: DemoWorld.Day, count: Int): List<DemoDayRun> =
        (0 until count).map { dayRun(world.dayAfter(first, it)) }

    /**
     * Ladestand am Tagesbeginn: der, mit dem der Vortag endete. Die Läufe hängen vom ersten Tag
     * der Kette an (`DemoWorld.origin`) lückenlos aneinander. Die Kette hängt nur von der Zeit
     * ab. Derselbe Tag ergibt immer dieselben Werte, gleich in welcher Reihenfolge gerechnet wird.
     */
    private fun startSoc(day: DemoWorld.Day): Double {
        if (day.number <= world.origin) return WARMUP_SOC
        // Zum letzten schon gerechneten Tag davor zurückgehen, sonst zum Anfang der Kette.
        val known = (day.number - 1 downTo world.origin).firstOrNull { cache.end(it) != null }
        var soc = known?.let(cache::end) ?: WARMUP_SOC
        for (number in (known?.plus(1) ?: world.origin) until day.number) {
            val run = simulate(world.dayAfter(day, number - day.number), soc)
            cache.add(run)
            soc = run.endSoc
        }
        return soc
    }

    /**
     * Lauf eines Tages vom Ladestand `startSoc` aus, mit den Vorgaben, die ein Optimierer fände:
     *   • Wird der Akku vor dem Morgen leer, lädt er vorher zum Nachtpreis nach.
     *   • Reicht er abends über die Nacht hinaus, speist er den Rest zur teuersten Zeit ein.
     *   • Bei negativen Preisen speist die Anlage nicht ein.
     */
    private fun simulate(day: DemoWorld.Day, startSoc: Double): DemoDayRun {
        val previous = world.dayAfter(day, -1)
        val n = day.slotCount
        // Uhrzeit an der Wand: An Tagen mit Zeitumstellung springt sie mit.
        val hours = DoubleArray(n) { day.hourOf(day.slotStart(it)) }
        val middle = DoubleArray(n) { day.hourOf(day.slotStart(it).plusSeconds(450)) }
        val pv = DoubleArray(n) { world.pvKw(day, middle[it]) }
        val ev = DoubleArray(n) { world.evPlanKw(day, middle[it], previous) }
        val load = DoubleArray(n) { world.houseKw(day, middle[it]) + ev[it] }
        val spot = DoubleArray(n) { world.spotCt(day, middle[it]) }
        // In der Nacht lädt das Auto aus dem Netz, nicht aus dem Hausakku.
        val evFromGrid = DoubleArray(n) { if (hours[it] < 6) ev[it] else 0.0 }

        /** Erste Viertelstunde, die zur Uhrzeit `hour` oder danach beginnt. */
        fun indexAt(hour: Double): Int = hours.indexOfFirst { it >= hour - 1e-6 }.let { if (it < 0) n else it }

        fun flow(i: Int, soc: Double, mode: DemoMode): DemoFlow {
            val f = DemoFlow.split(pv[i], load[i] - evFromGrid[i], soc, mode, exportBlocked = spot[i] < 0, hours = 0.25)
            return f.copy(gridToHome = f.gridToHome + evFromGrid[i])
        }

        val modes = Array<DemoMode>(n) { DemoMode.Own }
        val rules = ArrayList<DemoPlanRule>()
        fun plan(part: Int, first: Int, end: Int, mode: DemoMode, setpointW: Double) {
            modes.fill(mode, first, end)
            rules += DemoPlanRule(
                "opt-${day.number}-$part", first, end - first, setpointW,
                start = day.clockOf(day.slotStart(first)), end = day.clockOf(day.slotStart(end)),
            )
        }

        // 1. Wird der Akku vor dem Morgen leer? Dann bis 04:30 zum Nachtpreis nachladen, was das
        //    Haus danach bis 08:00 sonst aus dem Netz zöge.
        val nightEnd = indexAt(4.5)
        var soc = startSoc
        var importAfter = 0.0
        for (i in 0 until indexAt(8.0)) {
            val f = flow(i, soc, DemoMode.Own)
            soc += f.socDelta(0.25)
            if (i >= nightEnd) importAfter += (f.gridToHome - evFromGrid[i]) * 0.25
        }
        if (importAfter > 0.5) {
            val kw = 3.0
            val need = min(6.0, importAfter / (DemoFlow.CHARGE_EFFICIENCY * DemoFlow.DISCHARGE_EFFICIENCY))
            val count = ceil(need / (kw * 0.25)).toInt().coerceIn(1, 8)
            plan(0, max(0, nightEnd - count), nightEnd, DemoMode.GridCharge(kw), kw * 1000)
        }

        // 2. Den Akku laden, wenn die Einspeisung am wenigsten bringt (mittags, bei negativen
        //    Preisen zuerst). Den übrigen Überschuss davor und danach zum besseren Preis einspeisen.
        soc = startSoc
        var room: Double? = null
        val surplus = ArrayList<Pair<Int, Double>>()
        for (i in 0 until n) {
            val f = flow(i, soc, modes[i])
            val over = pv[i] - (load[i] - evFromGrid[i])
            if (over > 0.05) {
                if (room == null) room = (100 - soc) / 100 * BATTERY_KWH / DemoFlow.CHARGE_EFFICIENCY
                surplus += i to min(over, DemoFlow.BATTERY_MAX_KW) * 0.25
            }
            soc += f.socDelta(0.25)
        }
        var left = (room ?: 0.0) * 1.12 + 0.5
        for ((i, kwh) in surplus.sortedBy { (i, _) -> spot[i] }) {
            if (left > 0) left -= kwh else if (spot[i] > 0) modes[i] = DemoMode.Sell
        }

        // 3. Der Tag bis zum frühen Abend.
        val slots = ArrayList<DemoSlot>(n)
        soc = startSoc
        fun step(i: Int) {
            val f = flow(i, soc, modes[i])
            val next = (soc + f.socDelta(0.25)).coerceIn(MIN_SOC_PCT - 0.001, 100.0)
            slots += DemoSlot(
                start = day.slotStart(i),
                end = minOf(day.end, day.slotStart(i + 1)),
                index = i,
                pvKw = pv[i] - f.curtailed,
                loadKw = load[i],
                evKw = ev[i],
                spotCt = spot[i],
                importCt = DemoWorld.importCt(spot[i]),
                socStart = soc,
                socEnd = next,
                mode = modes[i],
                exportBlocked = spot[i] < 0,
                flow = f,
            )
            soc = next
        }
        val evening = indexAt(17.5)
        for (i in 0 until evening) step(i)

        // 4. Reicht der Akku über die Nacht hinaus? Dann den Überschuss im teuersten Fenster
        //    zwischen 17:30 und 21:30 einspeisen.
        val tomorrow = world.dayAfter(day)
        var need = 0.0
        for (i in evening until n) need += max(0.0, load[i] - evFromGrid[i] - pv[i]) * 0.25
        for (j in 0 until 32) {
            val h = (j + 0.5) / 4
            need += max(0.0, world.houseKw(tomorrow, h) - world.pvKw(tomorrow, h)) * 0.25
        }
        val usable = max(0.0, (soc - MIN_SOC_PCT) / 100 * BATTERY_KWH * DemoFlow.DISCHARGE_EFFICIENCY)
        val spare = usable - need - 1.5
        val last = indexAt(21.5)
        if (spare > 2 && last > evening) {
            val kw = 5.0
            val count = min(last - evening, floor(min(spare, 8.0) / (kw * 0.25)).toInt().coerceIn(1, 8))
            fun windowSum(first: Int): Double = (first until first + count).sumOf { spot[it] }
            val best = (evening..last - count).maxByOrNull(::windowSum)
            if (best != null && windowSum(best) > 0) plan(1, best, best + count, DemoMode.FeedIn(kw), -kw * 1000)
        }
        for (i in evening until n) step(i)
        return DemoDayRun(day, slots, rules)
    }

    /** Was ein Tag bis `now` zusammengebracht hat (vergangen: alles, künftig: nichts). */
    fun totals(run: DemoDayRun, until: Instant): DemoTotals =
        run.slots.takeWhile { it.start < until }.fold(DemoTotals()) { sum, slot ->
            sum + DemoTotals.of(slot, elapsedShare(slot, until))
        }

    /** Wie viel von der Viertelstunde bis `now` vergangen ist (0 … 1). */
    internal fun elapsedShare(slot: DemoSlot, now: Instant): Double = when {
        slot.end <= now -> 1.0
        slot.start >= now -> 0.0
        else -> secondsBetween(slot.start, now) / secondsBetween(slot.start, slot.end)
    }

    // ── Jetzt ───────────────────────────────────────────────────────────────

    /** Der Augenblick: Leistungen in W, wie der Leitstand sie zeigt. Vorzeichen wie in DVhub (Akku + = Laden). */
    data class Live(
        val at: Instant,
        val soc: Double,
        val pvW: Double,
        val loadW: Double,
        val evW: Double,
        val batteryW: Double,
        val gridImportW: Double,
        val gridExportW: Double,
        val gridSetpointW: Double,
        /** Herkunft des Sollwerts: `default`, `manual`, `forecast_optimizer` oder `small_market_automation`. */
        val setpointSource: String,
        val solarToHomeW: Double,
        val solarToBatteryW: Double,
        val solarToGridW: Double,
        val batteryToHomeW: Double,
        val batteryToGridW: Double,
        val gridToHomeW: Double,
        val gridToBatteryW: Double,
        val spotCt: Double,
        val importCt: Double,
        /** Der Negativpreis-Schutz greift gerade. */
        val negativePriceActive: Boolean,
        val heatPumpW: Double,
        val today: DemoTotals,
    )

    /** Das Auto jetzt. */
    data class Vehicle(
        val socPct: Double,
        val plugged: Boolean,
        val charging: Boolean,
        val chargePowerW: Double,
    )

    /** Ladestand des Akkus jetzt. */
    internal fun soc(now: Instant): Double = socIn(dayRunAt(now).slotAt(now), now)

    private fun socIn(slot: DemoSlot, now: Instant): Double =
        slot.socStart + (slot.socEnd - slot.socStart) * elapsedShare(slot, now)

    internal class ActiveRule(val value: Double, val source: String)

    /** Regel von Hand oder aus der Börsenautomatik, die jetzt für `target` gilt. */
    internal fun activeRule(target: String, now: Instant, soc: Double): ActiveRule? {
        val minute = world.minuteOfDay(now)
        val candidates = state.manualRules.map { it to "manual" } +
            state.automationRules.map { it to "small_market_automation" }
        return candidates.firstNotNullOfOrNull { (rule, origin) ->
            val value = rule["value"].number
            val stop = rule["stopSocPct"].number
            // Unter ihrem Stopp-Stand schaltet die Box eine Regel ab.
            if (value == null || !applies(rule, target, minute) || (stop != null && soc < stop)) null
            else ActiveRule(value, rule["source"].string ?: origin)
        }
    }

    private fun applies(rule: JsonElement, target: String, minute: Int): Boolean {
        if (rule["enabled"].bool == false || rule["target"].string != target) return false
        val start = ScheduleEdit.minuteOfDay(rule["start"].string) ?: return false
        val end = ScheduleEdit.minuteOfDay(rule["end"].string) ?: return false
        return inWindow(minute, start, end)
    }

    /** Höchste Ladeleistung des Akkus (kW) aus dem geltenden Ladestrom: Regel oder Grundwert. */
    private fun chargeLimitKw(now: Instant, soc: Double): Double {
        val rule = if (state.emergencyStop) null else activeRule(ScheduleEdit.CHARGE_CURRENT, now, soc)
        return max(0.0, rule?.value ?: state.defaultChargeCurrentA) * BATTERY_VOLTS / 1000
    }

    fun live(now: Instant): Live {
        val day = world.dayContaining(now)
        val run = dayRun(day)
        val hour = day.hourOf(now)
        val slot = run.slotAt(now)
        val soc = socIn(slot, now)

        // Leichte Bewegung im Sekundentakt: Wolkenränder und Geräte.
        val t = now.epochSeconds
        val pv = world.pvKw(day, hour) * (1 + 0.012 * sin(t / 7.3) + 0.008 * sin(t / 2.9))
        val house = world.houseKw(day, hour) * (1 + 0.03 * sin(t / 5.1) + 0.02 * sin(t / 1.7))
        val ev = vehicle(now).chargePowerW / 1000
        val load = house + ev
        // Nachts lädt das Auto nach Plan aus dem Netz, nicht aus dem Hausakku.
        val evFromGrid = if (hour < 6 && activeOverride(now) == null) ev else 0.0

        // Im Not-Halt schreibt DVhub nichts: schlichter Eigenverbrauch.
        val stopped = state.emergencyStop
        val blocked = slot.spotCt < 0 && !stopped
        val chargeLimit = chargeLimitKw(now, soc)
        val planned = run.rules.firstOrNull { slot in it }
        val planOff = planned != null && planned.id in state.disabledPlanRules
        val rule = if (stopped) null else activeRule(ScheduleEdit.GRID_SETPOINT, now, soc)

        fun hold(setpointW: Double) =
            DemoFlow.hold(setpointW / 1000, pv, load, soc, exportBlocked = blocked, chargeLimitKw = chargeLimit)

        fun follow(mode: DemoMode): DemoFlow {
            val f = DemoFlow.split(
                pv, load - evFromGrid, soc, mode,
                exportBlocked = blocked, hours = 1.0 / 60, chargeLimitKw = chargeLimit,
            )
            return f.copy(gridToHome = f.gridToHome + evFromGrid)
        }

        val default = state.defaultGridSetpointW
        val (setpoint, source, flow) = when {
            stopped -> Triple(default, "default", follow(DemoMode.Own))
            // Regel von Hand oder Börsenautomatik: DVhub regelt auf ihren Sollwert am Netzpunkt.
            rule != null -> Triple(rule.value, rule.source, hold(rule.value))
            planned != null && !planOff ->
                Triple(planned.gridSetpointW, "forecast_optimizer", follow(slot.mode))
            // Geänderter Grundwert: Ohne Regel regelt DVhub auf ihn (ab Werk: Eigenverbrauch).
            abs(default - DemoState.FACTORY_GRID_SETPOINT_W) > 0.5 -> Triple(default, "default", hold(default))
            else -> Triple(default, "default", follow(if (planOff) DemoMode.Own else slot.mode))
        }

        return Live(
            at = now,
            soc = soc,
            pvW = (pv - flow.curtailed) * 1000,
            loadW = load * 1000,
            evW = ev * 1000,
            batteryW = flow.batteryKw * 1000,
            gridImportW = flow.importKw * 1000,
            gridExportW = flow.exportKw * 1000,
            gridSetpointW = setpoint,
            setpointSource = source,
            solarToHomeW = flow.solarToHome * 1000,
            solarToBatteryW = flow.solarToBattery * 1000,
            solarToGridW = flow.solarToGrid * 1000,
            batteryToHomeW = flow.batteryToHome * 1000,
            batteryToGridW = flow.batteryToGrid * 1000,
            gridToHomeW = flow.gridToHome * 1000,
            gridToBatteryW = flow.gridToBattery * 1000,
            spotCt = slot.spotCt,
            importCt = slot.importCt,
            negativePriceActive = blocked && flow.curtailed > 0.02,
            heatPumpW = world.heatPumpKw(day, hour) * 1000,
            today = totals(run, now),
        )
    }

    // ── E-Auto ──────────────────────────────────────────────────────────────

    fun vehicle(now: Instant): Vehicle {
        val day = world.dayContaining(now)
        val previous = world.dayAfter(day, -1)
        val hour = day.hourOf(now)
        val away = world.evAway(day, hour)
        val running = activeOverride(now)
        val charged = running?.let { overrideCharged(it, now) } ?: 0.0
        val soc = min(100.0, world.evSocPct(day, hour, previous, state.evMinSocPct) + extraPct(now) + charged)
        val power = when {
            away || soc >= 100 -> 0.0
            // Im Not-Halt steuert DVhub die Wallbox nicht: Die Vorgabe wirkt erst nach dem Aufheben.
            running == null || state.emergencyStop -> world.evPlanKw(day, hour, previous) * 1000
            running.isCharge -> running.powerW
            else -> 0.0
        }
        return Vehicle(socPct = soc, plugged = !away, charging = power > 0, chargePowerW = power)
    }

    /** „Sofort laden“ oder „Laden stoppen“, solange es gilt. */
    fun activeOverride(now: Instant): DemoState.Override? =
        state.evOverride?.takeIf { it.until == null || it.until > now }

    /**
     * Was „Sofort laden“ bis `until` wirklich geladen hat (% des Auto-Akkus). Zeit im Not-Halt
     * und unterwegs zählt nicht. Der Not-Halt gilt seit `accountedAt`: Bei jedem Wechsel wird
     * dort neu angesetzt (`checkpointOverride`).
     */
    internal fun overrideCharged(o: DemoState.Override, until: Instant): Double {
        if (!o.isCharge || state.emergencyStop) return o.chargedPct
        val hours = pluggedSeconds(o.accountedAt, earlier(until, o.until)) / 3600
        return o.chargedPct + o.powerW / 1000 * hours / DemoWorld.EV_BATTERY_KWH * 100
    }

    private fun earlier(a: Instant, b: Instant?): Instant = if (b == null) a else minOf(a, b)

    /**
     * Zeit, in der das Auto an der Wallbox steht: alles außer den Fahrten (werktags 07:00–08:30),
     * auf die Sekunde geteilt. So wächst das Geladene nur und hängt nicht davon ab, wann gefragt
     * wird.
     */
    private fun pluggedSeconds(from: Instant, to: Instant): Double {
        if (to <= from) return 0.0
        val away = generateSequence(world.dayContaining(from)) { world.dayAfter(it) }
            .takeWhile { it.start < to }
            .filter { it.isWorkday }
            .sumOf { day ->
                val leave = maxOf(from, day.atHour(DemoWorld.EV_AWAY_FROM))
                val back = minOf(to, day.atHour(DemoWorld.EV_AWAY_UNTIL))
                max(0.0, secondsBetween(leave, back))
            }
        return max(0.0, secondsBetween(from, to) - away)
    }

    /** Stand des „Sofort laden“ festhalten, bevor sich durch den Not-Halt ändert, ob es wirkt. */
    internal fun checkpointOverride(now: Instant) {
        val o = state.evOverride ?: return
        val at = maxOf(o.accountedAt, earlier(now, o.until))
        state = state.copy(evOverride = o.copy(chargedPct = overrideCharged(o, now), accountedAt = at))
    }

    /** „Sofort laden“ endet. Was es geladen hat, bleibt im Auto bis zur nächsten Fahrt. */
    internal fun finishOverride(now: Instant) {
        val o = state.evOverride ?: return
        val end = earlier(now, o.until)
        val charged = overrideCharged(o, end)
        state = state.copy(evOverride = null)
        if (!o.isCharge || charged <= 0) return
        state = state.copy(evExtraPct = min(100.0, extraPct(end) + charged), evExtraUntil = nextTrip(end))
    }

    /** Über den Plan hinaus Geladenes, solange es gilt. */
    internal fun extraPct(now: Instant): Double {
        val until = state.evExtraUntil ?: return 0.0
        return if (now < until) state.evExtraPct else 0.0
    }

    /** Beginn der nächsten Fahrt (werktags 07:00). */
    private fun nextTrip(after: Instant): Instant =
        generateSequence(world.dayContaining(after)) { world.dayAfter(it) }
            .filter { it.isWorkday }
            .map { it.atHour(DemoWorld.EV_AWAY_FROM) }
            .first { it > after }

    // ── Was die Zeit erledigt ───────────────────────────────────────────────

    /**
     * Läuft vor jeder Antwort und jedem Live-Wert:
     *   • „Sofort laden“ mit Dauer läuft ab (das Geladene bleibt im Auto), ein verstrichenes
     *     Einmal-Ziel fällt weg.
     *   • Eine Netz-Regel mit Stopp-Stand schaltet sich ab, sobald der Akku darunter liegt. Sie
     *     bleibt aus, auch wenn er wieder steigt (wie auf der Box: autoDisableStopSocScheduleRules).
     */
    fun settle(now: Instant) {
        if (state.evOverride?.until?.let { it <= now } == true) finishOverride(now)
        if (state.evOnce?.let { it <= now } == true) state = state.copy(evOnce = null, evOnceMinSocPct = null)
        if (state.evExtraUntil?.let { it <= now } == true) state = state.copy(evExtraPct = 0.0, evExtraUntil = null)
        if (state.emergencyStop) return

        val minute = world.minuteOfDay(now)
        // Der Ladestand braucht den Lauf des Tages, deshalb nur bei Bedarf rechnen.
        val level by lazy(LazyThreadSafetyMode.NONE) { soc(now) }
        fun settled(rules: List<JsonElement>): List<JsonElement> = rules.map { rule ->
            val stop = rule["stopSocPct"].number
            if (rule is JsonObject && stop != null && applies(rule, ScheduleEdit.GRID_SETPOINT, minute) && level < stop) {
                rule.changed("enabled" to json(false))
            } else {
                rule
            }
        }
        state = state.copy(manualRules = settled(state.manualRules), automationRules = settled(state.automationRules))
    }
}
