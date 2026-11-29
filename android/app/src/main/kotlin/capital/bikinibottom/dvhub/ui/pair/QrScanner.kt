// QrScanner.kt: liest den Kopplungs-QR-Code mit der Kamera. Bilder werden nur im Speicher
// ausgewertet, nie gespeichert oder übertragen. Kein Google-Dienst nötig.

package capital.bikinibottom.dvhub.ui.pair

import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.LocalLifecycleOwner
import capital.bikinibottom.dvhub.link.PAIR_PREFIX
import capital.bikinibottom.dvhub.link.tr
import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.LuminanceSource
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/** Liest einen QR-Code aus der Helligkeitsebene. Die Ausrichtung spielt für QR keine Rolle. */
internal object QrDecoder {
    private val hints = mapOf(
        DecodeHintType.POSSIBLE_FORMATS to listOf(BarcodeFormat.QR_CODE),
        DecodeHintType.TRY_HARDER to true,
    )

    fun decode(source: LuminanceSource): String? = read(source) ?: read(source.invert())

    private fun read(source: LuminanceSource): String? = try {
        QRCodeReader().decode(BinaryBitmap(HybridBinarizer(source)), hints).text
    } catch (_: ReaderException) {
        null
    }

    /** Nur Kopplungscodes melden; andere QR-Codes im Bild bleiben unbeachtet. */
    fun pairingText(text: String?): String? = text?.trim()?.takeIf { it.startsWith(PAIR_PREFIX) }
}

private class Analyzer(private val onCode: (String) -> Unit) : ImageAnalysis.Analyzer {
    private val delivered = AtomicBoolean(false)

    override fun analyze(image: ImageProxy) {
        image.use {
            if (delivered.get()) return
            val plane = it.planes.firstOrNull() ?: return
            val buffer = plane.buffer
            val data = ByteArray(buffer.remaining()).also(buffer::get)
            // Die letzte Zeile darf kürzer als `rowStride` sein.
            if (plane.pixelStride != 1 || data.size < plane.rowStride * (it.height - 1) + it.width) return
            val full = data.copyOf(maxOf(data.size, plane.rowStride * it.height))
            val source = PlanarYUVLuminanceSource(
                full, plane.rowStride, it.height, 0, 0, it.width, it.height, false,
            )
            val text = QrDecoder.pairingText(QrDecoder.decode(source)) ?: return
            if (delivered.compareAndSet(false, true)) onCode(text)
        }
    }
}

/** Kamerabild; meldet den ersten Kopplungscode genau einmal. `onUnavailable`: keine Kamera nutzbar. */
@Composable
fun QrScanner(onCode: (String) -> Unit, onUnavailable: () -> Unit, modifier: Modifier = Modifier) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val currentOnCode by rememberUpdatedState(onCode)
    val currentOnUnavailable by rememberUpdatedState(onUnavailable)
    val view = remember { PreviewView(context) }

    DisposableEffect(owner) {
        val main = ContextCompat.getMainExecutor(context)
        val worker = Executors.newSingleThreadExecutor()
        val future = ProcessCameraProvider.getInstance(context)
        var provider: ProcessCameraProvider? = null
        var disposed = false
        future.addListener({
            if (disposed) return@addListener
            try {
                val cameras = future.get()
                provider = cameras
                val preview = Preview.Builder().build().apply { surfaceProvider = view.surfaceProvider }
                val analysis = ImageAnalysis.Builder()
                    .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                    .build()
                analysis.setAnalyzer(worker, Analyzer { code -> main.execute { if (!disposed) currentOnCode(code) } })
                cameras.unbindAll()
                cameras.bindToLifecycle(owner, CameraSelector.DEFAULT_BACK_CAMERA, preview, analysis)
            } catch (_: Exception) {
                // Keine oder belegte Kamera: Der Text lässt sich weiterhin einfügen.
                currentOnUnavailable()
            }
        }, main)
        onDispose {
            disposed = true
            provider?.unbindAll()
            worker.shutdown()
        }
    }
    val label = tr("Kamerabild. Halte den QR-Code aus der DVhub-Oberfläche davor.")
    AndroidView({ view }, modifier.fillMaxSize().semantics { contentDescription = label })
}
