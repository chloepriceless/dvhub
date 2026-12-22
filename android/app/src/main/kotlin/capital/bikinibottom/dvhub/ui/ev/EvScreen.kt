// EvScreen.kt: E-Auto. Zustand, Ladeplan, Sofort laden, Planung, Einmal-Ziel und Wochenplan.
// Wie EVView.swift; alles steht auf der Seite selbst.

package capital.bikinibottom.dvhub.ui.ev

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DatePicker
import androidx.compose.material3.DatePickerDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.SelectableDates
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberDatePickerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.core.EvSwitch
import capital.bikinibottom.dvhub.core.overrideEv
import capital.bikinibottom.dvhub.core.saveEv
import capital.bikinibottom.dvhub.core.saveEvWeek
import capital.bikinibottom.dvhub.core.setEvSwitch
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.EVEdit
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.plant.EditResult
import capital.bikinibottom.dvhub.plant.OverrideOutcome
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.CloseEditor
import capital.bikinibottom.dvhub.ui.ConfirmDialog
import capital.bikinibottom.dvhub.ui.ControlHint
import capital.bikinibottom.dvhub.ui.WriteDesk
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.ChoiceRow
import capital.bikinibottom.dvhub.ui.design.EditorBox
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.FieldRow
import capital.bikinibottom.dvhub.ui.design.FormNote
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.Hairline
import capital.bikinibottom.dvhub.ui.design.IconLine
import capital.bikinibottom.dvhub.ui.design.MenuField
import capital.bikinibottom.dvhub.ui.design.MetricValue
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.PercentField
import capital.bikinibottom.dvhub.ui.design.Pill
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.SliderField
import capital.bikinibottom.dvhub.ui.design.SwitchRow
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.TimeField
import capital.bikinibottom.dvhub.ui.design.ValueRow
import capital.bikinibottom.dvhub.ui.design.WriteStatus
import capital.bikinibottom.dvhub.ui.design.isLargeText
import capital.bikinibottom.dvhub.ui.design.tabular
import capital.bikinibottom.dvhub.ui.rememberNow
import capital.bikinibottom.dvhub.ui.rememberWriteDesk
import kotlinx.coroutines.delay
import java.time.DayOfWeek
import java.time.Instant
import java.time.LocalDate
import java.time.LocalTime
import java.time.ZoneId
import java.time.ZoneOffset
import java.time.format.TextStyle

/** Je Formular ein eigenes Ergebnis, dort wo man getippt hat. */
private const val SWITCH = "ev.switch"
private const val PLANNING = "ev.planning"
private const val ONCE = "ev.once"
private const val CHARGE = "ev.charge"
private const val WEEK = "ev.week"

@Composable
fun EvScreen(controller: SystemController, plant: PlantUiState, padding: PaddingValues, confirm: suspend (String) -> Boolean) {
    val desk = rememberWriteDesk(controller, plant, confirm)
    val now by rememberNow()
    val zone = ZoneId.systemDefault()
    LaunchedEffect(controller, plant.isOnline) {
        while (plant.isOnline) {
            controller.refreshEv()
            delay(60_000)
        }
    }
    val ev = plant.extras.ev
    AuroraPage(padding) { wide ->
        ControlHint(plant)
        if (ev == null) {
            val text = plant.extras.evError ?: if (plant.isOnline) null else tr("Das E-Auto braucht eine Verbindung zur Anlage.")
            if (text != null) NoticeBanner(text, tint = Brand.colors.violet)
            else CircularProgressIndicator(Modifier.align(Alignment.CenterHorizontally).padding(48.dp))
            return@AuroraPage
        }
        val spacing = Arrangement.spacedBy(14.dp)
        val first: @Composable () -> Unit = {
            VehicleCard(ev, now, zone)
            ChargePlanCard(ev, now, zone)
            ChargeNowCard(controller, desk, ev, now, zone)
        }
        val once: @Composable () -> Unit = { OnceCard(controller, desk, ev, now, zone) }
        if (wide) {
            Row(Modifier.fillMaxWidth(), spacing) {
                Column(Modifier.weight(1f), spacing) { first(); once() }
                Column(Modifier.weight(1f), spacing) { PlanningCard(controller, desk, ev); WeekCard(controller, desk, ev) }
            }
        } else {
            first()
            PlanningCard(controller, desk, ev)
            once()
            WeekCard(controller, desk, ev)
        }
        FormNote(tr("Die E-Auto-Planung baut auf EOS auf und braucht DVhub Pro. Fahrzeug und Wallbox richtest du in DVhub ein."))
    }
}

/** Überzeile und rechts der Zustand; bei großer Schrift darunter. */
@Composable
private fun CardHead(title: String, icon: ImageVector, tint: Color, pill: String? = null, pillTint: Color = tint) {
    FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween, itemVerticalAlignment = Alignment.CenterVertically) {
        Eyebrow(title, icon = icon, tint = tint)
        if (pill != null) Pill(pill, tint = pillTint)
    }
}

@Composable
private fun Buttons(content: @Composable RowScope.() -> Unit) = FlowRow(
    Modifier.fillMaxWidth(), Arrangement.spacedBy(10.dp), itemVerticalAlignment = Alignment.CenterVertically,
) { content() }

// ── Fahrzeug ────────────────────────────────────────────────────────────────

@Composable
private fun VehicleCard(ev: EVState, now: Instant, zone: ZoneId) {
    val c = Brand.colors
    val v = ev.vehicle
    val charging = v.charging == true
    val connected = v.connected == true || v.plugged == true
    val unknown = v.connected == null && v.plugged == null && v.charging == null
    val tint = if (charging) c.green else if (connected) c.cyan else c.dim
    val state = when {
        charging -> tr("lädt")
        connected -> tr("angesteckt")
        unknown -> tr("unbekannt")
        else -> tr("nicht angesteckt")
    }
    GlassCard(Modifier.testTag("ev.vehicle"), tint = tint) {
        CardHead(v.title?.takeIf { it.isNotEmpty() } ?: tr("E-Auto"), Symbols.Car, tint, state)
        FlowRow(Modifier.fillMaxWidth(), Arrangement.spacedBy(10.dp), itemVerticalAlignment = Alignment.CenterVertically) {
            MetricValue(Format.percent(v.socPct), Modifier.testTag("ev.soc"), MaterialTheme.typography.displaySmall)
            v.rangeKm?.let { Text("${Format.number(it, 0)} km", color = c.text2, style = MaterialTheme.typography.bodyMedium) }
            v.chargePowerW?.takeIf { charging && it > 0 }?.let { MetricValue(Format.power(it), style = MaterialTheme.typography.titleMedium, color = c.green) }
        }
        ValueRow(
            tr("Nächste Abfahrt"), ev.nextDeparture?.let { evWhen(it, now, zone) } ?: tr("keine geplant"),
            hint = ev.nextTargetSocPct?.takeIf { ev.nextDeparture != null }?.let { tr("mindestens %@", Format.percent(it)) },
        )
        if (ev.lastCommandError != null) NoticeBanner(tr("Der letzte Befehl an die Wallbox ist fehlgeschlagen."), icon = Symbols.Warning)
    }
}

// ── Sofort laden ────────────────────────────────────────────────────────────

@Composable
private fun ChargeNowCard(controller: SystemController, desk: WriteDesk, ev: EVState, now: Instant, zone: ZoneId) {
    val c = Brand.colors
    val limits = ev.overrideLimits
    var power by rememberSaveable { mutableStateOf<Double?>(null) }
    var minutes by rememberSaveable { mutableIntStateOf(0) }
    var asking by rememberSaveable { mutableStateOf<OverrideOutcome.Action?>(null) }
    // Beim ersten Mal die höchste Leistung, danach in den Grenzen der Wallbox.
    val watts = limits?.let { (power ?: it.maxPowerW).coerceIn(it.minPowerW, it.maxPowerW) }
    val duration = if (minutes == 0) tr("bis zum Abstecken oder Beenden") else chargeDurations.first { it.first == minutes }.second

    GlassCard(Modifier.testTag("ev.chargeCard"), tint = c.orange) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            val o = ev.activeOverride
            CardHead(tr("Sofort laden"), Symbols.Bolt, c.orange, o?.let { if (it.stop) tr("gestoppt") else tr("aktiv") })
            if (o != null) {
                val until = o.until?.let { tr("bis %@", evWhen(it, now, zone, inSentence = true)) } ?: tr("bis zum Abstecken oder Beenden")
                Text(
                    if (o.stop) tr("Laden ist gestoppt %@.", until)
                    else tr("Sofort laden mit %@ ist eingestellt %@.", Format.power(o.powerW), until),
                    Modifier.testTag("ev.overrideActive"), fontWeight = FontWeight.SemiBold,
                )
                FormNote(tr("Solange das gilt, folgt die Wallbox nicht dem Plan von EOS."))
                Button({ asking = OverrideOutcome.Action.END }, Modifier.testTag("ev.overrideEnd"), desk.canEdit) { Text(tr("Beenden")) }
            } else if (!ev.chargerConfigured || limits == null || watts == null) {
                FormNote(tr("Dafür braucht DVhub eine Wallbox, die es steuern kann."))
            } else {
                FormNote(tr("Jetzt laden, egal was EOS plant – oder das Laden anhalten."))
                if (limits.maxPowerW > limits.minPowerW) {
                    // Ohne Raster: Mit festen Schritten wäre der krumme Höchstwert der Wallbox nicht zu erreichen.
                    SliderField(
                        tr("Ladeleistung"), Format.power(watts), watts, limits.minPowerW..limits.maxPowerW, desk.mayControl, "ev.chargePower",
                    ) { power = it }
                } else {
                    ValueRow(tr("Ladeleistung"), Format.power(limits.maxPowerW))
                }
                MenuField(tr("Dauer"), chargeDurations, minutes, desk.mayControl, "ev.chargeDuration") { minutes = it }
                Buttons {
                    Button({ asking = OverrideOutcome.Action.CHARGE }, Modifier.testTag("ev.chargeNow"), desk.canEdit) { Text(tr("Sofort laden")) }
                    OutlinedButton({ asking = OverrideOutcome.Action.STOP }, Modifier.testTag("ev.chargeStop"), desk.canEdit) { Text(tr("Laden stoppen")) }
                }
            }
            WriteStatus(desk.busy(CHARGE), desk.feedback(CHARGE), "ev.chargeStatus")
        }
    }
    asking?.let { action ->
        val title = when (action) {
            OverrideOutcome.Action.CHARGE -> tr("Sofort laden")
            OverrideOutcome.Action.STOP -> tr("Laden stoppen")
            OverrideOutcome.Action.END -> tr("Beenden und EOS wieder planen lassen")
        }
        ConfirmDialog(
            title = "$title?",
            text = when (action) {
                OverrideOutcome.Action.CHARGE -> tr(
                    "Die Wallbox lädt mit %@ – egal, was EOS plant und was der Strom gerade kostet. Dauer: %@.", Format.power(watts), duration,
                )
                OverrideOutcome.Action.STOP -> tr(
                    "Die Wallbox lädt nicht – egal, was EOS plant. Auch ein Mindest-Ladestand zur Abfahrt wird dann nicht geladen. Dauer: %@.", duration,
                )
                OverrideOutcome.Action.END -> tr("Danach gilt wieder der Plan von EOS.")
            },
            confirm = if (action == OverrideOutcome.Action.END) tr("Beenden") else title,
            destructive = action == OverrideOutcome.Action.STOP,
            onClose = { asking = null },
            onConfirm = {
                val time = minutes.takeIf { it > 0 }
                val body = when (action) {
                    OverrideOutcome.Action.CHARGE -> watts?.let { EVEdit.chargeNow(it, time) }
                    OverrideOutcome.Action.STOP -> EVEdit.stopCharging(time)
                    OverrideOutcome.Action.END -> null
                }
                if (body != null || action == OverrideOutcome.Action.END) {
                    desk.run(CHARGE, title) { overrideEv(action, body, controller::adoptEv) }
                }
            },
        )
    }
}

// ── Planung ─────────────────────────────────────────────────────────────────

@Composable
private fun PlanningCard(controller: SystemController, desk: WriteDesk, ev: EVState) {
    val c = Brand.colors
    val fresh = PlanningDraft.of(ev)
    var base by rememberSaveable { mutableStateOf(fresh) }
    var draft by rememberSaveable { mutableStateOf(fresh) }
    LaunchedEffect(fresh) {
        draft = draft.rebased(base, fresh)
        base = fresh
    }
    val body = draft.body(base)

    @Composable
    fun switch(sw: EvSwitch, title: String, tag: String): Boolean {
        // Zeigt den Stand der Anlage; nur während des Speicherns den gewünschten Wert.
        val seen = sw.value(ev)
        val shown = desk.running?.takeIf { it.form == "$SWITCH.$sw" }?.wanted ?: seen
        SwitchRow(title, shown, desk.canEdit, tag) { on ->
            EvSwitch.entries.forEach { desk.clear("$SWITCH.$it") }
            desk.run("$SWITCH.$sw", sw.reason(on), on) { setEvSwitch(sw, on, seen, controller::adoptEv) }
        }
        WriteStatus(desk.busy("$SWITCH.$sw"), desk.feedback("$SWITCH.$sw"), "$tag.status")
        return shown
    }

    GlassCard(Modifier.testTag("ev.planning"), tint = c.violet) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Eyebrow(tr("Planung"), icon = Symbols.Plan, tint = c.violet)
            val planned = switch(EvSwitch.OPTIMIZE, tr("Auto bei EOS mitplanen"), "ev.optimize")
            if (planned) switch(EvSwitch.ONLY_WHEN_PLUGGED, tr("Nur planen, wenn angesteckt"), "ev.onlyPlugged")
            Hairline()
            SwitchRow(tr("Abfahrten planen"), draft.departures, desk.mayControl, "ev.departures") { draft = draft.copy(departures = it) }
            PercentField(tr("Mindest-Ladestand bis zur Abfahrt"), draft.minSoc.toDouble(), desk.mayControl, "ev.minSoc") {
                draft = draft.copy(minSoc = it.toInt())
            }
            FormNote(tr("So voll ist das Auto zur Abfahrt mindestens – auch wenn der Strom gerade teuer ist."))
            SwitchRow(tr("Weiter laden, wenn es günstig ist"), draft.maxOn, desk.mayControl, "ev.maxOn") { draft = draft.copy(maxOn = it) }
            if (draft.maxOn) {
                PercentField(tr("Höchstens bis"), draft.maxSoc.toDouble(), desk.mayControl, "ev.maxSoc") { draft = draft.copy(maxSoc = it.toInt()) }
                FormNote(tr("Über dem Mindest-Ladestand lädt EOS nur, wenn es sich lohnt. Bei diesem Stand beendet DVhub das Laden."))
            }
            if (draft.maxBelowMin) IconLine(tr("Der Höchststand liegt unter dem Mindest-Ladestand."), Symbols.Warning, c.orange)
            if (body != null) {
                IconLine(
                    tr("Noch nicht gespeichert – erst „Speichern“ übernimmt die Änderung."), Symbols.Info, c.orange,
                    Modifier.testTag("ev.unsaved"), bold = true,
                )
            }
            Buttons {
                Button(
                    { if (body != null) desk.run(PLANNING, tr("E-Auto-Planung ändern")) { saveEv(body, controller::adoptEv) } },
                    Modifier.testTag("ev.save"), desk.canEdit && body != null && !draft.maxBelowMin,
                ) { Text(tr("Speichern")) }
                if (body != null) TextButton({ draft = base }, enabled = !desk.busy(PLANNING)) { Text(tr("Verwerfen")) }
            }
            WriteStatus(desk.busy(PLANNING), desk.feedback(PLANNING).takeIf { body == null || it?.ok == false }, "ev.status")
        }
    }
}

// ── Einmal-Ziel ─────────────────────────────────────────────────────────────

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun OnceCard(controller: SystemController, desk: WriteDesk, ev: EVState, now: Instant, zone: ZoneId) {
    val c = Brand.colors
    val start = ev.once?.takeIf { it > now }?.atZone(zone)
    var day by rememberSaveable(ev.once) { mutableStateOf(start?.toLocalDate() ?: now.atZone(zone).toLocalDate().plusDays(1)) }
    var time by rememberSaveable(ev.once) { mutableStateOf(start?.let { "%02d:%02d".format(it.hour, it.minute) } ?: "07:00") }
    var soc by rememberSaveable(ev.onceMinSocPct) { mutableStateOf(ev.onceMinSocPct ?: 80.0) }
    var picking by remember { mutableStateOf(false) }
    val at = day.atTime(LocalTime.parse(time)).atZone(zone).toInstant()

    GlassCard(Modifier.testTag("ev.onceCard"), tint = c.violet) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            val once = ev.once
            CardHead(tr("Einmal-Ziel"), Symbols.Clock, c.violet, tr("aktiv").takeIf { once != null }, c.yellow)
            if (once != null) {
                Text(
                    tr("Bis %@ mindestens %@.", evWhen(once, now, zone, inSentence = true), Format.percent(ev.onceMinSocPct ?: ev.nextTargetSocPct)),
                    Modifier.testTag("ev.onceActive"), fontWeight = FontWeight.SemiBold,
                )
                FormNote(tr("Das Einmal-Ziel gilt einmal und ersetzt die nächste Abfahrt aus dem Wochenplan. Danach gilt wieder der Wochenplan."))
                TextButton(
                    { desk.run(ONCE, tr("Einmal-Ziel löschen")) { saveEv(EVEdit.clearOnce(), controller::adoptEv) } },
                    Modifier.testTag("ev.onceClear"), desk.canEdit,
                ) { Text(tr("Einmal-Ziel löschen"), color = if (desk.canEdit) c.red else c.dim) }
            } else {
                FormNote(tr("Für eine Fahrt außer der Reihe: bis zu einem Zeitpunkt einmal auf einen bestimmten Stand laden."))
            }
            FieldRow(tr("Tag der Abfahrt")) {
                OutlinedButton({ picking = true }, Modifier.testTag("ev.onceDay"), desk.mayControl) {
                    Text(Format.day(day, now.atZone(zone).toLocalDate()))
                }
            }
            TimeField(tr("Uhrzeit der Abfahrt"), time, desk.mayControl, "ev.onceTime") { time = it }
            PercentField(tr("Ladestand zur Abfahrt"), soc, desk.mayControl, "ev.onceSoc") { soc = it }
            if (at <= now) IconLine(tr("Die Abfahrt muss in der Zukunft liegen."), Symbols.Warning, c.orange)
            OutlinedButton(
                {
                    EVEdit.once(at, soc, Instant.now())?.let { body ->
                        desk.run(ONCE, tr("Einmal-Ziel setzen")) { saveEv(body, controller::adoptEv) }
                    }
                },
                Modifier.testTag("ev.onceSet"), desk.canEdit && at > now,
            ) { Text(if (once == null) tr("Einmal-Ziel setzen") else tr("Einmal-Ziel ändern")) }
            WriteStatus(desk.busy(ONCE), desk.feedback(ONCE), "ev.onceStatus")
        }
    }
    if (picking) {
        // Der Kalender rechnet in UTC-Tagen.
        val today = now.atZone(zone).toLocalDate()
        val picker = rememberDatePickerState(
            day.atStartOfDay().toInstant(ZoneOffset.UTC).toEpochMilli(),
            selectableDates = object : SelectableDates {
                override fun isSelectableDate(utcTimeMillis: Long) = utcDay(utcTimeMillis) >= today
            },
        )
        DatePickerDialog(
            onDismissRequest = { picking = false },
            confirmButton = {
                TextButton({ picking = false; picker.selectedDateMillis?.let { day = utcDay(it) } }) { Text(tr("Übernehmen")) }
            },
            dismissButton = { TextButton({ picking = false }) { Text(tr("Abbrechen")) } },
        ) { DatePicker(picker) }
    }
}

private fun utcDay(ms: Long): LocalDate = Instant.ofEpochMilli(ms).atZone(ZoneOffset.UTC).toLocalDate()

// ── Wochenplan ──────────────────────────────────────────────────────────────

private fun weekday(day: Int): String = DayOfWeek.of(day).getDisplayName(TextStyle.FULL_STANDALONE, Format.locale)

@Composable
private fun WeekCard(controller: SystemController, desk: WriteDesk, ev: EVState) {
    val c = Brand.colors
    var form by rememberSaveable { mutableStateOf<WeekForm?>(null) }
    var removing by rememberSaveable { mutableStateOf<WeekForm?>(null) }
    var choosing by remember { mutableStateOf(false) }
    desk.CloseEditor(WEEK) { form = null }
    val open = { next: WeekForm? -> desk.clear(WEEK); form = next }

    GlassCard(Modifier.testTag("ev.weekCard"), tint = c.violet) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            CardHead(tr("Wochenplan"), Symbols.Calendar, c.violet, tr("aus").takeIf { !ev.departureEnabled }, c.dim)
            if (ev.week.isEmpty()) FormNote(tr("Noch keine Abfahrten. Mit „Abfahrt hinzufügen“ legst du die erste an."))
            Rows(ev.week.map { row ->
                {
                    val opened = form?.index == row.index
                    WeekRow(row, ev, opened, desk.mayControl) { open(if (opened) null else WeekForm.of(row, ev)) }
                    form?.takeIf { opened }?.let { f ->
                        WeekEditor(controller, desk, ev, f, { form = it }, { open(null) }, { removing = f }.takeIf { row.hasDeparture })
                    }
                }
            })
            val new = form?.takeIf { it.index == null }
            if (new != null) {
                WeekEditor(controller, desk, ev, new, { form = it }, { open(null) }, null)
            } else if (desk.mayControl) {
                Box {
                    TextButton(
                        { choosing = true }, Modifier.testTag("ev.week.add"),
                        desk.canEdit && ev.week.count { it.hasDeparture } < EVEdit.MAX_WEEKLY_DEPARTURES,
                    ) {
                        Icon(Symbols.Add, null, Modifier.size(18.dp))
                        Text(tr("Abfahrt hinzufügen"), Modifier.padding(start = 6.dp))
                    }
                    DropdownMenu(choosing, { choosing = false }) {
                        for (day in 1..7) DropdownMenuItem({ Text(weekday(day)) }, { choosing = false; open(WeekForm.new(day, ev)) })
                    }
                }
            }
            if (!ev.departureEnabled) FormNote(tr("Der Wochenplan ist ausgeschaltet („Abfahrten planen“). Ein Einmal-Ziel gilt trotzdem."))
            WriteStatus(desk.busy(WEEK), desk.feedback(WEEK), "ev.weekStatus")
        }
    }
    removing?.let { f ->
        ConfirmDialog(
            title = tr("Abfahrt löschen?"), text = "${weekday(f.day)} ${f.departure}", confirm = tr("Abfahrt löschen"),
            onClose = { removing = null },
            onConfirm = { desk.run(WEEK, tr("Abfahrt löschen")) { saveEvWeek(f::removal, controller::adoptEv) } },
        )
    }
}

@Composable
private fun WeekRow(row: EVState.WeekRow, ev: EVState, opened: Boolean, editable: Boolean, toggle: () -> Unit) {
    val c = Brand.colors
    val target = Format.percent(row.minSocPct ?: ev.defaultMinSocPct)
    val value = if (row.hasDeparture) "${row.departure} · $target" else tr("keine Abfahrt")
    val spoken = if (row.hasDeparture) tr("%@ · mind. %@", row.departure, target) else value
    Row(
        Modifier
            .fillMaxWidth()
            .clickable(editable, if (opened) tr("Schließen") else tr("Ändern"), Role.Button, onClick = toggle)
            .semantics(mergeDescendants = true) {}
            .heightIn(min = 48.dp)
            .testTag("ev.week.${row.index}"),
        Arrangement.spacedBy(8.dp),
        Alignment.CenterVertically,
    ) {
        val large = isLargeText()
        val names: @Composable (Modifier) -> Unit = { m ->
            Column(m) {
                Text(weekday(row.day), style = MaterialTheme.typography.bodyMedium)
                weekRowDetail(row)?.let { Text(it, color = c.text2, style = MaterialTheme.typography.bodySmall) }
            }
        }
        val time: @Composable () -> Unit = {
            Text(
                value, Modifier.semantics { contentDescription = spoken }, if (row.hasDeparture) c.text else c.dim,
                style = MaterialTheme.typography.bodyMedium.tabular, fontWeight = FontWeight.SemiBold,
            )
        }
        if (large) Column(Modifier.weight(1f)) { names(Modifier); time() } else { names(Modifier.weight(1f)); time() }
        if (editable) Icon(Symbols.Down, null, Modifier.size(16.dp).graphicsLayer { rotationZ = if (opened) 180f else 0f }, c.dim)
    }
}

@Composable
private fun WeekEditor(
    controller: SystemController, desk: WriteDesk, ev: EVState, form: WeekForm,
    edit: (WeekForm) -> Unit, close: () -> Unit, remove: (() -> Unit)?,
) {
    val c = Brand.colors
    val may = desk.mayControl
    // Dieselbe Prüfung wie beim Speichern, damit der Hinweis vorher dasteht.
    val problem = when (val change = form.change(ev)) {
        null -> EVEdit.WeekProblem.UNKNOWN_ROW
        else -> (EVEdit.weekPlan(ev, change) as? EditResult.Refused)?.problem
    }
    EditorBox {
        if (form.index == null) Text(tr("Neue Abfahrt am %@", weekday(form.day)), fontWeight = FontWeight.Bold)
        TimeField(tr("Abfahrt um"), form.departure, may, "ev.week.time") { edit(form.copy(departure = it)) }
        SwitchRow(tr("Eigenes Ziel für diese Abfahrt"), form.ownTarget, may, "ev.week.own") { edit(form.copy(ownTarget = it)) }
        if (form.ownTarget) PercentField(tr("Mindest-Ladestand"), form.minSoc, may, "ev.week.soc", from = 0) { edit(form.copy(minSoc = it)) }
        SwitchRow(tr("Verbrauch der Fahrt angeben"), form.tripOn, may, "ev.week.tripOn") { edit(form.copy(tripOn = it)) }
        if (form.tripOn) {
            PercentField(tr("Die Fahrt braucht"), form.trip, may, "ev.week.trip", from = 0) { edit(form.copy(trip = it)) }
            FormNote(tr("So viel Akku kostet die Fahrt ab dieser Abfahrt. DVhub schätzt damit, wie voll das Auto zurückkommt."))
        }
        SwitchRow(tr("„Zuhause ab“ angeben"), form.homeOn, may, "ev.week.homeOn") { edit(form.copy(homeOn = it)) }
        if (form.homeOn) {
            TimeField(tr("Zuhause ab"), form.home, may, "ev.week.home") { edit(form.copy(home = it)) }
            ChoiceRow(listOf(true to tr("am Vortag"), false to tr("am selben Tag")), form.showsPrevDay, may, "ev.week.homeDay") {
                edit(form.copy(homePrevDay = it))
            }
            FormNote(tr("Ab dann steht das Auto vor dieser Abfahrt wieder an der Wallbox – vorher kann nicht geladen werden."))
        }
        if (problem != null) IconLine(problem.message, Symbols.Warning, c.orange)
        Buttons {
            Button(
                {
                    desk.run(WEEK, if (form.index == null) tr("Abfahrt anlegen") else tr("Wochenplan ändern")) {
                        saveEvWeek(form::change, controller::adoptEv)
                    }
                },
                Modifier.testTag("ev.week.save"), desk.canEdit && problem == null,
            ) { Text(if (form.index == null) tr("Anlegen") else tr("Speichern")) }
            TextButton(close, enabled = !desk.busy(WEEK)) { Text(tr("Abbrechen")) }
            if (remove != null) {
                TextButton(remove, Modifier.testTag("ev.week.delete"), desk.canEdit) { Text(tr("Löschen"), color = if (desk.canEdit) c.red else c.dim) }
            }
        }
    }
}
