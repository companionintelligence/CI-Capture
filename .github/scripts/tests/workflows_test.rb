# frozen_string_literal: true

# What can be checked about the release workflows without GitHub: their shape, and the shell inside them.
require 'fileutils'
require 'json'
require 'open3'
require 'tmpdir'
require 'yaml'

ROOT = File.expand_path('../../..', __dir__)
FAILURES = []

def workflow(name)
  YAML.load_file(File.join(ROOT, '.github', 'workflows', name))
end

def action(name)
  YAML.load_file(File.join(ROOT, '.github', 'actions', name, 'action.yml'))
end

def check(what)
  FAILURES << what unless yield
rescue StandardError => e
  FAILURES << "#{what} (#{e.class}: #{e.message})"
end

# Run a step's script the way Actions runs a bash step.
def run_step(step, env = {}, dir: ROOT)
  Open3.capture2e(env, 'bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', step.fetch('run'), chdir: dir)
end

# The outputs and the log of release.yml's metadata step. Unless overridden, the run is a dry run of
# v1.0.0-dev.1 started by hand from main.
def resolve_release(step, overrides = {})
  Dir.mktmpdir do |dir|
    output = File.join(dir, 'output')
    env = {
      'GITHUB_OUTPUT' => output, 'EVENT_NAME' => 'workflow_dispatch',
      'DISPATCH_TAG' => 'v1.0.0-dev.1', 'DISPATCH_PRERELEASE' => 'true',
      'DISPATCH_ENVIRONMENT' => 'dev', 'DISPATCH_PLATFORMS' => 'all', 'DISPATCH_DRY_RUN' => 'true',
      'DISPATCH_PUBLISH_ARM64' => 'false', 'DISPATCH_PUBLISH_PACKAGES' => 'false',
      'REF_NAME' => 'main', 'GITHUB_REF_FOR_RELEASE' => 'refs/heads/main'
    }.merge(overrides)
    log, status = run_step(step, env)
    raise log unless status.success?

    [File.readlines(output, chomp: true).to_h { |line| line.split('=', 2) }, log]
  end
end

# The artifacts of the build matrix and of the preview matrix, as release.yml resolves them.
def release_legs(step, platforms:, publish_arm64:)
  values, = resolve_release(step, 'DISPATCH_PLATFORMS' => platforms, 'DISPATCH_PUBLISH_ARM64' => publish_arm64.to_s)
  legs = %w[matrix preview_matrix].map { |key| JSON.parse(values.fetch(key)).fetch('include').map { |leg| leg.fetch('artifact') } }
  legs << values.fetch('has_previews')
end

# The last part of release.yml's concurrency group, read as Ruby.
def queue_of(expression, event:, input:)
  ruby = expression.gsub("format('{0}', inputs.dry_run)", 'input.to_s').gsub('github.event_name', 'event')
  binding.eval(ruby)
end

# A job's condition in release.yml, read as Ruby.
def holds?(condition, outputs, publish_packages)
  ruby = condition.gsub(/needs\.release-metadata\.outputs\.(\w+)/) { "outputs.fetch('#{Regexp.last_match(1)}')" }
                  .gsub('inputs.publish_packages', 'publish_packages')
  binding.eval(ruby)
end

# The jobs that start: those whose needs all started, none of them the failed one, and whose own
# condition holds. In the file a job comes after the ones it needs.
def started_jobs(jobs, outputs, publish_packages, failed: nil)
  jobs.each_with_object([]) do |(name, job), started|
    next unless Array(job['needs']).all? { |need| need != failed && started.include?(need) }

    started << name if !job.key?('if') || holds?(job['if'], outputs, publish_packages)
  end
end

# Whether a job can publish: it may write, calls another workflow, or is given a secret that is neither
# for signing nor SENTRY_DSN. id-token is what Windows signing logs in with.
def publishes?(job)
  job.fetch('permissions', {}).any? { |scope, level| level == 'write' && scope != 'id-token' } ||
    job.key?('uses') ||
    JSON.generate(job).scan(/secrets\.(\w+)/).flatten.any? { |name| !name.match?(/\A(APPLE_|AZURE_|SENTRY_DSN\z)/) }
end

# An expression of the build job that depends on dry_run and on SENTRY_DSN, read as Ruby.
def build_value(expression, dry_run:, secret:)
  ruby = expression[/\A\$\{\{ (.+) \}\}\z/, 1].gsub('needs.release-metadata.outputs.dry_run', 'dry_run')
                                              .gsub('secrets.SENTRY_DSN', 'secret')
  binding.eval(ruby)
end

# publish-package-managers.yml: publishing and its overrides are off unless asked for, and the
# overrides reach the script in the dry run and in the publish job alike.
managers = workflow('publish-package-managers.yml')
triggers = managers.fetch(true) { managers.fetch('on') } # YAML 1.1 reads the key `on` as true
scripts = managers.fetch('jobs').values.flat_map { |job| job.fetch('steps') }
                  .select { |step| step['run'].to_s.include?('publish-package-managers.sh') }
check('the publisher runs in the dry run and in the publish job') { scripts.length == 2 }
%w[publish allow_downgrade allow_overwrite].each do |input|
  check("#{input} is off unless asked for") do
    %w[workflow_dispatch workflow_call].all? { |event| triggers.dig(event, 'inputs', input, 'default') == false }
  end
end
%w[allow_downgrade allow_overwrite].each do |input|
  check("#{input} reaches the publisher") do
    scripts.all? { |step| step.dig('env', input.upcase) == "${{ inputs.#{input} }}" }
  end
end

# publish-package-managers.yml: a run asked to publish without the token fails.
publish = managers.fetch('jobs').fetch('publish')
guard, *later = publish.fetch('steps')
output, status = run_step(guard)
check('the publish job starts with the step for a missing token') { guard['if'] == "env.TOKEN_CONFIGURED != 'true'" }
check('that step fails with an error annotation') { !status.success? && output.include?('::error::') }
check('no later publish step is skipped over quietly') { later.none? { |step| step.key?('if') } }

# release.yml: ARM64 previews are built apart, where they cannot hold the release back.
release = workflow('release.yml')
jobs = release.fetch('jobs')
resolve = jobs.fetch('release-metadata').fetch('steps').find { |step| step['id'] == 'meta' }
signed = %w[macos-arm64 macos-intel linux-x64 windows-x64]
every = %w[macos-arm64 macos-intel linux-x64 linux-arm64 windows-x64 windows-arm64]
[
  ['all', false, [signed, %w[linux-arm64 windows-arm64], 'true']],
  ['all', true, [every, [], 'false']],
  ['macos-only', false, [%w[macos-arm64 macos-intel], [], 'false']],
  ['linux-only', false, [%w[linux-x64], %w[linux-arm64], 'true']],
  ['linux-only', true, [%w[linux-x64 linux-arm64], [], 'false']],
  ['windows-only', false, [%w[windows-x64], %w[windows-arm64], 'true']]
].each do |platforms, publish_arm64, expected|
  check("legs for #{platforms}, publish_arm64 #{publish_arm64}") do
    release_legs(resolve, platforms: platforms, publish_arm64: publish_arm64) == expected
  end
end

preview = jobs.fetch('preview')
check('no job waits for the previews') { jobs.values.none? { |job| Array(job['needs']).include?('preview') } }
check('the release waits for the signed builds') { jobs.fetch('release').fetch('needs') == %w[release-metadata build] }
check('the tests run in the preflight job') { jobs.dig('preflight', 'steps').any? { |step| step['run'].to_s.start_with?('cargo test ') } }
check('a failed test fails the preflight job') do
  [jobs.fetch('preflight'), *jobs.dig('preflight', 'steps')].none? { |part| part.key?('continue-on-error') }
end
check('nothing is signed before the tests passed') { jobs.dig('build', 'needs') == %w[release-metadata preflight] && !jobs.fetch('build').key?('if') }
check('the build job takes the build matrix') { jobs.dig('build', 'strategy', 'matrix') == '${{ fromJSON(needs.release-metadata.outputs.matrix) }}' }
check('the preview job takes the preview matrix') { preview.dig('strategy', 'matrix') == '${{ fromJSON(needs.release-metadata.outputs.preview_matrix) }}' }
check('previews run outside the release environment') { !preview.key?('environment') }
check('previews get a read-only token') { preview.fetch('permissions') == { 'contents' => 'read' } }
check('previews are given no secret') { !YAML.dump(preview).include?('secrets.') }
check('the release never takes a preview artifact') do
  name = preview.fetch('steps').last.dig('with', 'name')
  pattern = jobs.fetch('release').fetch('steps').filter_map { |step| step.dig('with', 'pattern') }.first
  pattern == 'companion-capture-*' && name.start_with?('preview-')
end

# release.yml: a manual run is a dry run unless dry_run is unticked.
inputs = release.fetch(true) { release.fetch('on') }.dig('workflow_dispatch', 'inputs')
check('dry_run is on unless unticked') { inputs.fetch('dry_run').values_at('type', 'default') == ['boolean', true] }
check('dry_run reaches the metadata step') { resolve.dig('env', 'DISPATCH_DRY_RUN') == '${{ inputs.dry_run }}' }
check('the other jobs read what the metadata step resolved') do
  jobs.dig('release-metadata', 'outputs', 'dry_run') == '${{ steps.meta.outputs.dry_run }}'
end

queue = release.dig('concurrency', 'group')[/\A.+ \}\}-\$\{\{ (.+) \}\}\z/, 1]
pushed_tag = { 'EVENT_NAME' => 'push', 'DISPATCH_DRY_RUN' => '', 'REF_NAME' => 'v1.0.0', 'GITHUB_REF_FOR_RELEASE' => 'refs/tags/v1.0.0' }
[
  ['a manual run', {}, 'workflow_dispatch', true, 'true'],
  ['a manual run with dry_run unticked', { 'DISPATCH_DRY_RUN' => 'false' }, 'workflow_dispatch', false, 'false'],
  ['a manual run without the input', { 'DISPATCH_DRY_RUN' => '' }, 'workflow_dispatch', nil, 'true'],
  ['a pushed tag', pushed_tag, 'push', nil, 'false']
].each do |what, env, event, input, dry_run|
  check("#{what} resolves dry_run #{dry_run}") { resolve_release(resolve, env).first.fetch('dry_run') == dry_run }
  check("#{what} queues with runs of its kind") do
    queue_of(queue, event: event, input: input) == (dry_run == 'true' ? 'dry-run' : 'publish')
  end
end

# release.yml: a dry run builds and keeps the installers, and publishes nothing.
production = { 'DISPATCH_TAG' => 'v1.0.0', 'DISPATCH_PRERELEASE' => 'false', 'DISPATCH_ENVIRONMENT' => 'production',
               'GITHUB_REF_FOR_RELEASE' => 'refs/tags/v1.0.0' }
check('no condition starts a job whose needs were skipped') do
  jobs.values.none? { |job| job['if'].to_s.match?(/(always|failure|cancelled)\(\)/) }
end
%w[dev production].product(%w[all macos-only], [false, true], [true, false]).each do |environment, platforms, packages, dry_run|
  env = (environment == 'production' ? production : {}).merge(
    'DISPATCH_PLATFORMS' => platforms, 'DISPATCH_PUBLISH_PACKAGES' => packages.to_s, 'DISPATCH_DRY_RUN' => dry_run.to_s
  )
  expected = %w[release-metadata preflight build]
  expected << 'preview' if platforms == 'all'
  unless dry_run
    expected += %w[release upload-r2]
    expected << 'package-managers' if environment == 'production' && platforms == 'all'
    expected << 'container' if environment == 'production' && packages
  end
  check("jobs of a #{environment} #{platforms} run, publish_packages #{packages}, dry_run #{dry_run}") do
    started_jobs(jobs, resolve_release(resolve, env).first, packages) == expected
  end
end
check('a dry run says that publish_packages does nothing') do
  _, log = resolve_release(resolve, production.merge('DISPATCH_PUBLISH_PACKAGES' => 'true'))
  log.include?('::warning::publish_packages is ignored in a dry run.')
end

check('the workflow as a whole hands out no secret and no write access') do
  release.fetch('permissions') == { 'contents' => 'read' } && !JSON.generate(release.fetch('env')).include?('secrets.')
end
publishing, rehearsed = jobs.partition { |_, job| publishes?(job) }.map(&:to_h)
check('these are the jobs that can publish') { publishing.keys == %w[release upload-r2 package-managers container] }
%w[preflight build].each do |failed|
  check("no job that can publish starts when #{failed} failed") do
    outputs, = resolve_release(resolve, production.merge('DISPATCH_DRY_RUN' => 'false', 'DISPATCH_PUBLISH_PACKAGES' => 'true'))
    (started_jobs(jobs, outputs, true) & publishing.keys) == publishing.keys &&
      (started_jobs(jobs, outputs, true, failed: failed) & publishing.keys).empty?
  end
end
publishing.each do |name, job|
  check("#{name} refuses a dry run by its own condition") do
    ['true', ''].none? do |dry_run|
      holds?(job.fetch('if'), { 'dry_run' => dry_run, 'environment' => 'production', 'platforms' => 'all' }, true)
    end
  end
end
check('no other job releases, uploads or pushes') do
  steps = rehearsed.values.flat_map { |job| job.fetch('steps') } +
          %w[packager-setup upload-installers].flat_map { |name| action(name).dig('runs', 'steps') }
  steps.none? do |step|
    step.values_at('uses', 'run').join(' ')
        .match?(/action-gh-release|login-action|build-push-action|wrangler|gh release|git push|git tag|npm publish|docker push/)
  end
end
check('a dry run keeps its installers') do
  last = jobs.dig('build', 'steps').last
  last['uses'] == './.github/actions/upload-installers' && !last.key?('if')
end

dsn = jobs.dig('build', 'steps').find { |step| step['name'] == 'Build installers' }.dig('env', 'SENTRY_DSN')
configured = jobs.dig('build', 'env', 'SENTRY_CONFIGURED')
check('SENTRY_DSN is referred to only where dry_run is asked') { JSON.generate(rehearsed).scan('secrets.SENTRY_DSN').length == 2 }
check('a dry run is not given SENTRY_DSN') do
  ['true', ''].all? do |dry_run|
    build_value(dsn, dry_run: dry_run, secret: 'dsn') == '' && build_value(configured, dry_run: dry_run, secret: 'dsn') == 'false'
  end
end
check('a publishing run is given SENTRY_DSN') do
  build_value(dsn, dry_run: 'false', secret: 'dsn') == 'dsn' && build_value(configured, dry_run: 'false', secret: 'dsn') == 'true'
end

# upload-installers: the installers at the top of dist/ are collected, the packaging internals are not.
collect = action('upload-installers').dig('runs', 'steps').first
Dir.mktmpdir do |dir|
  FileUtils.mkdir_p(File.join(dir, 'dist', '.cargo-packager', 'deb'))
  %w[app_amd64.deb app_x86_64.tar.gz PKGBUILD app-setup.exe .cargo-packager/deb/control.tar.gz].each do |file|
    File.write(File.join(dir, 'dist', file), 'x')
  end
  log, status = run_step(collect, dir: dir)
  check('the installers are collected, and only those') do
    raise log unless status.success?

    Dir.children(File.join(dir, 'release-artifacts')).sort == %w[PKGBUILD app-setup.exe app_amd64.deb app_x86_64.tar.gz]
  end
end
action('packager-setup') # parses

# packages.yml: the concurrency group and the push gate ask the same question.
packages = workflow('packages.yml')
gate = packages.dig('jobs', 'container', 'env', 'PUBLISH')[/\A\$\{\{ (.+) && 'true' \|\| 'false' \}\}\z/, 1]
grouped = packages.dig('concurrency', 'group')[/.*\$\{\{ (.+) && 'publish' \|\| 'build' \}\}\z/, 1]
check('a run is grouped as publishing exactly when it pushes') { !gate.nil? && gate == grouped }

# The condition read as Ruby, for the three values it looks at.
def pushes?(condition, input:, event:, file:)
  workflow_ref = "companionintelligence/CI-Capture/.github/workflows/#{file}@refs/heads/main"
  ruby = condition.gsub('contains(github.workflow_ref, ', 'workflow_ref.include?(')
                  .gsub('inputs.publish', 'input')
                  .gsub('github.event_name', 'event')
  binding.eval(ruby)
end

[
  ['a push of its own', nil, 'push', 'packages.yml', true],
  ['a pull request', nil, 'pull_request', 'packages.yml', false],
  ['a manual run', false, 'workflow_dispatch', 'packages.yml', false],
  ['a manual run with publish', true, 'workflow_dispatch', 'packages.yml', true],
  ['a call with publish', true, 'workflow_dispatch', 'release.yml', true],
  ['a call without publish', false, 'workflow_dispatch', 'release.yml', false],
  ['a call without publish from a pushed tag', false, 'push', 'release.yml', false]
].each do |what, input, event, file, expected|
  check("packages.yml: #{what} #{expected ? 'pushes' : 'only builds'}") do
    pushes?(gate, input: input, event: event, file: file) == expected
  end
end

abort FAILURES.map { |failure| "FAIL: #{failure}" }.join("\n") unless FAILURES.empty?
puts 'ok  release workflows'
