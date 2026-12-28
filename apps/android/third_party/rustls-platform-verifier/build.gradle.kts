plugins { id("com.android.library") }

android {
    namespace = "org.rustls.platformverifier"
    compileSdk = 37
    defaultConfig {
        minSdk = 26
        buildConfigField("boolean", "TEST", "false")
    }
    buildFeatures { buildConfig = true }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
kotlin { compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) } }
