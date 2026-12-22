import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.android)
    alias(libs.plugins.kotlin.compose)
}

android {
    namespace = "capital.bikinibottom.dvhub"
    compileSdk = 35
    buildToolsVersion = "35.0.0"
    defaultConfig {
        // Vor der ersten Veröffentlichung entscheiden (README): danach unveränderlich.
        applicationId = "capital.bikinibottom.dvhub"
        minSdk = 28
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }
    buildTypes {
        release {
            // Kein Release-Schlüssel hinterlegt. R8 nimmt nur die benötigten Teile der Bibliotheken.
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
        }
        // Verkleinert wie ein Release, aber mit dem Debug-Schlüssel signiert: nur zum Prüfen der
        // R8-Ausgabe im Emulator, nie zum Weitergeben.
        create("r8check") {
            initWith(getByName("release"))
            signingConfig = signingConfigs.getByName("debug")
            matchingFallbacks += "release"
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    packaging {
        resources.excludes += setOf("META-INF/versions/9/OSGI-INF/MANIFEST.MF", "META-INF/{AL2.0,LGPL2.1}")
    }
    lint {
        abortOnError = true
        checkDependencies = true
    }
}

// Nur für r8check: die Node-Prüfwerte als Asset, direkt aus der Fixture (keine zweite Fassung im Repo).
val r8checkVectors by tasks.registering(Sync::class) {
    from(rootProject.file("../dvhub/test/fixtures/mobile-link-vectors.json"))
    into(layout.buildDirectory.dir("r8checkAssets"))
}
android.sourceSets.getByName("r8check").assets.srcDir(layout.buildDirectory.dir("r8checkAssets"))
tasks.configureEach {
    val needsAssets = name.contains("R8check") && (name.endsWith("Assets") || name.contains("Lint"))
    if (needsAssets) dependsOn(r8checkVectors)
}

kotlin { compilerOptions { jvmTarget.set(JvmTarget.JVM_17) } }

dependencies {
    implementation(project(":shared"))
    implementation(libs.coroutines.android)
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.ui)
    implementation(libs.compose.foundation)
    implementation(libs.compose.material3)
    implementation(libs.activity.compose)
    implementation(libs.lifecycle.compose)
    implementation(libs.biometric)
    implementation(libs.fragment)
    implementation(libs.camera.camera2)
    implementation(libs.camera.lifecycle)
    implementation(libs.camera.view)
    implementation(libs.zxing)

    testImplementation(libs.junit)
    testImplementation(libs.coroutines.test)
    androidTestImplementation(platform(libs.compose.bom))
    androidTestImplementation(libs.compose.test.junit4)
    androidTestImplementation(libs.test.ext)
    androidTestImplementation(libs.test.runner)
    debugImplementation(libs.compose.test.manifest)
}
