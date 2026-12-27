import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// Gradle test workers on Windows can require an ASCII-only classes directory.
System.getenv("MAIMAI_ANDROID_BUILD_DIR")?.let { layout.buildDirectory.set(file(it)) }

val rustProject = rootProject.file("native")
val upstream = rootProject.file("../agent-wechat-main/packages/native-client-rust")
val nativeOutput = layout.buildDirectory.dir("generated/rustJniLibs")
val buildRust = tasks.register<Exec>("buildRustArm64") {
    workingDir(rustProject)
    inputs.dir(rustProject.resolve("src"))
    inputs.files(rustProject.resolve("Cargo.toml"), rustProject.resolve("Cargo.lock"), upstream.resolve("Cargo.toml"))
    listOf("wechat-protocol", "wechat-platform", "wechat-media").forEach { crate ->
        inputs.files(fileTree(upstream.resolve("crates/$crate")) {
            exclude("target/**")
        })
    }
    outputs.dir(nativeOutput)
    doFirst {
        val cargo = System.getenv("CARGO") ?: "cargo"
        commandLine(cargo, "+1.93.1", "ndk", "-t", "arm64-v8a", "--platform", "26",
            "-o", nativeOutput.get().asFile.absolutePath, "build", "--release", "--locked")
    }
}

android {
    namespace = "app.maimai.qr"
    compileSdk = 35
    ndkVersion = "28.2.13676358"
    defaultConfig {
        applicationId = "app.maimai.qr"
        minSdk = 26
        targetSdk = 35
        versionCode = 5
        versionName = "0.4.2"
        ndk.abiFilters.add("arm64-v8a")
    }
    buildFeatures { buildConfig = true }
    flavorDimensions += "connectivity"
    productFlavors {
        create("offline") {
            dimension = "connectivity"
            versionNameSuffix = "-offline"
            buildConfigField("boolean", "EXPERIMENTAL_LOGIN", "false")
        }
        create("experimental") {
            dimension = "connectivity"
            applicationIdSuffix = ".experimental"
            versionNameSuffix = "-experimental"
            buildConfigField("boolean", "EXPERIMENTAL_LOGIN", "true")
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
    packaging {
        jniLibs.useLegacyPackaging = false
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    sourceSets.named("main") {
        jniLibs.srcDir(nativeOutput)
    }
}

androidComponents {
    beforeVariants(selector().withBuildType("release")) { variant ->
        if (variant.productFlavors.any { it.second == "experimental" }) variant.enable = false
    }
}

kotlin.compilerOptions {
    jvmTarget.set(JvmTarget.JVM_17)
}

tasks.named("preBuild") {
    dependsOn(buildRust)
}

dependencies {
    implementation("com.google.zxing:core:3.5.3")
    testImplementation("junit:junit:4.13.2")
}
