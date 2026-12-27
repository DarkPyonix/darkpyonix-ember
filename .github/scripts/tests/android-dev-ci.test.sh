#!/usr/bin/env bash
# Check that the development job exercises the release APK build path.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../../.."

ruby -ryaml <<'RUBY'
def check(condition, message)
  abort(message) unless condition
end

workflows = '.github/workflows'
dev = YAML.load_file("#{workflows}/test.yml").fetch('jobs')['android']
check(dev, 'test.yml must contain the Android APK job')
release = YAML.load_file("#{workflows}/publish-release.yml").fetch('jobs').fetch('android')
dispatch = YAML.load_file("#{workflows}/ci.yml").fetch('jobs')

check(dev.fetch('runs-on').start_with?('ubuntu-'), 'the Android APK job needs a Linux runner')
check(dev.fetch('env').fetch('NDK_VERSION') == '27.1.12297006', 'the Android NDK pin changed')
check(dev.fetch('steps').any? { |s| s.fetch('run', '').include?('sdkmanager" --install "ndk;$NDK_VERSION"') },
      'the Android APK job must install the pinned NDK')
check(dev.fetch('steps').any? { |s| s.dig('with', 'targets') == 'aarch64-linux-android' },
      'the Android APK job needs the arm64 Rust target')

command = './scripts/build-android.sh --release --cargo-args=--locked'
[dev, release].each do |job|
  step = job.fetch('steps').find { |s| s['name'] == 'Build the APK' }
  check(step && step.fetch('run').include?(command), 'both jobs must use the release APK command')
end
mirror = '.github/scripts/gradle/maven-mirror.init.gradle.kts'
init = File.read(mirror)
check(init.include?('https://maven-central.storage-download.googleapis.com/maven2/') &&
      init.include?('repo.maven.apache.org') &&
      init.include?('pluginManagement.repositories') &&
      init.include?('dependencyResolutionManagement.repositories'),
      'the init script must point Maven Central at Google\'s mirror for plugins and dependencies')
[dev, release].each do |job|
  steps = job.fetch('steps')
  install = steps.index { |s| s.fetch('run', '').include?("cp #{mirror} ~/.gradle/init.d/") }
  build = steps.index { |s| s['name'] == 'Build the APK' }
  check(install && build && install < build,
        'both Android jobs must install the Maven Central mirror init script before the build')
end
steps = dev.fetch('steps')
restore = steps.find { |s| s['id'] == 'gradle-cache' }
check(restore && restore['uses'] == 'actions/cache/restore@v4' &&
      restore.dig('with', 'key').include?("hashFiles('ember-units/ember-client/Dioxus.toml'") &&
      restore.dig('with', 'key').include?('env.DX_VERSION') &&
      restore.dig('with', 'path').include?('~/.gradle/caches'),
      'the Android APK job restores the Gradle caches keyed on the dx version and the build files')
save = steps.find { |s| s['uses'] == 'actions/cache/save@v4' }
check(save && save['if'].include?('always()') &&
      save.dig('with', 'key') == '${{ steps.gradle-cache.outputs.cache-primary-key }}',
      'the Android APK job saves the Gradle caches even when the build fails')
build = steps.find { |s| s['name'] == 'Build the APK' }
check(build.dig('env', 'GRADLE_OPTS').to_s.include?('org.gradle.internal.repository.max.retries=') &&
      build.fetch('run').include?('Received status code (429|5[0-9][0-9])|Too Many Requests'),
      'the Android APK build retries downloads in Gradle and the build on a rate limit')
[dev, release].each do |job|
  check(job.fetch('steps').any? { |s| s.fetch('run', '').include?('.github/scripts/release/check-apk.py "$') },
        'both Android jobs must check the packed APK (check-apk.py)')
end
check(dispatch.fetch('test').fetch('uses') == './.github/workflows/test.yml' && !dispatch.key?('test_android'),
      'the normal development dispatch must run the APK job once through test.yml')

keep = steps.find { |s| s['name'] == 'Keep the APK' }
check(keep && keep['uses'] == 'actions/upload-artifact@v4' &&
      keep.dig('with', 'name') == 'ember-android-arm64-apk' &&
      keep.dig('with', 'path').end_with?('apk/debug/app-debug.apk'),
      'the Android APK job keeps the APK as an artifact for device checks')
puts 'ok: development CI uses the pinned Linux Android SDK/NDK and release APK command'
RUBY
