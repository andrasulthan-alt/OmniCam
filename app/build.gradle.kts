plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

val emulatorBuild = project.hasProperty("omnicam.emulator")

android {
    namespace = "app.omnicam"
    compileSdk = 37

    defaultConfig {
        applicationId = "app.omnicam"
        minSdk = 30          // Android 11+: zoom ratio API, MediaStore relative path, modern Camera2
        targetSdk = 37
        versionCode = 29
        versionName = "0.6.2"
        // The emulator smoke test (-Pomnicam.emulator=true) builds one APK that also runs on x86_64.
        if (emulatorBuild) {
            ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") }
        }
    }

    // One APK per CPU type instead of one fat APK: each phone downloads only its own native code.
    // arm64-v8a is the main download; armeabi-v7a is for old 32-bit phones. No x86 (no such phones).
    splits {
        abi {
            isEnable = !emulatorBuild
            reset()
            include("arm64-v8a", "armeabi-v7a")
            isUniversalApk = false
        }
    }

    // The UI is English only: drop the translations bundled inside AndroidX/Compose libraries.
    androidResources {
        localeFilters += listOf("en")
    }

    // Permanent release key, supplied by CI from GitHub Secrets (never committed to the repo).
    // With the same key every release, updates install over the previous version.
    val keystorePath: String? = System.getenv("OMNICAM_KEYSTORE_PATH")
    signingConfigs {
        create("release") {
            if (keystorePath != null) {
                storeFile = file(keystorePath)
                storePassword = System.getenv("OMNICAM_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("OMNICAM_KEY_ALIAS")
                keyPassword = System.getenv("OMNICAM_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            // R8: removes unused code from Compose/CameraX and optimizes the rest (much smaller, faster APK)
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            if (keystorePath != null) signingConfig = signingConfigs.getByName("release")
        }
        debug {
            applicationIdSuffix = ".dev"
        }
    }

    buildFeatures {
        compose = true
    }

    // Native code (the Rust core) and app code (dex) are stored compressed: with minSdk 30 Gradle
    // would otherwise store both uncompressed, which makes the download about a third bigger.
    packaging {
        jniLibs { useLegacyPackaging = true }
        dex { useLegacyPackaging = true }
    }

    // Do not embed the Google-encrypted dependency metadata block (not needed; F-Droid friendly).
    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
    }
}

// Kotlin's runtime null checks on parameters and Java return values add code to every function;
// Kotlin's own type checks already cover OmniCam's code, so they are left out of the APK.
kotlin {
    compilerOptions {
        freeCompilerArgs.addAll("-Xno-param-assertions", "-Xno-call-assertions", "-Xno-receiver-assertions")
    }
}

dependencies {
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.activity.compose)
    implementation(libs.androidx.lifecycle.viewmodel.compose)
    implementation(libs.androidx.lifecycle.runtime.compose)
    implementation(libs.androidx.exifinterface)
    implementation(libs.kotlinx.coroutines.android)

    implementation(platform(libs.androidx.compose.bom))
    implementation(libs.androidx.compose.ui)
    implementation(libs.androidx.compose.foundation)
    // Only the touch ripple; the few components OmniCam uses are its own (ui/Basics.kt), not Material 3
    implementation(libs.androidx.compose.material.ripple)

    implementation(libs.bundles.camerax)
}

// The Rust core (rust/) is built with cargo-ndk into src/main/jniLibs before Gradle runs (see the CI
// workflow and README). Stop early with a clear message instead of shipping an APK without it.
val checkRustCore by tasks.registering {
    val lib = layout.projectDirectory.file("src/main/jniLibs/arm64-v8a/libomnicam.so")
    doLast {
        if (!lib.asFile.exists()) {
            throw GradleException(
                "libomnicam.so is missing. Build the Rust core first:\n" +
                    "  cd rust && cargo ndk -t arm64-v8a -t armeabi-v7a -P 30 -o ../app/src/main/jniLibs build --release -p omnicam-android"
            )
        }
    }
}
tasks.named("preBuild") { dependsOn(checkRustCore) }
