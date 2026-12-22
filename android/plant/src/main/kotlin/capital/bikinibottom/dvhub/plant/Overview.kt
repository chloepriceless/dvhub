// Overview.kt: der Überblick in Worten. Was die Anlage gerade tut, warum, und was als Nächstes
// kommt. Dazu das nächste günstige Fenster und die Zeile zum E-Auto. Wie Overview.swift.
//
// Grundsatz: Der Satz sagt nur, was gemessen ist oder was die Box ausdrücklich meldet. Fehlt der
// Grund oder der nächste Schritt, fehlt er auch im Satz.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.MailboxEvent
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import kotlinx.serialization.json.JsonElement
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.util.Locale
import kotlin.math.abs
import kotlin.math.max

// ── Woher eine Vorgabe kommt ────────────────────────────────────────────────

/**
 * Quelle eines Sollwerts aus `/api/status` → `schedule.active.<Ziel>.source` (vergeben in
 * schedule-eval.js; `rule:<id>` verweist auf eine Regel des Zeitplans).
 */
enum class SetpointOrigin {
    EOS, OPTIMIZER, MARKET_AUTOMATION, SCHEDULE, MANUAL, STANDARD;

    /** Kurz, für den Statussatz. */
    val title: String
        get() = when (this) {
            EOS -> tr("EOS-Plan")
            OPTIMIZER -> tr("Optimierer")
            MARKET_AUTOMATION -> tr("Börsenautomatik")
            SCHEDULE -> tr("Zeitplan")
            MANUAL -> tr("von Hand gesetzt")
            STANDARD -> tr("Grundeinstellung")
        }

    companion object {
        /** null: Die Box nennt keine Quelle oder eine, die diese App nicht kennt. */
        fun from(source: String?, rules: List<JsonElement> = emptyList()): SetpointOrigin? {
            if (source.isNullOrEmpty()) return null
            if (source.startsWith("rule:")) {
                val id = source.removePrefix("rule:")
                rules.firstOrNull { it["id"].string == id }?.let { return ofRule(it) }
                return when {
                    id.startsWith("opt-") -> OPTIMIZER
                    id.startsWith("sma-") -> MARKET_AUTOMATION
                    else -> SCHEDULE
                }
            }
            return when (source) {
                "eos", "eos_plan", "eos_optimization", "eos_grid_hold" -> EOS
                // Der Name allein sagt nicht, wer geplant hat; die Regeln schon.
                "forecast_optimizer", "optimizer" -> if (
                    rules.any { it["source"].string == "forecast_optimizer" && it["optimizer"].string == "eos" }
                ) EOS else OPTIMIZER
                "small_market_automation", "sma" -> MARKET_AUTOMATION
                "schedule", "rule" -> SCHEDULE
                "manual", "manual_write", "manual_override", "manual_override_persistent", "api_manual_write" -> MANUAL
                "default", "default_setpoint" -> STANDARD
                else -> null
            }
        }

        internal fun ofRule(rule: JsonElement): SetpointOrigin {
            val id = rule["id"].string.orEmpty()
            val source = rule["source"].string
            return when {
                source == "forecast_optimizer" || id.startsWith("opt-") ->
                    if (rule["optimizer"].string == "eos") EOS else OPTIMIZER
                source == "small_market_automation" || id.startsWith("sma-") -> MARKET_AUTOMATION
                else -> SCHEDULE
            }
        }
    }
}

// ── Statussatz ──────────────────────────────────────────────────────────────

data class PlantSentence(
    val level: Level,
    /** Was gerade geschieht. */
    val headline: String,
    /** Warum; null, wenn die Box keinen (bekannten) Grund nennt. */
    val reason: String? = null,
    /** Was als Nächstes kommt, mit Uhrzeit. */
    val next: String? = null,
) {
    /** Rang der Meldung; er bestimmt Farbe und Symbol. */
    enum class Level { EMERGENCY_STOP, NO_CONNECTION, FROZEN, ALARM, LIMITED, NORMAL }

    /** Für die Sprachausgabe: alles in einem Satz. */
    val spoken: String get() = listOfNotNull(headline, reason, next).joinToString(", ")

    /** Alles, was der Satz braucht. Was unbekannt ist, bleibt null. */
    data class Input(
        val status: LiveStatus?,
        /** Zeitpunkt der Werte. */
        val statusAt: Instant? = null,
        val online: Boolean,
        /** Verbindung wird gerade aufgebaut (noch kein Fehler). */
        val connecting: Boolean = false,
        /** Voller Status, sofern frisch genug: Alarmtexte. */
        val detail: StatusDetail? = null,
        /** `/api/status` → `schedule`: Regeln und geltende Vorgabe samt Quelle. */
        val schedule: JsonElement? = null,
        val plan: EosPlan? = null,
    )

    companion object {
        fun make(i: Input, now: Instant, zone: ZoneId): PlantSentence {
            val s = i.status
            val stand = i.statusAt?.let {
                val day = if (it.localDate(zone) == now.localDate(zone)) "" else dayMonth.format(it.atZone(zone)) + " "
                tr("Stand %@", day + clock(it, zone))
            }
            // 1. Not-Halt, auch der zuletzt gemeldete, wenn die Verbindung fehlt.
            if (s?.emergencyStop == true) {
                return PlantSentence(
                    Level.EMERGENCY_STOP, tr("Not-Halt aktiv"),
                    if (i.online) s.haltRelease?.headline ?: tr("DVhub gibt der Anlage nichts vor")
                    else listOfNotNull(tr("keine Verbindung"), stand).joinToString(", "),
                )
            }
            // 2. Keine Verbindung oder eingefrorene Werte: Über „jetzt“ lässt sich nichts sagen.
            if (!i.online || s == null) {
                val waiting = i.connecting || i.online
                return PlantSentence(
                    Level.NO_CONNECTION, if (waiting) tr("Verbinde …") else tr("Keine Verbindung zur Anlage"), stand,
                )
            }
            if (s.telemetryFrozen == true) {
                return PlantSentence(
                    Level.FROZEN, tr("Messwerte eingefroren"), tr("die Werte unten können veraltet sein"),
                )
            }
            val doing = activity(s)
            val next = nextStep(i, now, zone)
            // 3. Alarm
            val alarms = s.alarmsActive ?: 0
            if (alarms > 0) {
                return PlantSentence(
                    Level.ALARM, MailboxEvent.text(alarms, false), i.detail?.alarms?.firstOrNull()?.label ?: doing, next,
                )
            }
            // 4.–6. Vorgaben von außen; der Grund steht vorn, was messbar geschieht dahinter.
            limit(s.controls)?.let { return PlantSentence(Level.LIMITED, it, doing, next) }
            // 7. Normalbetrieb
            val origin = PlanSteps.currentOrigin(i.schedule, i.plan, now, zone)
            return PlantSentence(Level.NORMAL, doing ?: tr("Keine Leistungswerte"), origin?.title, next)
        }

        private fun limit(c: LiveStatus.Controls?): String? {
            val dvLimit = c?.dv?.limitPct
            return when {
                c?.dv?.curtailed == true || (dvLimit != null && dvLimit < 100) ->
                    if (dvLimit != null) tr("Direktvermarkter begrenzt auf %@", percent(dvLimit))
                    else tr("Direktvermarkter regelt ab")
                c?.p14a?.active == true ->
                    c.p14a?.limitW?.let { tr("§14a: höchstens %@", kwText(it)) } ?: tr("§14a-Begrenzung aktiv")
                c?.negativePrice?.active == true -> tr("Negativer Preis: Einspeisung aus")
                c?.feedInLimit?.blocked == true -> tr("Einspeisung gesperrt")
                else -> null
            }
        }

        // ── Was messbar geschieht ───────────────────────────────────────────

        /** null, wenn die Messwerte dafür nicht reichen. Vorzeichen wie in DVhub: Akku + = Laden. */
        internal fun activity(s: LiveStatus): String? {
            val idle = FlowEdge.IDLE_W
            val net = s.gridNetW
            // Was die Sonne über den Verbrauch hinaus liefert.
            val pv = s.pvTotalW
            val load = s.loadW
            val surplus = if (pv != null && load != null) max(0.0, pv) - load else null
            val battery = s.batteryPowerW ?: return when {
                net == null -> null
                abs(net) < idle -> tr("Netz ausgeglichen")
                net > 0 -> tr("Strom kommt aus dem Netz")
                else -> tr("Überschuss geht ins Netz")
            }
            return when {
                battery >= idle -> when {
                    // Woraus er lädt, nur sagen, wenn eine Quelle klar überwiegt.
                    surplus != null && surplus >= battery * 0.8 -> tr("Akku lädt mit Solarstrom")
                    surplus != null && net != null && surplus <= battery * 0.2 && net >= battery * 0.8 ->
                        tr("Akku lädt aus dem Netz")
                    else -> tr("Akku lädt")
                }
                battery <= -idle -> when {
                    net != null && surplus != null && net <= -idle && surplus < -net * 0.5 ->
                        tr("Akku speist ins Netz ein")
                    net != null && surplus != null && net > -idle -> tr("Akku versorgt das Haus")
                    else -> tr("Akku entlädt")
                }
                net != null && net >= idle -> tr("Akku hält, Haus am Netz")
                net != null && net <= -idle -> tr("Akku hält, Überschuss ins Netz")
                else -> tr("Akku hält")
            }
        }

        // ── Was als Nächstes kommt ──────────────────────────────────────────

        /**
         * Der nächste Schritt der Liste (`PlanSteps`), höchstens einen Tag voraus. Statussatz und
         * Seite „Plan“ sagen so immer dasselbe.
         */
        private fun nextStep(i: Input, now: Instant, zone: ZoneId): String? =
            PlanSteps.list(i.schedule, i.plan, now, zone)
                .firstOrNull { it.start > now && secondsBetween(now, it.start) <= PlanSteps.HORIZON_SECONDS }
                ?.let { s ->
                    val time = clock(s.start, zone)
                    // Ohne Zusatz ist heute gemeint.
                    if (s.start.localDate(zone) == now.localDate(zone)) tr("ab %@ %@", time, s.text)
                    else tr("ab %@ %@ %@", PlanStep.dayName(s.start, now, zone), time, s.text)
                }

        /** Vorgabe eines Abschnitts in Worten. Bekannte Arten haben einen festen Text, sonst gilt das Etikett der Box. */
        fun planText(row: EosPlan.Row): String? = when (row.action) {
            "grid_charge" -> tr("Akku aus dem Netz laden")
            "co_export", "battery_export" -> tr("Akku ins Netz")
            "pv_export" -> tr("Solarüberschuss einspeisen")
            "pv_charge_export" -> tr("Akku laden, Rest einspeisen")
            "charge" -> tr("Akku mit Solarstrom laden")
            "grid_draw" -> tr("Strom aus dem Netz")
            "battery_hold" -> tr("Akku halten")
            "hold" -> tr("Eigenverbrauch")
            "unknown" -> null
            else -> row.label?.takeIf { it.isNotEmpty() }
        }

        internal fun setpointText(watts: Double): String = when {
            watts >= 300 -> tr("mit %@ aus dem Netz", kwText(watts))
            watts <= -300 -> tr("mit %@ einspeisen", kwText(watts))
            else -> tr("Eigenverbrauch")
        }

        // ── Zahlen ──────────────────────────────────────────────────────────

        private val clockFormat = DateTimeFormatter.ofPattern("HH:mm", Locale.GERMANY)
        private val dayMonth = DateTimeFormatter.ofPattern("d.MM.", Locale.GERMANY)

        fun clock(at: Instant, zone: ZoneId): String = clockFormat.format(at.atZone(zone))

        internal fun kwText(watts: Double): String = "%.1f\u00A0kW".format(Locale.GERMANY, abs(watts) / 1000)

        private fun percent(p: Double): String = "%.0f\u00A0%%".format(Locale.GERMANY, p)
    }
}

// ── Preis jetzt und nächstes günstiges Fenster ──────────────────────────────

data class PriceGlance(
    /** Preis der laufenden Viertelstunde; null: unbekannt. */
    val nowCt: Double?,
    /** true: eigener Bezugspreis (brutto); false: Börsenpreis. */
    val isImport: Boolean,
    /** Die günstigsten zwei Stunden bis zum Ende der festen Preise; null, wenn sich keine lohnen. */
    val cheap: PriceWindow?,
) {
    fun isCheapNow(now: Instant): Boolean = cheap != null && cheap.start <= now && now < cheap.end

    companion object {
        private const val WINDOW_HOURS = 2.0

        /**
         * So viel muss das Fenster unter dem Mittel der kommenden Preise liegen (ct/kWh). Bei
         * einem Festpreis gibt es keins.
         */
        private const val MIN_ADVANTAGE_CT = 1.0

        /**
         * `box`: Preise der Anlage mit Bezugspreis. `market`: Börsenpreise, wenn die Anlage keinen
         * Tarif kennt.
         */
        fun make(box: List<PricePoint>, market: List<PricePoint>, now: Instant): PriceGlance? {
            val own = box.mapNotNull { p -> p.importCtKwh?.let { p.copy(ctKwh = it) } }
            // Der eigene Tarif gilt nur, wenn er für jetzt bekannt ist. Sonst mischten sich zwei Preisarten.
            val isImport = PriceSeries.current(own, now) != null
            val points = (if (isImport) own else market.ifEmpty { box }).filter { it.end > now }.sortedBy { it.start }
            val first = points.firstOrNull() ?: return null
            val mean = points.sumOf { it.ctKwh * it.seconds } / max(points.sumOf { it.seconds }, 1.0)
            return PriceGlance(
                nowCt = first.ctKwh.takeIf { now in first },
                isImport = isImport,
                cheap = OnlinePrices.window(points, WINDOW_HOURS, cheapest = true)
                    ?.takeIf { mean - it.averageCt >= MIN_ADVANTAGE_CT },
            )
        }
    }
}

// ── E-Auto in einer Zeile ───────────────────────────────────────────────────

/** Gibt es überhaupt ein Auto oder eine Wallbox? Sonst entfällt die Zeile. */
val EVState.isPresent: Boolean
    get() = chargerConfigured || vehicle.socPct != null || vehicle.connected != null || vehicle.plugged != null

/** Zustand des Autos: „lädt mit 11,0 kW“, „angesteckt“, „nicht angesteckt“; null: unbekannt. */
val EVState.glance: String?
    get() = when {
        vehicle.charging == true ->
            vehicle.chargePowerW?.takeIf { it > 0 }?.let { tr("lädt mit %@", PlantSentence.kwText(it)) } ?: tr("lädt")
        vehicle.plugged == true || vehicle.connected == true -> tr("angesteckt")
        vehicle.plugged == false || vehicle.connected == false -> tr("nicht angesteckt")
        else -> null
    }
