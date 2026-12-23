#!/usr/bin/env bash
# Check that the IntelliJ plugin job cannot be failed by Maven Central throttling (#1461): it
# reads Maven Central through the mirror, keeps its Gradle downloads on the run's own branch, and
# has Gradle retry a refused download.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../../.."

ruby -ryaml <<'RUBY'
def check(condition, message)
  abort(message) unless condition
end

job = YAML.load_file('.github/workflows/test-intellij-plugin.yml').fetch('jobs').fetch('build')
steps = job.fetch('steps')
first_gradle = steps.index { |s| s.fetch('run', '').include?('./gradlew') }
check(first_gradle, 'the IntelliJ plugin job must run Gradle')

mirror = '.github/scripts/gradle/maven-mirror.init.gradle.kts'
check(File.exist?(mirror), "the Maven Central mirror init script lives at #{mirror}, shared by every Gradle job")
check(!File.exist?('.github/scripts/android/maven-mirror.init.gradle.kts'),
      'the mirror init script has one copy, under .github/scripts/gradle/')
install = steps.index { |s| s.fetch('run', '').include?("cp \"$GITHUB_WORKSPACE/#{mirror}\" ~/.gradle/init.d/") }
check(install && install < first_gradle,
      'the IntelliJ plugin job must install the Maven Central mirror init script before Gradle runs')

check(steps.none? { |s| s.fetch('uses', '').start_with?('gradle/actions/setup-gradle') },
      'setup-gradle only writes its cache on the default branch; the job keeps its own cache instead')
restore = steps.find { |s| s['id'] == 'gradle-cache' }
key = restore&.dig('with', 'key').to_s
check(restore && restore['uses'] == 'actions/cache/restore@v4' &&
      restore.dig('with', 'path').include?('~/.gradle/caches') &&
      restore.dig('with', 'path').include?('~/.gradle/wrapper') &&
      key.include?("'extensions/intellij-darkpyonix/*.gradle.kts'") &&
      key.include?("'extensions/intellij-darkpyonix/gradle.properties'") &&
      key.include?("'extensions/intellij-darkpyonix/gradle/wrapper/gradle-wrapper.properties'") &&
      steps.index(restore) < first_gradle,
      'the IntelliJ plugin job restores the Gradle downloads, keyed on its Gradle files, before Gradle runs')
save = steps.find { |s| s['uses'] == 'actions/cache/save@v4' }
check(save && save['if'].include?('always()') &&
      save.dig('with', 'key') == '${{ steps.gradle-cache.outputs.cache-primary-key }}' &&
      steps.index(save) > steps.rindex { |s| s.fetch('run', '').include?('./gradlew') },
      'the IntelliJ plugin job saves the Gradle downloads even when a step failed')

opts = job.dig('env', 'GRADLE_OPTS').to_s
check(opts.include?('-Dorg.gradle.internal.repository.max.retries=') &&
      opts.include?('-Dorg.gradle.internal.repository.initial.backoff='),
      'every Gradle step of the IntelliJ plugin job retries a refused download')
check(steps.any? { |s| s.fetch('run', '') == 'bash "$GITHUB_WORKSPACE/.github/scripts/tests/intellij-ci.test.sh"' },
      'the IntelliJ plugin job runs this check')

puts 'ok: the IntelliJ plugin job uses the Maven Central mirror, its own Gradle cache and download retries'
RUBY
