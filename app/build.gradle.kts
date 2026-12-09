plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.kotlin.compose)
}

android {
    namespace = "app.omnicam"
    compileSdk = 37

    defaultConfig {
        applicationId = "app.omnicam"
        minSdk = 30          // Android 11+: zoom ratio API, MediaStore relative path, modern Camera2
        targetSdk = 37
        versionCode = 27
        versionName = "0.6.0"
        // Real phones only: drops the x86/x86_64 emulator copies of CameraX's small native helper.
        // The emulator smoke test (-Pomnicam.emulator=true) adds x86_64 back for its debug build.
        ndk {
            abiFilters += listOf("arm64-v8a", "armeabi-v7a")
            if (project.hasProperty("omnicam.emulator")) abiFilters += "x86_64"
        }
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

    // The Rust core (libomnicam.so) is stored compressed: smaller APK download
    packaging {
        jniLibs { useLegacyPackaging = true }
    }

    // Do not embed the Google-encrypted dependency metadata block (not needed; F-Droid friendly).
    dependenciesInfo {
        includeInApk = false
        includeInBundle = false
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
    implementation(libs.androidx.compose.material3)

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
