// WriteDesk.kt: verbindet ein Formular mit der Bestätigung am Gerät und mit `PlantWrites`.

package capital.bikinibottom.dvhub.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import capital.bikinibottom.dvhub.core.PlantAccess
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.core.WriteFeedback
import capital.bikinibottom.dvhub.core.WriteState
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Symbols
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch

class WriteDesk(
    private val controller: SystemController,
    private val plant: PlantUiState,
    private val state: WriteState,
    private val confirming: MutableState<WriteState.Running?>,
    private val scope: CoroutineScope,
    private val confirm: suspend (String) -> Boolean,
) {
    val running: WriteState.Running? get() = confirming.value ?: state.running
    val canEdit: Boolean get() = plant.canControl && plant.isOnline && running == null
    val mayControl: Boolean get() = plant.canControl
    fun busy(form: String) = running?.form == form
    fun feedback(form: String): WriteFeedback? = state.feedback[form]
    fun clear(form: String) = controller.writes.clear(form)

    /** Erst am Gerät bestätigen, dann `work`. Bricht die Abfrage ab, geht nichts hinaus. */
    fun run(form: String, reason: String, wanted: Boolean? = null, work: suspend PlantAccess.() -> WriteFeedback) {
        if (!canEdit) return
        confirming.value = WriteState.Running(form, wanted)
        scope.launch {
            try {
                val allowed = !controller.confirmsOnDevice || confirm(tr("%@ an %@", reason, plant.credentials.boxName))
                if (allowed) controller.writes.start(form, wanted, work) else controller.writes.notConfirmed(form)
            } finally {
                confirming.value = null
            }
        }
    }
}

@Composable
fun rememberWriteDesk(controller: SystemController, plant: PlantUiState, confirm: suspend (String) -> Boolean): WriteDesk {
    val state by controller.writes.state.collectAsStateWithLifecycle()
    val confirming = remember(controller) { mutableStateOf<WriteState.Running?>(null) }
    return WriteDesk(controller, plant, state, confirming, rememberCoroutineScope(), confirm)
}

/** Schließt den Editor, wenn gespeichert ist oder der Entwurf nicht mehr zur Anlage passt. */
@Composable
fun WriteDesk.CloseEditor(form: String, close: () -> Unit) {
    val done = feedback(form)?.closesEditor == true
    LaunchedEffect(done) { if (done) close() }
}

/** Warum hier gerade nichts zu ändern ist. */
@Composable
fun ControlHint(plant: PlantUiState) = when {
    !plant.canControl -> NoticeBanner(
        tr("Dieses Gerät darf nur anzeigen. Zum Ändern in DVhub unter Einstellungen → Freigaben → „Handy-App“ die Freigabe „Anzeigen und steuern“ vergeben."),
        icon = Symbols.Lock, tint = Brand.colors.cyan,
    )
    !plant.isOnline -> NoticeBanner(tr("Ändern geht nur, wenn die Anlage verbunden ist."))
    else -> Unit
}
