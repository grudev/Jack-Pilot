import org.jetbrains.kotlin.gradle.dsl.JvmTarget

// Plain JVM code: nothing here may depend on Android.
plugins {
    alias(libs.plugins.kotlin.jvm)
}

java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_17
    }
}

dependencies {
    testImplementation(libs.junit)
    testImplementation(libs.kotlin.test.junit)
}

tasks.test {
    // Samples that the daemon's tests read too. Without this, a change there would not rerun these.
    inputs.dir(rootDir.resolve("../fixtures"))
}
