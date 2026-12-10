// Sends every Maven Central request of a Gradle build to Google's mirror of Maven Central.
//
// Maven Central (repo.maven.apache.org) answers 429 Too Many Requests to busy GitHub runners
// (em-train-24, #1261), and the Android job cannot keep a warm Gradle cache between CI trains (see
// the comment above its cache step in test.yml), so a cold build fetches every dependency. The
// workflow copies this file into $GRADLE_USER_HOME/init.d, where it applies to every Gradle build
// on the runner, including the one dx generates and runs. Only the URL of a Maven Central
// repository changes: google(), gradlePluginPortal() and every other repository stay as declared,
// and nothing is added, so a settings file that refuses project repositories still accepts this.

val mirror = "https://maven-central.storage-download.googleapis.com/maven2/"
val centralHosts = setOf("repo.maven.apache.org", "repo1.maven.org")

fun RepositoryHandler.useCentralMirror() {
    // all() also sees repositories declared after this runs, as the settings script does later.
    all {
        val repo = this
        if (repo is MavenArtifactRepository && centralHosts.any { it == repo.url.host }) {
            logger.info("Maven Central mirror: ${repo.name} ${repo.url} -> $mirror")
            repo.setUrl(mirror)
        }
    }
}

beforeSettings {
    pluginManagement.repositories.useCentralMirror()
    dependencyResolutionManagement.repositories.useCentralMirror()
}

allprojects {
    buildscript.repositories.useCentralMirror()
    repositories.useCentralMirror()
}
