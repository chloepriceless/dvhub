// PlanScreen.kt: Plan. Oben die nächsten Schritte, darunter der EOS-Plan (Pro, nur lesend) mit
// Leistung, Akku und Preis, dann E-Auto und Zeitplan. Wie PlanView.swift und EosPlanCard.swift.

package capital.bikinibottom.dvhub.ui.plan

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.AxisTicks
import capital.bikinibottom.dvhub.plant.EosPlan
import capital.bikinibottom.dvhub.plant.EosPlanAnswer
import capital.bikinibottom.dvhub.plant.glance
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.Area
import capital.bikinibottom.dvhub.ui.ControlHint
import capital.bikinibottom.dvhub.ui.KeepExtras
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.CardGrid
import capital.bikinibottom.dvhub.ui.design.ChartLine
import capital.bikinibottom.dvhub.ui.design.ChartPoint
import capital.bikinibottom.dvhub.ui.design.Chevron
import capital.bikinibottom.dvhub.ui.design.EqualGrid
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.LineSample
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.TimeChart
import capital.bikinibottom.dvhub.ui.design.ValueRow
import capital.bikinibottom.dvhub.ui.design.isLargeText
import capital.bikinibottom.dvhub.ui.design.spokenChart
import capital.bikinibottom.dvhub.ui.design.tabular
import capital.bikinibottom.dvhub.ui.rememberNow
import capital.bikinibottom.dvhub.ui.rememberWriteDesk
import kotlinx.coroutines.delay
import java.time.Instant
import java.time.ZoneId

@Composable
fun PlanScreen(
    controller: SystemController, state: PlantUiState, padding: PaddingValues, confirm: suspend (String) -> Boolean, open: (Area) -> Unit,
) {
    KeepExtras(controller, state.isOnline)
    val desk = rememberWriteDesk(controller, state, confirm)
    LaunchedEffect(controller, state.isOnline) {
        while (state.isOnline) {
            controller.refreshSchedule()
            delay(60_000)
        }
    }
    val now by rememberNow()
    val zone = ZoneId.systemDefault()
    val plan = state.extras.plan
    var selection by remember(controller) { mutableStateOf<Instant?>(null) }
    AuroraPage(padding) { wide ->
        PlanStepsCard(state, now, zone)
        CardGrid(
            wide && plan != null,
            buildList {
                add { m -> PowerCard(state, plan, now, zone, selection, m) { selection = it } }
                if (plan != null) add { m -> BatteryCard(plan, now, zone, selection, m) { selection = it } }
            },
        )
        // Immer da: Auch ohne Fahrzeug sagt die Seite, was dafür fehlt.
        val ev = state.extras.ev(now)
        GlassCard(Modifier.testTag("plan.ev"), tint = Brand.colors.green, onClick = { open(Area.EV) }, padding = 12.dp) {
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
                ValueRow(
                    ev?.vehicle?.title?.takeIf { it.isNotEmpty() } ?: tr("E-Auto"),
                    ev?.vehicle?.socPct?.let(Format::percent).orEmpty(), Modifier.weight(1f),
                    hint = ev?.glance ?: tr("Laden planen, Ziele setzen"),
                )
                Chevron()
            }
        }
        state.board?.let {
            ControlHint(state)
            ScheduleSection(controller, desk, it, wide)
        }
    }
}

private class Series(val name: String, val color: Color, val dash: List<Float>?, val kw: (EosPlan.Row) -> Double?)

/** Je Reihe ein eigener Strich, nicht nur eine eigene Farbe (wie im Web). */
@Composable
private fun series(): List<Series> = Brand.colors.let { c ->
    listOf(
        Series(tr("PV"), c.pv, null) { it.pvKw },
        Series(tr("Haus"), c.home, listOf(4f, 3f)) { it.loadKw },
        Series(tr("Einspeisung"), c.cyan, listOf(1.5f, 3f)) { it.feedInKw },
        Series(tr("Bezug"), c.red, listOf(8f, 3f)) { it.importKw },
    )
}

/** Stufen: Der letzte Wert gilt bis zum Ende seines Abschnitts. */
private fun steps(plan: EosPlan, value: (EosPlan.Row) -> Double?): List<List<ChartPoint>> = plan.runs(value).map { run ->
    run.map { ChartPoint(it.start, value(it)!!) } + ChartPoint(run.last().end, value(run.last())!!)
}

private fun EosPlan.domain(): ClosedRange<Instant> = rows.first().start..rows.last().end

private fun answerText(answer: EosPlanAnswer): String = when (answer) {
    is EosPlanAnswer.Plan -> ""
    EosPlanAnswer.ProRequired -> tr("Der EOS-Plan braucht eine Pro-Lizenz in DVhub.")
    EosPlanAnswer.Off -> tr("EOS ist ausgeschaltet.")
    EosPlanAnswer.NotAnswering -> tr("EOS antwortet gerade nicht – der Plan erscheint nach dem nächsten Lauf.")
    EosPlanAnswer.NoPlan -> tr("Kein EOS-Plan verfügbar.")
    is EosPlanAnswer.Unavailable -> tr("Plan nicht verfügbar (HTTP %@).", answer.status)
}

@Composable
private fun PowerCard(
    state: PlantUiState, plan: EosPlan?, now: Instant, zone: ZoneId, selection: Instant?, modifier: Modifier,
    select: (Instant?) -> Unit,
) {
    val c = Brand.colors
    val extras = state.extras
    GlassCard(modifier.testTag("eosPlanCard"), tint = c.violet, padding = 12.dp) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Eyebrow(tr("EOS-Plan · Leistung"), icon = Symbols.Plan, tint = c.violet)
            if (plan == null) {
                val text = extras.eosPlan?.let(::answerText) ?: extras.eosPlanError
                    ?: if (state.isOnline) null else tr("Der EOS-Plan kommt von der Anlage – sie ist gerade nicht verbunden.")
                if (text == null) CircularProgressIndicator(Modifier.padding(12.dp).size(24.dp).align(Alignment.CenterHorizontally))
                else Text(text, Modifier.testTag("eosPlanState"), c.text2, style = MaterialTheme.typography.bodyMedium)
                return@Column
            }
            val all = series()
            val at = selection ?: now
            Readout(plan.rows.firstOrNull { at in it }, all, now, zone)
            val lines = all.map { ChartLine(it.name, it.color, steps(plan, it.kw), step = true, dash = it.dash) }
            Text("kW", Modifier.clearAndSetSemantics {}, c.text2, style = MaterialTheme.typography.labelSmall)
            TimeChart(
                lines, plan.domain(), 190.dp, spokenChart(tr("Geplante Leistung"), lines) { Format.power(it * 1000) }, zone,
                Modifier.testTag("eosPlanChart"),
                shadedFrom = plan.estimatedFrom, now = now, selection = selection, onSelect = select,
            )
            val notes = listOfNotNull(
                plan.estimatedFrom?.takeIf { it < plan.rows.last().end }
                    ?.let { tr("Ab %@ mit geschätzten Preisen geplant (grau)", Format.dateTime(it, now, zone)) },
                plan.generatedAt?.let { tr("Plan gerechnet: %@", Format.dateTime(it, now, zone)) }
                    ?: plan.fetchedAt?.let { tr("Plan abgerufen: %@", Format.dateTime(it, now, zone)) },
                tr("EOS rechnet neu – dies ist noch der vorige Plan.").takeIf { !plan.isCurrent },
                extras.eosPlanError ?: tr("Nicht verbunden – zuletzt geladener Plan.").takeIf { !state.isOnline },
            )
            Text(notes.joinToString("\n"), Modifier.testTag("eosPlanInfo"), c.text2, style = MaterialTheme.typography.bodySmall)
        }
    }
}

@Composable
private fun Readout(row: EosPlan.Row?, all: List<Series>, now: Instant, zone: ZoneId) {
    val c = Brand.colors
    val small = MaterialTheme.typography.bodySmall.tabular
    fun values(s: Series): String {
        val kw = row?.let(s.kw) ?: return Format.NONE
        return "${Format.number(kw)} kW · ${Format.number(row.kwh(kw), 2)} kWh"
    }
    val time = row?.let { "${Format.dateTime(it.start, now, zone)}–${Format.time(it.end, zone)}" }
        ?: tr("Für diese Zeit gibt es keinen Plan.")
    val battery = row?.socPct?.let { tr("Akku %@", Format.percent(it)) }
    val spoken = (listOfNotNull(time, battery) + if (row == null) emptyList() else all.map { "${it.name} ${values(it)}" }).joinToString(", ")
    Column(
        Modifier.clearAndSetSemantics { contentDescription = spoken }.testTag("eosPlanReadout"),
        Arrangement.spacedBy(6.dp),
    ) {
        FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween) {
            Text(time, color = c.text2, style = small)
            if (battery != null) Text(battery, color = c.text2, style = small)
        }
        EqualGrid(all, if (isLargeText()) 1 else 2) { s, modifier ->
            Row(modifier, Arrangement.spacedBy(6.dp), Alignment.CenterVertically) {
                LineSample(ChartLine(s.name, s.color, emptyList(), dash = s.dash))
                Column {
                    Text(s.name, color = c.text2, style = small)
                    Text(values(s), color = c.text, style = small)
                }
            }
        }
    }
}

@Composable
private fun BatteryCard(
    plan: EosPlan, now: Instant, zone: ZoneId, selection: Instant?, modifier: Modifier, select: (Instant?) -> Unit,
) {
    val c = Brand.colors
    GlassCard(modifier.testTag("planBatteryCard"), tint = c.battery, padding = 12.dp) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween) {
                Eyebrow(tr("Akku und Preis"), icon = Symbols.Battery, tint = c.battery)
                selection?.let { at -> plan.rows.firstOrNull { at in it } }?.let { row ->
                    Text(
                        listOfNotNull(Format.time(row.start, zone), Format.percent(row.socPct), row.priceCt?.let(Format::ct))
                            .joinToString(" · "),
                        style = MaterialTheme.typography.labelMedium.tabular,
                    )
                }
            }
            val soc = ChartLine(
                tr("Akku"), c.battery, plan.runs { it.socPct }.map { run -> run.map { ChartPoint(it.start, it.socPct!!) } }, area = true,
            )
            TimeChart(
                listOf(soc), plan.domain(), 140.dp, spokenChart(tr("Geplanter Ladestand"), listOf(soc), Format::percent), zone,
                range = AxisTicks(0.0, 100.0, 25.0), shadedFrom = plan.estimatedFrom, now = now, selection = selection, onSelect = select,
            )
            val priced = plan.rows.filter { it.priceCt != null }
            if (priced.isNotEmpty()) {
                val (below, above) = priced.partition { it.priceCt!! < 0 }
                fun bars(rows: List<EosPlan.Row>, color: Color) = ChartLine(
                    tr("Preis"), color, rows.map { listOf(ChartPoint(it.start, it.priceCt!!), ChartPoint(it.end, it.priceCt!!)) }, bars = true,
                )
                val spoken = spokenChart(tr("Preis im Plan"), listOf(bars(priced, c.blue)), Format::ct)
                Text(tr("Preis in ct/kWh"), Modifier.clearAndSetSemantics {}, c.text2, style = MaterialTheme.typography.labelSmall)
                TimeChart(
                    listOf(bars(above, c.blue), bars(below, c.red)), plan.domain(), 90.dp, spoken, zone,
                    shadedFrom = plan.estimatedFrom, selection = selection, onSelect = select,
                )
            }
        }
    }
}
