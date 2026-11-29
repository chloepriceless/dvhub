// Verbindungsbibliothek: reines Kotlin/JVM, keine Android-Abhängigkeit.
// Protokoll, Verschlüsselung, Kopplung, Verbindung, Auswertungen und die Beispielanlage (Demo).
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins { alias(libs.plugins.kotlin.jvm) }

java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}

kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }

dependencies {
    api(libs.coroutines.core)
    api(libs.serialization.json)
    implementation(libs.okhttp)
    implementation(libs.bouncycastle)
    testImplementation(libs.junit)
    testImplementation(libs.coroutines.test)
}

tasks.test {
    useJUnit()
    // Prüfwerte aus dem Node-Code (dieselbe Datei wie für iOS).
    val vectors = rootProject.file("../dvhub/test/fixtures/mobile-link-vectors.json")
    inputs.file(vectors)
    systemProperty("dvhub.vectors", vectors.absolutePath)
    // Optional: echte Node-Gegenstelle (siehe README, „Tests“).
    for (name in listOf(
        "DVHUB_INTEROP_QR_FILE", "DVHUB_INTEROP_HARNESS_PID", "DVHUB_BOX_QR_FILE", "DVHUB_BOX_LAN_URL",
    )) {
        providers.environmentVariable(name).orNull?.let { environment(name, it); outputs.upToDateWhen { false } }
    }
    testLogging { exceptionFormat = org.gradle.api.tasks.testing.logging.TestExceptionFormat.FULL; events("failed", "skipped") }
}
