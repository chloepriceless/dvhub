// SelfCheckActivity.kt: nur in der Variante r8check, nie in Debug oder Release. Prüft in der
// verkleinerten App alle Node-Prüfwerte, den Keystore und den Umgang mit beschädigten Daten. Nutzt
// eine eigene Ablage, gekoppelte Anlagen bleiben unberührt. Ergebnis im Protokoll („DVHUB-R8“).

package capital.bikinibottom.dvhub

import android.app.Activity
import android.os.Bundle
import android.util.Log
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkSelfTest
import capital.bikinibottom.dvhub.link.decodeJson
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.verifySignature
import capital.bikinibottom.dvhub.shared.CredentialRepository
import capital.bikinibottom.dvhub.shared.CredentialStore
import capital.bikinibottom.dvhub.shared.CredentialStore.Loaded
import capital.bikinibottom.dvhub.shared.DeviceKeys
import java.io.File
import kotlin.concurrent.thread

class SelfCheckActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        thread {
            val results = ArrayList<Pair<String, Boolean>>()
            val vectors = decodeJson(assets.open("mobile-link-vectors.json").reader().readText())
            LinkSelfTest.run(vectors).forEach { results += it.name to it.ok }
            runCatching { storage(results) }.onFailure { results += "Ablage: ${it.javaClass.simpleName}" to false }
            for ((name, ok) in results) Log.i(TAG, "${if (ok) "OK" else "FEHLER"} $name")
            Log.i(TAG, "ERGEBNIS ${results.count { it.second }} von ${results.size}")
            finish()
        }
    }

    private fun storage(results: MutableList<Pair<String, Boolean>>) {
        val keys = DeviceKeys(this)
        val key = keys.create()
        val data = "Nachricht".toByteArray()
        results += "Keystore: Signatur passt zum Protokoll" to
            verifySignature(key.signer.publicRaw, data, keys.load(key.keyRef).sign(data))
        keys.delete(key.keyRef)
        results += "Keystore: gelöschter Schlüssel ist weg" to runCatching { keys.load(key.keyRef) }.isFailure

        val name = "selfcheck"
        val store = CredentialStore(this, name)
        val file = File(noBackupFilesDir, "$name.v1")
        val plant = LinkCredentials(
            "pub", "box", "Anlage", "dev", "Handy", listOf("read"), jsonOf("v" to 1, "exp" to 4_102_444_800),
            "geheim", null, emptyList(), "ref",
        )
        store.reset()
        results += "Ablage: speichern und lesen" to
            (store.save(listOf(plant)) && CredentialStore(this, name).load() == Loaded.Systems(listOf(plant)))
        results += "Ablage: verschlüsselt" to !file.readText(Charsets.ISO_8859_1).contains("geheim")
        val good = file.readBytes()
        file.writeBytes(good.copyOf().also { it[it.size - 1] = (it[it.size - 1].toInt() xor 1).toByte() })
        val repository = CredentialRepository(store)
        results += "Ablage: verändert wird erkannt und nicht überschrieben" to
            (store.load() == Loaded.Damaged && repository.adopt(plant) == null)
        file.writeBytes(good)
        results += "Ablage: nichts ging verloren" to (store.load() == Loaded.Systems(listOf(plant)))
        file.writeBytes(ByteArray(3))
        results += "Ablage: Zurücksetzen nur bei Schaden, danach neu koppeln" to
            (repository.resetDamaged() && !repository.resetDamaged() && repository.adopt(plant) != null)
        store.reset()
    }

    private companion object {
        const val TAG = "DVHUB-R8"
    }
}
