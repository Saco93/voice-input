plugins {
    id("com.android.application") version "8.7.3"
    id("org.jetbrains.kotlin.android") version "2.0.21"
}

val nativeOutput = layout.buildDirectory.dir("generated/rustJniLibs")
val ndkRelease = "27.2.12479018"
android {
    namespace = "io.github.voiceinput"
    compileSdk = 35
    buildToolsVersion = "35.0.0"
    ndkVersion = ndkRelease
    defaultConfig {
        applicationId = "io.github.voiceinput"
        minSdk = 26
        targetSdk = 35
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        versionCode = 1
        versionName = "0.1.0"
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    sourceSets["main"].jniLibs.srcDir(nativeOutput)
}

dependencies {
    androidTestImplementation("androidx.test:runner:1.6.2")
    androidTestImplementation("junit:junit:4.13.2")
}

val sdk = androidComponents.sdkComponents.sdkDirectory
val buildRust by tasks.registering(Exec::class) {
    workingDir(rootDir)
    inputs.files(fileTree("../../src") { include("**/*.rs") }, file("../../assets/config.toml"),
        fileTree("../native") { include("Cargo.toml", "Cargo.lock", "src/**/*.rs") }, file("../build-native.sh"))
    outputs.dir(nativeOutput)
    doFirst {
        commandLine("bash", "build-native.sh", sdk.get().dir("ndk/$ndkRelease").asFile.absolutePath,
            nativeOutput.get().asFile.absolutePath)
    }
}
tasks.named("preBuild") { dependsOn(buildRust) }
