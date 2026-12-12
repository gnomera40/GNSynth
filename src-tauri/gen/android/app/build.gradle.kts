import java.util.Locale
import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

val alphaProjectToken = providers.environmentVariable("GNSYNTH_POSTHOG_PROJECT_TOKEN")
    .orElse("").get().trim()
val alphaRegion = providers.environmentVariable("GNSYNTH_POSTHOG_REGION")
    .orElse("US").get().trim().uppercase(Locale.ROOT)
require(alphaProjectToken.isEmpty() || alphaProjectToken.matches(Regex("phc_[a-zA-Z0-9]+"))) {
    "GNSYNTH_POSTHOG_PROJECT_TOKEN must be a PostHog project token (phc_...)."
}
require(alphaRegion == "US" || alphaRegion == "EU") {
    "GNSYNTH_POSTHOG_REGION must be US or EU."
}

android {
    compileSdk = 37
    namespace = "com.pixelprints.gnsynth"
    sourceSets.getByName("main").assets.srcDir("../../../../public/fonts")
    // Use the same NDK for packaging and stripping as the Tauri native build.
    providers.environmentVariable("NDK_HOME").orNull?.let { directory ->
        val metadata = file("$directory/source.properties")
        if (metadata.isFile) {
            val ndkProperties = Properties().apply { metadata.inputStream().use { load(it) } }
            ndkProperties.getProperty("Pkg.Revision")?.let { revision ->
                ndkPath = directory
                ndkVersion = revision
            }
        }
    }
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        applicationId = "com.pixelprints.gnsynth"
        minSdk = 24
        targetSdk = 37
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
        buildConfigField("String", "ALPHA_POSTHOG_TOKEN", "\"$alphaProjectToken\"")
        buildConfigField("String", "ALPHA_POSTHOG_HOST", "\"https://${alphaRegion.lowercase(Locale.ROOT)}.i.posthog.com\"")
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
        }
        getByName("release") {
            optimization {
               enable = true
            }
            proguardFiles(
                *fileTree(".") {
                  include("**/*.pro")
                  exclude("build/**")
                }.files.toTypedArray()
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    buildFeatures {
        buildConfig = true
    }
    androidResources {
        noCompress += "zip"
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = file("tauri.build.gradle.kts"))
