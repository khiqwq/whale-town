plugins {
    id("com.android.application")
}

android {
    namespace = "top.whaletown.mingyue"
    compileSdk = 35

    defaultConfig {
        applicationId = "top.whaletown.mingyue"
        minSdk = 26
        targetSdk = 35
        versionCode = 202
        versionName = "2.0.2"
        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    packaging {
        jniLibs {
            // Keep libmingyue.so extracted into nativeLibraryDir with 0755 execute permission on Android 10-16
            useLegacyPackaging = true
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
}
