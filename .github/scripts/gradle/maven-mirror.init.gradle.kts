// Sends every Maven Central request of a Gradle build to Google's mirror of Maven Central.
//
// Maven Central (repo.maven.apache.org) answers 429 Too Many Requests to busy GitHub runners
// (em-train-24, #1261; the IntelliJ plugin job's dd-plist fetch, #1461), and a job dispatched on a
// fresh branch has no warm Gradle cache (see the comments above the cache steps in test.yml and
// test-intellij-plugin.yml), so a cold build fetches every dependency. Each Gradle job copies this
// file into $GRADLE_USER_HOME/init.d, where it applies to every Gradle build on the runner,
// including the one dx generates and runs. Only the URL of a Maven Central repository changes:
// google(), gradlePluginPortal(), the IntelliJ Platform repositories and every other repository
// stay as declared, and nothing is added, so a settings file that refuses project repositories
// still accepts this. Each redirected repository is named once in the build log, which is how a
// run shows that it did not ask Maven Central.

val mirror = "https://maven-central.storage-download.googleapis.com/maven2/"
val centralHosts = setOf("repo.maven.apache.org", "repo1.maven.org")

fun RepositoryHandler.useCentralMirror() {
    // all() also sees repositories declared after this runs, as the settings script does later.
    all {
        val repo = this
        if (repo is MavenArtifactRepository && centralHosts.any { it == repo.url.host }) {
            logger.lifecycle("Maven Central mirror: ${repo.name} ${repo.url} -> $mirror")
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
