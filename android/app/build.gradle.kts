import javax.inject.Inject
import org.gradle.process.ExecOperations

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

// Phones, by default. For an emulator on a PC: -Pabis=x86_64
val wantedAbis = providers.gradleProperty("abis").orElse("arm64-v8a").map { it.split(",") }

android {
    namespace = "io.github.second_reality.ps5wakeup"
    compileSdk {
        version = release(37) { minorApiLevel = 2 }
    }
    ndkVersion = "29.0.14206865"

    defaultConfig {
        applicationId = "io.github.second_reality.ps5wakeup"
        minSdk = 26
        // From 37, access to the local network needs a permission requested
        // from the user.
        targetSdk = 36
        versionCode = 1
        versionName = "1.0.0"
        // Libraries of dependencies come for more processors than ours.
        ndk { abiFilters += wantedAbis.get() }
    }

    // Key of the public versions. Without it, the application is signed with
    // the debug key of this computer.
    val keystore = System.getenv("PS5_WAKEUP_KEYSTORE")
    if (keystore != null) {
        signingConfigs.create("release") {
            storeFile = file(keystore)
            storePassword = System.getenv("PS5_WAKEUP_KEYSTORE_PASSWORD")
            keyAlias = System.getenv("PS5_WAKEUP_KEY_ALIAS")
            keyPassword = System.getenv("PS5_WAKEUP_KEYSTORE_PASSWORD")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
            signingConfig = signingConfigs.getByName(if (keystore != null) "release" else "debug")
        }
    }

    buildFeatures.compose = true
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2026.12.00"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.13.1")
}

/** Build the native library, in ../rust, with cargo. */
abstract class CargoBuild @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    /** Processors to build for, with the names given by Android. */
    @get:Input abstract val abis: ListProperty<String>
    @get:Input abstract val minAndroid: Property<Int>
    @get:Internal abstract val ndk: DirectoryProperty
    @get:Internal abstract val repository: DirectoryProperty
    @get:OutputDirectory abstract val output: DirectoryProperty

    init {
        // Cargo knows what changed.
        outputs.upToDateWhen { false }
    }

    @TaskAction
    fun build() {
        val targets = mapOf(
            "arm64-v8a" to "aarch64-linux-android",
            "x86_64" to "x86_64-linux-android",
        )
        val os = System.getProperty("os.name").lowercase()
        val host = when {
            "windows" in os -> "windows-x86_64"
            "mac" in os -> "darwin-x86_64"
            else -> "linux-x86_64"
        }
        val suffix = if ("windows" in os) ".cmd" else ""
        for (abi in abis.get()) {
            val target = targets.getValue(abi)
            val linker = ndk.file(
                "toolchains/llvm/prebuilt/$host/bin/$target${minAndroid.get()}-clang$suffix"
            ).get().asFile.path
            exec.exec {
                workingDir(repository)
                environment(
                    "CARGO_TARGET_${target.uppercase().replace('-', '_')}_LINKER", linker
                )
                commandLine(
                    "cargo", "build", "--release", "--locked",
                    "--package", "ps5-wakeup-android", "--target", target,
                )
            }
            repository.file("target/$target/release/libps5_wakeup_android.so").get().asFile
                .copyTo(output.file("$abi/libps5_wakeup_android.so").get().asFile, overwrite = true)
        }
    }
}

androidComponents {
    val cargoBuild = tasks.register<CargoBuild>("cargoBuild") {
        abis = wantedAbis
        minAndroid = project.extensions
            .getByType<com.android.build.api.dsl.ApplicationExtension>().defaultConfig.minSdk
        ndk = sdkComponents.ndkDirectory
        repository = rootProject.layout.projectDirectory.dir("..")
        output = layout.buildDirectory.dir("rustJniLibs")
    }
    onVariants { variant ->
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargoBuild, CargoBuild::output)
    }
}
