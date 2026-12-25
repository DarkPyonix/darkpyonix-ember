#!/usr/bin/env bash
# Check that the development job builds the iOS app as the client spec asks: on macos-26, from
# compose-rust's prebuilt renderer (never a renderer build), with no secret, launched on a
# simulator with no server.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../../.."

ruby -ryaml <<'RUBY'
def check(condition, message)
  abort(message) unless condition
end

workflows = '.github/workflows'
job = YAML.load_file("#{workflows}/test.yml").fetch('jobs')['ios']
check(job, 'test.yml must contain the iOS app job')
dispatch = YAML.load_file("#{workflows}/ci.yml").fetch('jobs')

check(job.fetch('name') == 'Build iOS app (simulator)', 'the iOS job is named "Build iOS app (simulator)"')
# Compose's iOS objects need the iOS 26 SDK; macos-latest (macos-15) cannot link them.
check(job.fetch('runs-on') == 'macos-26', 'the iOS job runs on macos-26')

text = job.to_yaml
check(!text.include?('secrets.'), 'the iOS job reads no secret')
['renderer/desktop/scripts', 'renderer/ios', 'gradle', 'amper', './kotlin', 'native-image'].each do |word|
  check(!text.downcase.include?(word), "the iOS job builds no renderer (#{word})")
end
script = File.read('ember-units/ember-client/scripts/build-ios.sh')
check(!script.include?('secrets'), 'build-ios.sh reads no secret')
['gradle', 'amper', './kotlin', 'native-image'].each do |word|
  check(!script.downcase.include?(word), "build-ios.sh builds no renderer (#{word})")
end
check(script.include?('releases/download/$release/$asset') && script.include?('.sha256'),
      'build-ios.sh downloads the prebuilt renderer and checks its checksum')

steps = job.fetch('steps')
check(steps.first(2).last.fetch('run', '').include?('ios-dev-ci.test.sh'), 'the iOS job checks itself first')
check(steps.any? { |s| s.dig('with', 'targets') == 'aarch64-apple-ios-sim' }, 'the iOS job needs the simulator Rust target')
check(steps.any? { |s| s.fetch('run', '').include?('cargo test --locked --lib fr_l36_1') },
      'the iOS job runs the fr_l36_1 tests')
check(steps.any? { |s| s.fetch('run', '').include?('./scripts/build-ios.sh --target sim --locked') },
      'the iOS job builds the simulator bundle')
launch = steps.find { |s| s['name'] == 'Launch it on a simulator' }
check(launch, 'the iOS job launches the app')
run = launch.fetch('run')
['xcrun simctl boot', 'xcrun simctl install', 'SIMCTL_CHILD_EMBER_CR_SHELL=', 'xcrun simctl launch',
 'kill -0', 'xcrun simctl io "$udid" screenshot'].each do |piece|
  check(run.include?(piece), "the launch step must contain #{piece}")
end
check(!run.include?('EMBER_DEMO_DATA'), 'the launch step asks for no demo data')
check(steps.any? { |s| s['uses'] == 'actions/upload-artifact@v4' && s['if'] == 'always()' },
      'the iOS job keeps its screenshots')
check(dispatch.fetch('test').fetch('uses') == './.github/workflows/test.yml' && !dispatch.key?('test_ios'),
      'the normal development dispatch must run the iOS job once through test.yml')

puts 'ok: development CI builds the iOS app on macos-26 from the prebuilt renderer and launches it'
RUBY
