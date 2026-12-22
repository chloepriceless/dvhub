// ScheduleSection.kt: Zeitplan der Steuerung bedienen. Regeln von Hand, Grundwerte, Börsenautomatik
// und „Neu planen“. Wie ScheduleView.swift.

package capital.bikinibottom.dvhub.ui.plan

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.PlantAccess
import capital.bikinibottom.dvhub.core.ScheduleBoard
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.core.WriteFeedback
import capital.bikinibottom.dvhub.core.replan
import capital.bikinibottom.dvhub.core.saveAutomation
import capital.bikinibottom.dvhub.core.saveDefaults
import capital.bikinibottom.dvhub.core.saveRule
import capital.bikinibottom.dvhub.core.toggleRule
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.double
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import capital.bikinibottom.dvhub.plant.ScheduleRule
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.CloseEditor
import capital.bikinibottom.dvhub.ui.ConfirmDialog
import capital.bikinibottom.dvhub.ui.WriteDesk
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.Buttons
import capital.bikinibottom.dvhub.ui.design.CardHead
import capital.bikinibottom.dvhub.ui.design.ChoiceRow
import capital.bikinibottom.dvhub.ui.design.EditorBox
import capital.bikinibottom.dvhub.ui.design.FormNote
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.IconLine
import capital.bikinibottom.dvhub.ui.design.NumberField
import capital.bikinibottom.dvhub.ui.design.PercentField
import capital.bikinibottom.dvhub.ui.design.Pill
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.SwitchRow
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.TimeField
import capital.bikinibottom.dvhub.ui.design.ValueRow
import capital.bikinibottom.dvhub.ui.design.WriteStatus
import capital.bikinibottom.dvhub.ui.design.tabular

private const val RULES = "schedule.rules"
private const val TOGGLE = "schedule.toggle"
private const val DEFAULTS = "schedule.defaults"
private const val AUTOMATION = "schedule.automation"

/** Nach jeder Änderung den Stand der Anlage lesen, auch nach einer Ablehnung. */
private fun WriteDesk.change(
    controller: SystemController, form: String, reason: String, wanted: Boolean? = null, work: suspend PlantAccess.() -> WriteFeedback,
) = run(form, reason, wanted) {
    work().also {
        controller.refreshSchedule()
        controller.refreshDetail()
    }
}

@Composable
fun ScheduleSection(controller: SystemController, desk: WriteDesk, board: ScheduleBoard, wide: Boolean) {
    val spacing = Arrangement.spacedBy(14.dp)
    if (wide) {
        Row(Modifier.fillMaxWidth(), spacing) {
            Column(Modifier.weight(1f)) { RulesCard(controller, desk, board) }
            Column(Modifier.weight(1f), spacing) { DefaultsCard(controller, desk, board); AutomationCard(controller, desk, board) }
        }
    } else {
        RulesCard(controller, desk, board)
        DefaultsCard(controller, desk, board)
        AutomationCard(controller, desk, board)
    }
}

@Composable
private fun Subtitle(text: String) =
    Text(text, Modifier.padding(top = 6.dp), style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.Bold)

// ── Regeln ──────────────────────────────────────────────────────────────────

private const val SHOWN_PLAN_RULES = 12

@Composable
private fun RulesCard(controller: SystemController, desk: WriteDesk, board: ScheduleBoard) {
    val c = Brand.colors
    val raw = board.schedule["rules"].array.orEmpty()
    val (planned, manual) = ScheduleEdit.rules(board.schedule).partition { it.isAutomation }
    var form by rememberSaveable { mutableStateOf<RuleForm?>(null) }
    var removing by rememberSaveable { mutableStateOf<RuleForm?>(null) }
    desk.CloseEditor(RULES) { form = null }
    val open = { next: RuleForm? -> desk.clear(RULES); form = next }

    GlassCard(Modifier.testTag("schedule.rules"), tint = c.violet) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            CardHead(tr("Zeitplan der Steuerung"), Symbols.Clock, c.violet)
            val active = board.schedule["active"]
            Rows(
                listOf("gridSetpointW", "minSocPct", "maxDischargeW", "chargeCurrentA").mapNotNull { target ->
                    val v = active[target]["value"].double ?: return@mapNotNull null
                    { ValueRow(tr("Jetzt: %@", targetName(target)), targetValue(target, v), hint = originName(active[target]["source"].string, raw)) }
                },
            )
            Subtitle(tr("Regeln von Hand"))
            if (manual.isEmpty()) FormNote(tr("Keine Regeln von Hand."))
            Rows(manual.map { rule ->
                {
                    val opened = form?.rowId == rule.id
                    RuleRow(controller, desk, rule) { open(if (opened) null else RuleForm.of(rule)) }
                    form?.takeIf { opened }?.let { f -> RuleEditor(controller, desk, f, { form = it }, { open(null) }) { removing = f } }
                }
            })
            val new = form?.takeIf { it.isNew }
            if (new != null) {
                RuleEditor(controller, desk, new, { form = it }, { open(null) }, null)
            } else if (desk.mayControl) {
                TextButton({ open(RuleForm()) }, Modifier.testTag("schedule.add"), desk.canEdit) {
                    Icon(Symbols.Add, null, Modifier.size(18.dp))
                    Text(tr("Regel hinzufügen"), Modifier.padding(start = 6.dp))
                }
            }
            WriteStatus(desk.busy(RULES), desk.feedback(RULES), "schedule.status")
            if (planned.isNotEmpty()) {
                Subtitle(if (planned.size == 1) tr("1 Regel aus dem Plan") else tr("%@ Regeln aus dem Plan", planned.size))
                Rows(planned.take(SHOWN_PLAN_RULES).map { rule -> { RuleRow(controller, desk, rule, null) } })
                if (planned.size > SHOWN_PLAN_RULES) FormNote(tr("… und %@ weitere", planned.size - SHOWN_PLAN_RULES))
                FormNote(
                    tr("Regeln aus dem Plan erzeugt DVhub selbst (Optimierer, Börsenautomatik). Hier lassen sie sich einzeln aus- und einschalten."),
                )
            }
        }
    }
    removing?.let { f ->
        ConfirmDialog(
            title = tr("Regel löschen?"), text = f.title, confirm = tr("Regel löschen"),
            onClose = { removing = null },
            onConfirm = { f.removal()?.let { change -> desk.change(controller, RULES, tr("Regel löschen")) { saveRule(change) } } },
        )
    }
}

@Composable
private fun RuleRow(controller: SystemController, desk: WriteDesk, rule: ScheduleRule, edit: (() -> Unit)?) {
    val c = Brand.colors
    val id = rule.ruleId
    val editable = edit != null && rule.isEditable && desk.mayControl
    Row(Modifier.fillMaxWidth().heightIn(min = 52.dp), Arrangement.spacedBy(10.dp), Alignment.CenterVertically) {
        Row(
            Modifier
                .weight(1f)
                .then(if (editable) Modifier.clickable(onClickLabel = tr("Ändern"), role = Role.Button, onClick = edit) else Modifier)
                .semantics(mergeDescendants = true) {}
                .padding(vertical = 6.dp)
                .testTag("schedule.rule.${rule.id}"),
            Arrangement.spacedBy(8.dp), Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f)) {
                Text(
                    "${rule.start}–${rule.end}", color = if (rule.enabled) c.text else c.dim,
                    style = MaterialTheme.typography.bodyMedium.tabular, fontWeight = FontWeight.SemiBold,
                )
                Text(ruleSummary(rule), color = if (rule.enabled) c.text2 else c.dim, style = MaterialTheme.typography.bodySmall)
            }
            if (editable) Icon(Symbols.Edit, null, Modifier.size(16.dp), c.dim)
        }
        if (id != null) {
            val form = "$TOGGLE.$id"
            val spoken = tr("Regel %@ bis %@ aktiv", rule.start, rule.end)
            Switch(
                desk.running?.takeIf { it.form == form }?.wanted ?: rule.enabled,
                { on ->
                    desk.clear(RULES)
                    desk.change(controller, form, if (on) tr("Regel einschalten") else tr("Regel ausschalten"), on) { toggleRule(id, on) }
                },
                Modifier.semantics { contentDescription = spoken }.testTag("schedule.toggle.$id"),
                enabled = desk.canEdit,
            )
        } else if (!rule.enabled) {
            Pill(tr("aus"), tint = c.dim)
        }
    }
    // Direkt unter der Zeile: Die Liste kann lang sein.
    if (id != null) WriteStatus(desk.busy("$TOGGLE.$id"), desk.feedback("$TOGGLE.$id"), "schedule.toggleStatus")
}

@Composable
private fun RuleEditor(
    controller: SystemController, desk: WriteDesk, form: RuleForm, edit: (RuleForm) -> Unit, close: () -> Unit, remove: (() -> Unit)?,
) {
    val c = Brand.colors
    val may = desk.mayControl
    EditorBox {
        if (form.isNew) Text(tr("Neue Regel"), fontWeight = FontWeight.Bold)
        ChoiceRow(
            listOf(ScheduleEdit.GRID_SETPOINT to tr("Netz-Sollwert"), ScheduleEdit.CHARGE_CURRENT to tr("Ladestrom")), form.target, may,
            "schedule.edit.target",
        ) { edit(form.withTarget(it)) }
        TimeField(tr("Von"), form.start, may, "schedule.edit.start") { edit(form.copy(start = it)) }
        TimeField(tr("Bis"), form.end, may, "schedule.edit.end") { edit(form.copy(end = it)) }
        if (form.isGrid) {
            Direction(form.feedIn, may) { edit(form.copy(feedIn = it)) }
            NumberField(tr("Leistung am Netzpunkt"), "W", form.amount, may, "schedule.edit.amount") { edit(form.copy(amount = typedNumber(it))) }
            if (form.offersStop) {
                SwitchRow(tr("Beenden, wenn der Akku unter einen Stand fällt"), form.stopOn, may, "schedule.edit.stop") { edit(form.copy(stopOn = it)) }
                if (form.stopOn) PercentField(tr("Akku-Stand"), form.stopSoc, may, "schedule.edit.stopSoc", from = 0) { edit(form.copy(stopSoc = it)) }
                if (form.warnsStop) {
                    IconLine(
                        tr(
                            "Beim Beziehen schaltet DVhub diese Regel ab, solange der Akku unter diesem Stand ist – sie lädt einen " +
                                "leeren Akku dann nicht. Meist ist das nicht gewollt: Schalter aus.",
                        ),
                        Symbols.Warning, c.orange, Modifier.testTag("schedule.edit.stopWarning"),
                    )
                }
            }
            FormNote(
                if (form.feedIn) {
                    tr("DVhub regelt in diesem Zeitfenster so, dass am Netzanschluss diese Leistung eingespeist wird – auch aus dem Akku.")
                } else {
                    tr("DVhub regelt in diesem Zeitfenster so, dass am Netzanschluss diese Leistung bezogen wird – der Akku lädt dann auch aus dem Netz.")
                },
            )
        } else {
            NumberField(tr("Ladestrom"), "A", form.amount, may, "schedule.edit.amount") { edit(form.copy(amount = typedNumber(it))) }
        }
        SwitchRow(tr("Regel aktiv"), form.enabled, may, "schedule.edit.enabled") { edit(form.copy(enabled = it)) }
        val problem = form.problem
        if (form.amount.isNotEmpty() && problem != null) IconLine(problem.message, Symbols.Warning, c.orange)
        Buttons {
            Button(
                {
                    form.change()?.let { change ->
                        desk.change(controller, RULES, if (form.isNew) tr("Regel anlegen") else tr("Regel ändern")) { saveRule(change) }
                    }
                },
                Modifier.testTag("schedule.edit.save"), desk.canEdit && problem == null,
            ) { Text(tr("Speichern")) }
            TextButton(close, enabled = !desk.busy(RULES)) { Text(tr("Abbrechen")) }
            if (remove != null) {
                TextButton(remove, Modifier.testTag("schedule.edit.delete"), desk.canEdit) { Text(tr("Löschen"), color = if (desk.canEdit) c.red else c.dim) }
            }
        }
    }
}

@Composable
private fun Direction(feedIn: Boolean, enabled: Boolean, choose: (Boolean) -> Unit) =
    ChoiceRow(listOf(true to tr("Einspeisen"), false to tr("Beziehen")), feedIn, enabled, "schedule.direction", choose)

// ── Grundwerte ──────────────────────────────────────────────────────────────

@Composable
private fun DefaultsCard(controller: SystemController, desk: WriteDesk, board: ScheduleBoard) {
    val c = Brand.colors
    val config = board.schedule["config"]
    var form by rememberSaveable { mutableStateOf<DefaultsForm?>(null) }
    desk.CloseEditor(DEFAULTS) { form = null }
    GlassCard(Modifier.testTag("schedule.defaults"), tint = c.violet) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            CardHead(tr("Grundwerte"), Symbols.Plan, c.violet)
            FormNote(tr("Gelten immer dann, wenn keine Regel greift."))
            val f = form
            if (f == null) {
                Rows(
                    listOfNotNull<@Composable () -> Unit>(
                        config["defaultGridSetpointW"].double?.let {
                            { ValueRow(tr("Sollwert am Netzpunkt"), Format.signedPower(it), hint = tr("+ Bezug, − Einspeisung")) }
                        },
                        config["defaultChargeCurrentA"].double?.let { { ValueRow(tr("Ladestrom"), "${Format.number(it, 0)} A") } },
                        config["defaultFeedExcessDcPv"].double?.let { { ValueRow(tr("DC-Überschuss einspeisen"), if (it == 1.0) tr("ja") else tr("nein")) } },
                    ),
                )
                if (desk.mayControl) {
                    TextButton({ desk.clear(DEFAULTS); form = DefaultsForm.of(config) }, Modifier.testTag("schedule.defaults.edit"), desk.canEdit) {
                        Text(tr("Grundwerte ändern"))
                    }
                }
            } else {
                Direction(f.feedIn, desk.mayControl) { form = f.copy(feedIn = it) }
                NumberField(tr("Sollwert am Netzpunkt"), "W", f.grid, desk.mayControl, "schedule.defaults.grid") { form = f.copy(grid = typedNumber(it)) }
                NumberField(tr("Ladestrom"), "A", f.charge, desk.mayControl, "schedule.defaults.charge") { form = f.copy(charge = typedNumber(it)) }
                if (config["defaultFeedExcessDcPv"].double != null) {
                    SwitchRow(tr("DC-Überschuss einspeisen"), f.dcFeed, desk.mayControl, "schedule.defaults.dc") { form = f.copy(dcFeed = it) }
                }
                val body = f.body(config)
                Buttons {
                    Button(
                        { if (body != null) desk.change(controller, DEFAULTS, tr("Grundwerte ändern")) { saveDefaults(body) } },
                        Modifier.testTag("schedule.defaults.save"), desk.canEdit && body != null,
                    ) { Text(tr("Speichern")) }
                    TextButton({ form = null }, enabled = !desk.busy(DEFAULTS)) { Text(tr("Abbrechen")) }
                }
            }
            WriteStatus(desk.busy(DEFAULTS), desk.feedback(DEFAULTS), "schedule.defaults.status")
        }
    }
}

// ── Börsenautomatik ─────────────────────────────────────────────────────────

@Composable
private fun AutomationCard(controller: SystemController, desk: WriteDesk, board: ScheduleBoard) {
    val c = Brand.colors
    val automation = board.automation ?: return
    val config = automation["config"] ?: return
    val on = config["enabled"].bool == true
    val fromPlant = config["maxDischargeFromPlant"].bool == true
    var form by rememberSaveable { mutableStateOf<AutomationForm?>(null) }
    desk.CloseEditor(AUTOMATION) { form = null }
    GlassCard(Modifier.testTag("schedule.automation"), tint = c.violet) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            CardHead(tr("Börsenautomatik"), Symbols.Market, c.violet, if (on) tr("an") else tr("aus"), if (on) c.green else c.dim)
            FormNote(tr("Sucht die teuersten Viertelstunden im Suchfenster und speist dann aus dem Akku ein – bis zur Reserve."))
            if (automation["optimizerEnabled"].bool == true) {
                FormNote(tr("Der Optimierer (EOS) plant bereits. Die Börsenautomatik wird dann meist nicht gebraucht."))
            }
            val f = form
            val from = config["searchWindowStart"].string
            val to = config["searchWindowEnd"].string
            val reserve = config["minSocPct"].double
            val maxW = config["maxDischargeW"].double
            if (f == null) {
                Rows(
                    listOfNotNull<@Composable () -> Unit>(
                        if (from != null && to != null) ({ ValueRow(tr("Suchfenster"), "$from–$to") }) else null,
                        reserve?.let {
                            {
                                ValueRow(
                                    tr("Reserve im Akku"), Format.percent(it),
                                    hint = automation["globalMinSocPct"].double?.let { g -> tr("Mindest-Ladestand der Anlage %@", Format.percent(g)) },
                                )
                            }
                        },
                        maxW?.let {
                            { ValueRow(tr("Höchste Entladeleistung"), Format.power(it), hint = if (fromPlant) tr("aus „Meine Anlage“ in DVhub") else null) }
                        },
                        board.schedule["smallMarketAutomation"]["generatedRuleCount"].double?.let { { ValueRow(tr("Regeln im Zeitplan"), Format.number(it, 0)) } },
                    ),
                )
                if (desk.mayControl) {
                    Buttons {
                        TextButton({ desk.clear(AUTOMATION); form = AutomationForm.of(config) }, Modifier.testTag("schedule.auto.edit"), desk.canEdit) {
                            Text(tr("Automatik ändern"))
                        }
                        TextButton(
                            { desk.change(controller, AUTOMATION, tr("Neu planen")) { replan() } }, Modifier.testTag("schedule.auto.replan"), desk.canEdit,
                        ) { Text(tr("Neu planen")) }
                    }
                }
            } else {
                SwitchRow(tr("Börsenautomatik aktiv"), f.on, desk.mayControl, "schedule.auto.on") { form = f.copy(on = it) }
                if (from != null) TimeField(tr("Suchfenster von"), f.from, desk.mayControl, "schedule.auto.from") { form = f.copy(from = it) }
                if (to != null) TimeField(tr("Suchfenster bis"), f.to, desk.mayControl, "schedule.auto.to") { form = f.copy(to = it) }
                if (reserve != null) PercentField(tr("Reserve im Akku"), f.reserve, desk.mayControl, "schedule.auto.reserve", from = 0) { form = f.copy(reserve = it) }
                if (maxW != null && !fromPlant) {
                    NumberField(tr("Höchste Entladeleistung"), "W", f.maxW, desk.mayControl, "schedule.auto.maxW") { form = f.copy(maxW = typedNumber(it)) }
                }
                val body = f.body(config)
                Buttons {
                    Button(
                        { if (body != null) desk.change(controller, AUTOMATION, tr("Börsenautomatik ändern")) { saveAutomation(body) } },
                        Modifier.testTag("schedule.auto.save"), desk.canEdit && body != null,
                    ) { Text(tr("Speichern")) }
                    TextButton({ form = null }, enabled = !desk.busy(AUTOMATION)) { Text(tr("Abbrechen")) }
                }
            }
            WriteStatus(desk.busy(AUTOMATION), desk.feedback(AUTOMATION), "schedule.auto.status")
        }
    }
}
