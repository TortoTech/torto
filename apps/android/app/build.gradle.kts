import groovy.json.JsonOutput
plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}
val repositoryRoot = rootDir.resolve("../..").canonicalFile
fun releaseVersionField(field: String) = providers.exec {
    workingDir(repositoryRoot)
    commandLine("python3", "scripts/release_version.py", field)
}.standardOutput.asText.get().trim()
val appVersion = releaseVersionField("version")
val verifierVersion=Regex("""name = "rustls-platform-verifier-android"\s+version = ["]([^"]+)["]""").find(repositoryRoot.resolve("Cargo.lock").readText())!!.groupValues[1]
require(verifierVersion == "0.2.0") { "Refresh third_party/rustls-platform-verifier from the locked Android verifier source" }
val fdroid = providers.gradleProperty("fdroid").orElse("false").get().toBooleanStrict()
val appVersionCode = releaseVersionField("android").toInt()
val rustAbis = providers.gradleProperty("rustAbis").orElse("arm64-v8a").get().split(",")
require(rustAbis.isNotEmpty() && rustAbis.distinct().size == rustAbis.size && rustAbis.all { it in setOf("arm64-v8a", "x86_64") }) { "Unsupported or duplicate Android ABI" }
if (fdroid) {
    require(rustAbis.size == 1) { "Build one F-Droid ABI at a time" }
    require('-' !in appVersion) { "F-Droid only distributes stable versions" }
    require(providers.gradleProperty("fdroidVersionCode").get().toInt() == appVersionCode) {
        "Run python3 scripts/release_version.py fdroid to refresh the F-Droid version code"
    }
}
// Exercise the production Rust library in the isolated, debug-signed preview.
val releaseNativePreview = providers.gradleProperty("releaseNativePreview").orElse("false").get().toBooleanStrict()
// Optional direct-download artifact; default mmap loading avoids a second copy
// of native libraries on the device. Compressed APKs extract them at install.
val compressNativeLibraries = providers.gradleProperty("compressNativeLibraries").orElse("false").get().toBooleanStrict()
fun nativeVariant(variant: String) = if (variant == "debug" && releaseNativePreview) "release" else variant
val rustTasks = listOf("debug", "release").associateWith { variant ->
    tasks.register<Exec>("buildRust" + variant.replaceFirstChar(Char::uppercase)) {
        workingDir(repositoryRoot)
        commandLine(listOf("python3", "scripts/build-android.py", "--abis", rustAbis.joinToString(",")) + if (variant == "release") listOf("--release") else emptyList())
        inputs.files(fileTree(repositoryRoot.resolve("crates")) { include("**/*.rs", "**/*.toml") })
        inputs.files(repositoryRoot.resolve("Cargo.toml"), repositoryRoot.resolve("Cargo.lock"), repositoryRoot.resolve("rust-toolchain.toml"))
        inputs.dir(repositoryRoot.resolve("third_party"))
        inputs.dir(repositoryRoot.resolve("assets"))
        inputs.dir(repositoryRoot.resolve("crates/app-core/locales"))
        inputs.file(repositoryRoot.resolve("scripts/build-android.py"))
        inputs.property("abis", rustAbis.joinToString(","))
        inputs.property("profile", variant)
        outputs.dir(layout.buildDirectory.dir("generated/rust/$variant"))
    }
}
val brandResources = tasks.register<Copy>("prepareBrandResources") {
    from(repositoryRoot.resolve("assets/macos/torto-512.png"))
    into(layout.buildDirectory.dir("generated/brand/drawable"))
    rename { "ic_torto.png" }
}
tasks.named("preBuild").configure { dependsOn(brandResources) }
val notices = tasks.register<Exec>("generateOpenSourceNotices") {
    val metadataFile=layout.buildDirectory.file("generated/notices/artifacts.json")
    val outputFile=layout.buildDirectory.file("generated/notices/assets/open-source.json")
    inputs.file(repositoryRoot.resolve("scripts/android-notices.py"))
    inputs.dir(rootProject.file("third_party"))
    inputs.files(repositoryRoot.resolve("Cargo.lock"),repositoryRoot.resolve("Cargo.toml"),repositoryRoot.resolve("LICENSE"),repositoryRoot.resolve("crates/math/LICENSE-NEWCM"),file("build.gradle.kts"))
    outputs.file(outputFile)
    workingDir(repositoryRoot)
    doFirst {
        val artifacts = configurations.getByName("releaseRuntimeClasspath").incoming.artifactView {
            componentFilter { it is org.gradle.api.artifacts.component.ModuleComponentIdentifier }
        }.artifacts.artifacts.map { artifact ->
            val id = artifact.id.componentIdentifier as org.gradle.api.artifacts.component.ModuleComponentIdentifier
            mapOf("group" to id.group, "name" to id.module, "version" to id.version, "file" to artifact.file.absolutePath)
        }
        metadataFile.get().asFile.apply {parentFile.mkdirs();writeText(JsonOutput.toJson(artifacts))}
        commandLine("python3","scripts/android-notices.py","--artifacts",metadataFile.get().asFile.absolutePath,"--gradle-home",gradle.gradleUserHomeDir.absolutePath,"--output",outputFile.get().asFile.absolutePath)
    }
}
tasks.named("preBuild").configure {dependsOn(notices)}
val signingFile = if (fdroid) null else providers.environmentVariable("TORTO_ANDROID_KEYSTORE").orNull
android {
    namespace = "org.tortotech.torto"
    compileSdk = 37
    buildToolsVersion = "36.0.0"
    ndkVersion = "28.2.13676358"
    defaultConfig {
        applicationId = "org.tortotech.torto"
        resValue("string", "app_name", "Torto")
        minSdk = 26
        targetSdk = 36
        // F-Droid indexes each ABI separately. Match its VercodeOperation for stable tags.
        versionCode = if (fdroid && rustAbis.single() == "x86_64") appVersionCode - 1 else appVersionCode
        versionName = appVersion
        buildConfigField("boolean", "FDROID", fdroid.toString())
        if (rustAbis.size == 1) ndk { abiFilters += rustAbis }
        testInstrumentationRunner = "org.tortotech.torto.TortoTestRunner"
    }
    if (signingFile != null) signingConfigs.create("distribution") {
        storeFile = file(signingFile)
        storePassword = providers.environmentVariable("TORTO_ANDROID_STORE_PASSWORD").get()
        keyAlias = providers.environmentVariable("TORTO_ANDROID_KEY_ALIAS").get()
        keyPassword = providers.environmentVariable("TORTO_ANDROID_KEY_PASSWORD").get()
    }
    buildTypes {
        debug { applicationIdSuffix = ".debug"; versionNameSuffix = "-dev"; resValue("string", "app_name", "Torto Preview") }
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            ndk.debugSymbolLevel = "FULL"
            if (signingFile != null) signingConfig = signingConfigs.getByName("distribution")
        }
    }
    compileOptions { sourceCompatibility = JavaVersion.VERSION_17; targetCompatibility = JavaVersion.VERSION_17 }
    splits {
        abi {
            isEnable = rustAbis.size > 1
            reset()
            include(*rustAbis.toTypedArray())
            isUniversalApk = false
        }
    }

    buildFeatures { buildConfig = true; compose = true; resValues = true }
    androidResources { localeFilters += setOf("zh", "en") }
    sourceSets["main"].assets.srcDir(layout.buildDirectory.dir("generated/notices/assets").get().asFile)
    sourceSets["main"].res.srcDir(layout.buildDirectory.dir("generated/brand").get().asFile)
    listOf("debug", "release").forEach { variant ->
        if (!fdroid) sourceSets[variant].manifest.srcFile("src/direct/AndroidManifest.xml")
        val native = nativeVariant(variant)
        sourceSets[variant].kotlin.directories += layout.buildDirectory.dir("generated/rust/$native/kotlin").get().asFile.absolutePath
        sourceSets[variant].jniLibs.srcDir(layout.buildDirectory.dir("generated/rust/$native/jniLibs").get().asFile)
    }
    packaging { jniLibs { useLegacyPackaging = compressNativeLibraries } }
}
listOf("debug", "release").forEach { variant ->
    tasks.matching { it.name == "pre" + variant.replaceFirstChar(Char::uppercase) + "Build" }.configureEach { dependsOn(rustTasks.getValue(nativeVariant(variant))) }
}
dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.12.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.foundation:foundation")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.12.4")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.10.0")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.10.0")
    implementation("androidx.customview:customview:1.2.0")
    implementation("androidx.work:work-runtime-ktx:2.12.0")
    implementation("net.java.dev.jna:jna:5.19.1@aar")
    implementation(project(":rustls-platform-verifier"))
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test:runner:1.7.0")
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
}

kotlin { compilerOptions { jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17) } }
