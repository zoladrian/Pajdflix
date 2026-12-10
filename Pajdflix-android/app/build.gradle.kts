plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

android {
    namespace = "com.pajdflix.phone"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.pajdflix.phone"
        minSdk = 26
        targetSdk = 35
        versionCode = 48
        versionName = "1.3.0"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    buildFeatures {
        compose = true
    }

    testOptions {
        unitTests.isIncludeAndroidResources = true
        packaging {
            jniLibs.useLegacyPackaging = true
        }
    }
}

val rustManifest = rootProject.file("native/Cargo.toml")
val rankingSources = rootProject.file("../stremio-native/stream-ranking")
val generatedPolicyJni = layout.buildDirectory.dir("generated/source-policy/jni")
val policyTarget = rootProject.layout.projectDirectory.dir(".gradle/native-policy")
val sdkDirectory = androidComponents.sdkComponents.sdkDirectory
val buildSourcePolicy = tasks.register<Exec>("buildSourcePolicy") {
    inputs.files(rustManifest, rootProject.file("native/Cargo.lock"), rootProject.file("native/src"))
    inputs.dir(rankingSources)
    inputs.file(rankingSources.parentFile.resolve("Cargo.toml"))
    outputs.dir(generatedPolicyJni)
    workingDir(rootProject.projectDir)
    commandLine(buildList {
        addAll(listOf("cargo", "build", "--locked", "--release", "--target", "aarch64-linux-android",
            "--manifest-path", rustManifest.absolutePath))
        if (gradle.startParameter.isOffline) add("--offline")
    })
    doFirst {
        val host = System.getProperty("os.name").lowercase()
        val toolchain = when {
            host.startsWith("windows") -> "windows-x86_64"
            host.startsWith("mac") -> "darwin-x86_64"
            else -> "linux-x86_64"
        }
        val ndk = sdkDirectory.get().asFile.resolve("ndk/27.2.12479018/toolchains/llvm/prebuilt/$toolchain")
        val androidLib = ndk.resolve("sysroot/usr/lib/aarch64-linux-android/26")
        val unwindLib = ndk.resolve("lib/clang/18/lib/linux/aarch64")
        check(androidLib.resolve("crtbegin_so.o").isFile && unwindLib.resolve("libunwind.a").isFile) {
            "Brakuje bibliotek ARM64 z Android NDK 27.2.12479018 w $ndk"
        }
        val rustc = ProcessBuilder("rustc", "--print", "target-libdir").start()
        val rustHostLib = file(rustc.inputStream.bufferedReader().use { it.readText() }.trim())
        check(rustc.waitFor() == 0) { "Nie udało się znaleźć katalogu narzędzi Rust" }
        val linkerName = if (host.startsWith("windows")) "rust-lld.exe" else "rust-lld"
        val linker = rustHostLib.parentFile.resolve("bin/$linkerName")
        check(linker.isFile) { "Brakuje linkera Rust: $linker" }
        environment("CARGO_TARGET_DIR", policyTarget.asFile.absolutePath)
        environment("CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER", linker.absolutePath)
        environment("CARGO_ENCODED_RUSTFLAGS", listOf(
            "-C", "linker-flavor=ld.lld",
            "-L", "native=$androidLib", "-L", "native=$unwindLib",
            "-C", "link-arg=${androidLib.resolve("crtbegin_so.o")}",
            "-C", "link-arg=${androidLib.resolve("crtend_so.o")}",
            "-C", "link-arg=-z", "-C", "link-arg=max-page-size=16384"
        ).joinToString("\u001f"))
    }
    doLast {
        val library = policyTarget.file("aarch64-linux-android/release/libpajdflix_source_policy.so").asFile
        val abiDir = generatedPolicyJni.get().dir("arm64-v8a").asFile
        library.copyTo(abiDir.resolve(library.name), overwrite = true)
    }
}
android.sourceSets.getByName("main").jniLibs.srcDir(generatedPolicyJni)
tasks.matching { it.name == "preBuild" }.configureEach { dependsOn(buildSourcePolicy) }

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2024.10.01")
    implementation(composeBom)
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("io.coil-kt:coil-compose:2.7.0")
    implementation("androidx.media3:media3-exoplayer:1.5.1")
    implementation("androidx.media3:media3-ui:1.5.1")
    testImplementation("junit:junit:4.13.2")
    debugImplementation("androidx.compose.ui:ui-tooling")
}
