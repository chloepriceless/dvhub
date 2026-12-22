// Form.kt: Bausteine der Bedien-Seiten (E-Auto, Zeitplan). Wie WriteSupport.swift.

package capital.bikinibottom.dvhub.ui.design

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TimeInput
import androidx.compose.material3.rememberTimePickerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.WriteFeedback
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import capital.bikinibottom.dvhub.shared.Format
import kotlin.math.roundToInt

/** Überzeile und rechts der Zustand; bei großer Schrift darunter. */
@Composable
fun CardHead(title: String, icon: ImageVector, tint: Color, pill: String? = null, pillTint: Color = tint) {
    FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween, itemVerticalAlignment = Alignment.CenterVertically) {
        Eyebrow(title, icon = icon, tint = tint)
        if (pill != null) Pill(pill, tint = pillTint)
    }
}

@Composable
fun Buttons(content: @Composable RowScope.() -> Unit) = FlowRow(
    Modifier.fillMaxWidth(), Arrangement.spacedBy(10.dp), itemVerticalAlignment = Alignment.CenterVertically,
) { content() }

/** Bezeichnung links, Bedienelement rechts; bei großer Schrift darunter. */
@Composable
fun FieldRow(title: String, modifier: Modifier = Modifier, control: @Composable () -> Unit) {
    val text: @Composable (Modifier) -> Unit = { Text(title, it, Brand.colors.text, style = MaterialTheme.typography.bodyMedium) }
    if (isLargeText()) {
        Column(modifier.fillMaxWidth()) { text(Modifier); control() }
    } else {
        Row(modifier.fillMaxWidth().heightIn(min = 48.dp), Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
            text(Modifier.weight(1f))
            control()
        }
    }
}

@Composable
fun SwitchRow(title: String, checked: Boolean, enabled: Boolean, tag: String, change: (Boolean) -> Unit) {
    Row(
        Modifier
            .fillMaxWidth()
            .toggleable(checked, enabled = enabled, role = Role.Switch, onValueChange = change)
            .heightIn(min = 48.dp)
            .testTag(tag),
        Arrangement.spacedBy(12.dp),
        Alignment.CenterVertically,
    ) {
        Text(title, Modifier.weight(1f), Brand.colors.text, style = MaterialTheme.typography.bodyMedium)
        Switch(checked, null, enabled = enabled)
    }
}

/** Bezeichnung und Wert über einem Schieber. */
@Composable
fun SliderField(
    title: String, shown: String, value: Double, range: ClosedRange<Double>, enabled: Boolean, tag: String,
    change: (Double) -> Unit,
) {
    Column {
        FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween) {
            Text(title, color = Brand.colors.text, style = MaterialTheme.typography.bodyMedium)
            MetricValue(shown, style = MaterialTheme.typography.bodyLarge)
        }
        Slider(
            value.toFloat(), { change(it.toDouble()) },
            Modifier.testTag(tag).semantics { contentDescription = title; stateDescription = shown },
            enabled, range.start.toFloat()..range.endInclusive.toFloat(),
        )
    }
}

/** Prozentwert in Schritten von 5. Ein krummer Wert der Anlage bleibt, bis man den Schieber bewegt. */
@Composable
fun PercentField(title: String, value: Double, enabled: Boolean, tag: String, from: Int = 10, change: (Double) -> Unit) = SliderField(
    title, Format.percent(value), value, from.toDouble()..100.0, enabled, tag,
) { change((it / 5).roundToInt() * 5.0) }

/** Uhrzeit „HH:MM“ der Anlage, ohne Zeitzone. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TimeField(title: String, time: String, enabled: Boolean, tag: String, change: (String) -> Unit) {
    var open by remember { mutableStateOf(false) }
    FieldRow(title) {
        OutlinedButton({ open = true }, Modifier.testTag(tag).semantics { contentDescription = "$title $time" }, enabled) { Text(time) }
    }
    if (!open) return
    val (hour, minute) = (ScheduleEdit.normalizeTime(time) ?: "00:00").split(":").map(String::toInt)
    val picker = rememberTimePickerState(hour, minute, is24Hour = true)
    AlertDialog(
        onDismissRequest = { open = false },
        title = { Text(title) },
        text = { TimeInput(picker) },
        confirmButton = {
            TextButton({ open = false; change("%02d:%02d".format(picker.hour, picker.minute)) }, Modifier.testTag("$tag.ok")) { Text(tr("Übernehmen")) }
        },
        dismissButton = { TextButton({ open = false }) { Text(tr("Abbrechen")) } },
    )
}

/** Eine von wenigen Möglichkeiten nebeneinander. */
@Composable
fun <T> ChoiceRow(options: List<Pair<T, String>>, selected: T, enabled: Boolean, tag: String, choose: (T) -> Unit) {
    FlowRow(Modifier.testTag(tag), Arrangement.spacedBy(8.dp)) {
        for ((value, name) in options) FilterChip(value == selected, { choose(value) }, { Text(name) }, enabled = enabled)
    }
}

/** Eine von mehreren Möglichkeiten aus einer Liste. */
@Composable
fun <T> MenuField(title: String, options: List<Pair<T, String>>, selected: T, enabled: Boolean, tag: String, choose: (T) -> Unit) {
    var open by remember { mutableStateOf(false) }
    FieldRow(title) {
        Box {
            OutlinedButton({ open = true }, Modifier.testTag(tag), enabled) { Text(options.firstOrNull { it.first == selected }?.second.orEmpty()) }
            DropdownMenu(open, { open = false }) {
                for ((value, name) in options) DropdownMenuItem({ Text(name) }, { open = false; choose(value) })
            }
        }
    }
}

/** Zahl mit Einheit. */
@Composable
fun NumberField(title: String, unit: String, text: String, enabled: Boolean, tag: String, change: (String) -> Unit) {
    FieldRow(title) {
        OutlinedTextField(
            text, change, Modifier.width(150.dp).testTag(tag).semantics { contentDescription = title }, enabled,
            textStyle = MaterialTheme.typography.bodyLarge.tabular.copy(textAlign = TextAlign.End, color = Brand.colors.text),
            suffix = { Text(unit, Modifier.padding(start = 4.dp)) }, singleLine = true,
            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal),
        )
    }
}

@Composable
fun FormNote(text: String) = Text(text, color = Brand.colors.text2, style = MaterialTheme.typography.bodySmall)

/** Zeile mit Symbol: Warnung, Hinweis, Ergebnis. */
@Composable
fun IconLine(text: String, icon: ImageVector, tint: Color, modifier: Modifier = Modifier, color: Color = tint, bold: Boolean = false) {
    Row(modifier.semantics(mergeDescendants = true) {}, Arrangement.spacedBy(8.dp)) {
        Icon(icon, null, Modifier.padding(top = 1.dp).size(18.dp), tint)
        Text(text, color = color, style = MaterialTheme.typography.bodyMedium, fontWeight = if (bold) FontWeight.SemiBold else null)
    }
}

/** Läuft gerade, gespeichert oder Fehler. */
@Composable
fun WriteStatus(busy: Boolean, feedback: WriteFeedback?, tag: String) {
    val c = Brand.colors
    if (busy) {
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp), verticalAlignment = Alignment.CenterVertically) {
            CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
            Text(tr("Wird gespeichert …"), color = c.text2, style = MaterialTheme.typography.bodyMedium)
        }
    } else if (feedback != null) {
        IconLine(
            feedback.text, if (feedback.ok) Symbols.Check else Symbols.Warning, if (feedback.ok) c.green else c.orange,
            Modifier.semantics { liveRegion = LiveRegionMode.Polite }.testTag(tag),
        )
    }
}

/** Editor auf der Seite selbst, abgesetzt von der Karte. */
@Composable
fun EditorBox(content: @Composable ColumnScope.() -> Unit) = Column(
    Modifier.fillMaxWidth().background(Brand.colors.text.copy(alpha = 0.06f), RoundedCornerShape(14.dp)).padding(12.dp),
    Arrangement.spacedBy(8.dp),
    content = content,
)
