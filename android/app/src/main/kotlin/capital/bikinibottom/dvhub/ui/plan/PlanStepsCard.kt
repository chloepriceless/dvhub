// PlanStepsCard.kt: „Nächste Schritte“: wann die Anlage was tut und wer es vorgibt. Dieselbe Liste
// wie im Statussatz (PlanSteps). Oben auf der Seite „Plan“, breit auch auf dem Überblick.

package capital.bikinibottom.dvhub.ui.plan

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.PlanStep
import capital.bikinibottom.dvhub.plant.PlanSteps
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.Chevron
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.isLargeText
import capital.bikinibottom.dvhub.ui.design.tabular
import java.time.Instant
import java.time.ZoneId

/** `openPlan`: Die Karte steht auf dem Überblick und führt zum Plan, statt sich selbst aufzuklappen. */
@Composable
fun PlanStepsCard(state: PlantUiState, now: Instant, zone: ZoneId, limit: Int = 5, openPlan: (() -> Unit)? = null) {
    val c = Brand.colors
    val schedule = if (state.extras.planAnswered || !state.isOnline) state.schedule(now) else null
    val plan = state.extras.plan
    val steps = PlanSteps.list(schedule, plan, now, zone)
    var all by rememberSaveable { mutableStateOf(false) }
    GlassCard(Modifier.testTag("planSteps"), tint = c.violet, padding = 12.dp) {
        val open = if (openPlan == null) Modifier
        else Modifier.clickable(onClickLabel = tr("Öffnet den Plan"), role = Role.Button, onClick = openPlan).heightIn(min = 48.dp)
        Row(Modifier.fillMaxWidth().then(open), Arrangement.SpaceBetween, Alignment.CenterVertically) {
            Eyebrow(tr("Nächste Schritte"), icon = Symbols.Plan, tint = c.violet)
            if (openPlan != null) Chevron()
        }
        if (state.displayStatus?.emergencyStop == true) {
            Row(
                Modifier.padding(vertical = 6.dp).testTag("planSteps.stopped"),
                Arrangement.spacedBy(8.dp), Alignment.CenterVertically,
            ) {
                Icon(Symbols.Stop, null, Modifier.size(18.dp), c.red)
                Text(tr("Not-Halt aktiv: Davon wird gerade nichts ausgeführt."), style = MaterialTheme.typography.bodyMedium)
            }
        }
        if (steps.isEmpty()) {
            val text = when {
                schedule == null && state.isOnline -> null
                schedule == null -> tr("Die nächsten Schritte kommen von der Anlage – sie ist gerade nicht verbunden.")
                plan != null && !PlanSteps.steersByPlan(schedule["rules"].array.orEmpty()) -> tr(
                    "Kein Schritt geplant: Der EOS-Plan ist nur eine Vorschau, er steuert die Anlage gerade nicht. " +
                        "Es gilt die Grundeinstellung.",
                )
                else -> tr("Kein Plan und keine Regel für die nächsten 24 Stunden. Es gilt die Grundeinstellung.")
            }
            if (text == null) CircularProgressIndicator(Modifier.padding(12.dp).size(24.dp).align(Alignment.CenterHorizontally))
            else Text(text, Modifier.padding(top = 8.dp).testTag("planSteps.empty"), c.text2, style = MaterialTheme.typography.bodyMedium)
            return@GlassCard
        }
        Rows((if (all) steps else steps.take(limit)).map { step -> { StepRow(step, now, zone) } })
        if (!state.isOnline) {
            Text(tr("Nicht verbunden – zuletzt geladener Stand."), color = c.text2, style = MaterialTheme.typography.bodySmall)
        }
        if (steps.size > limit) {
            TextButton({ if (openPlan != null) openPlan() else all = !all }, Modifier.testTag("planSteps.all")) {
                Text(
                    when {
                        openPlan != null -> tr("Alle %@ Schritte im Plan", steps.size)
                        all -> tr("Weniger zeigen")
                        else -> tr("Alle %@ Schritte zeigen", steps.size)
                    },
                )
            }
        }
    }
}

@Composable
private fun StepRow(s: PlanStep, now: Instant, zone: ZoneId) {
    val c = Brand.colors
    val title = MaterialTheme.typography.bodyMedium.tabular
    val small = MaterialTheme.typography.bodySmall.tabular
    val time: @Composable (Modifier) -> Unit = { modifier ->
        Column(modifier) {
            Text(
                if (s.isNow(now)) tr("bis %@", Format.time(s.end, zone))
                else "${Format.time(s.start, zone)}–${Format.time(s.end, zone)}",
                fontWeight = FontWeight.SemiBold, style = title, maxLines = 1,
            )
            Text(s.dayText(now, zone), color = if (s.isNow(now)) c.green else c.text2, style = small)
        }
    }
    val what: @Composable (Modifier) -> Unit = { modifier ->
        Column(modifier) {
            Text(s.text, fontWeight = FontWeight.SemiBold, style = title)
            Text(stepReason(s), color = c.text2, style = small)
        }
    }
    val spoken = "${s.spokenTime(now, zone)}, ${s.text}, ${stepReason(s)}"
    val row = Modifier
        .fillMaxWidth()
        .padding(vertical = 6.dp)
        .clearAndSetSemantics { contentDescription = spoken }
        .testTag("planStep")
    if (isLargeText()) {
        Column(row, Arrangement.spacedBy(2.dp)) {
            time(Modifier)
            what(Modifier)
        }
    } else {
        Row(row, Arrangement.spacedBy(12.dp)) {
            // Die Spalte wächst mit der Schrift, damit „19:00–11:30“ immer in eine Zeile passt.
            time(Modifier.width((92 * LocalDensity.current.fontScale).dp))
            what(Modifier.weight(1f))
        }
    }
}

/** Wer es vorgibt, dazu der mittlere Preis und der Ladestand am Ende, wenn der Plan sie nennt. */
fun stepReason(s: PlanStep): String = listOfNotNull(
    s.origin?.title,
    s.averageCt?.let { if (s.priceEstimated) tr("%@ geschätzt", Format.ct(it)) else Format.ct(it) },
    s.socPct?.let { tr("Akku bis %@", Format.percent(it)) },
    // Umbruch nur zwischen den Angaben, nie in einer.
).joinToString("\u00A0· ") { it.replace(' ', '\u00A0') }
