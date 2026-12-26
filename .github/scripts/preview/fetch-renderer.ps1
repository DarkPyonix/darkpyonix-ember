# Downloads the compose-rust renderer for Windows and verifies its checksum.
#
# The renderer must be built from the same schema and the same renderer/ code as the
# compose-rust crate Ember pins: compose-rust's build script refuses another schema, and a
# renderer of other renderer/ code draws what that code draws. The script reads the pinned
# compose-rust rev from -CargoLock, reads the schema hash and the renderer/ tree at that rev
# (compose-rust/schema-hash.txt and compose-rust/renderer-tree.txt), and takes compose-rust's
# renderer-dev asset for both:
#
#   compose-rust-renderer-schema-<hash>-<first 12 digits of the tree>-windows-x64.tar.gz
#
# renderer-dev keeps develop's current renderer and every released version's, so a pin to
# either finds its own. A pin whose renderer is not there fails here, naming both keys.
param(
  [Parameter(Mandatory)][string]$Out,
  [Parameter(Mandatory)][string]$CargoLock
)
$ErrorActionPreference = 'Stop'
$repo = 'https://github.com/DarkPyonix/compose-rust'
$tmp = Join-Path $env:RUNNER_TEMP 'renderer-dl'
New-Item -ItemType Directory -Force $tmp, $Out | Out-Null

function Get-Asset([string]$base, [string]$name) {
  Invoke-WebRequest "$base/$name" -OutFile "$tmp\$name"
  Invoke-WebRequest "$base/$name.sha256" -OutFile "$tmp\$name.sha256"
  $want = ((Get-Content "$tmp\$name.sha256" -Raw).Trim() -split '\s+')[0].ToLower()
  $got = (Get-FileHash "$tmp\$name" -Algorithm SHA256).Hash.ToLower()
  if ($want -ne $got) { throw "checksum mismatch for ${name}: want $want, got $got" }
  return "$tmp\$name"
}

function Get-PinnedFile([string]$rev, [string]$path) {
  return ([string](Invoke-WebRequest "https://raw.githubusercontent.com/DarkPyonix/compose-rust/$rev/$path").Content).Trim().ToLower()
}

$lock = Get-Content $CargoLock -Raw
$m = [regex]::Match($lock, 'name = "compose-rust"\s*\r?\nversion = "[^"]*"\s*\r?\nsource = "git\+[^"#]*#([0-9a-f]{40})"')
if (-not $m.Success) { throw "no compose-rust git source in $CargoLock" }
$rev = $m.Groups[1].Value

$schema = (Get-PinnedFile $rev 'compose-rust/schema-hash.txt') -replace '^0x', ''
if ($schema -notmatch '^[0-9a-f]{16}$') { throw "unexpected schema hash at compose-rust ${rev}: $schema" }
$tree = Get-PinnedFile $rev 'compose-rust/renderer-tree.txt'
if ($tree -notmatch '^[0-9a-f]{40}$') { throw "unexpected renderer tree at compose-rust ${rev}: $tree" }
Write-Host "compose-rust $rev has schema $schema and renderer tree $tree"

$name = "compose-rust-renderer-schema-$schema-$($tree.Substring(0, 12))-windows-x64.tar.gz"
try {
  $archive = Get-Asset "$repo/releases/download/renderer-dev" $name
} catch {
  if ($_.Exception.Message -like 'checksum mismatch*') { throw }
  throw "renderer-dev has no $name (schema $schema, renderer tree $tree, compose-rust $rev). Pin a compose-rust revision that develop has published, or run compose-rust's Publish schema renderer for it."
}
Write-Host "renderer: renderer-dev $name"

tar -xzf $archive -C $Out
if ($LASTEXITCODE -ne 0) { throw 'tar failed' }
$have = ((Get-Content (Join-Path $Out 'schema-hash.txt') -Raw).Trim().ToLower()) -replace '^0x', ''
if ($have -ne $schema) { throw "the renderer is for schema $have, the pinned crate is $schema" }
$haveTree = (Get-Content (Join-Path $Out 'renderer-tree.txt') -Raw).Trim().ToLower()
if ($haveTree -ne $tree) { throw "the renderer is for renderer tree $haveTree, the pinned crate is $tree" }
Get-ChildItem $Out -Recurse | Select-Object -First 60 FullName
