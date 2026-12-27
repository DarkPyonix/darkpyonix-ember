# The renderer download tries again when the server answers 503, and not when it answers 404.
# Invoke-WebRequest and Start-Sleep are replaced here, so nothing is downloaded and nothing waits.
$ErrorActionPreference = 'Stop'
$env:RUNNER_TEMP = Join-Path ([IO.Path]::GetTempPath()) "fetch-renderer-test-$PID"
New-Item -ItemType Directory -Force $env:RUNNER_TEMP | Out-Null
$rev = 'a' * 40
$lock = Join-Path $env:RUNNER_TEMP 'Cargo.lock'
Set-Content $lock "name = `"compose-rust`"`nversion = `"1.0.0`"`nsource = `"git+https://example.invalid/x?rev=$rev#$rev`""
$calls = @{ schema = 0; tree = 0; asset = 0; waits = 0 }

function Get-Refusal([int]$status) {
  $response = [System.Net.Http.HttpResponseMessage]::new([System.Net.HttpStatusCode]$status)
  return [Microsoft.PowerShell.Commands.HttpResponseException]::new("status $status", $response)
}
function Start-Sleep([double]$Seconds) { $calls.waits++ }
function Invoke-WebRequest([string]$Uri, [string]$OutFile) {
  if ($Uri -like '*schema-hash.txt') {
    $calls.schema++
    if ($calls.schema -le 2) { throw (Get-Refusal 503) }
    return @{ Content = '0123456789abcdef' }
  }
  if ($Uri -like '*renderer-tree.txt') { $calls.tree++; return @{ Content = 'b' * 40 } }
  $calls.asset++
  throw (Get-Refusal 404)
}

$message = ''
try {
  & "$PSScriptRoot/../preview/fetch-renderer.ps1" -Out (Join-Path $env:RUNNER_TEMP 'out') -CargoLock $lock
} catch {
  $message = $_.Exception.Message
}
Remove-Item -Recurse -Force $env:RUNNER_TEMP
$got = "schema $($calls.schema), tree $($calls.tree), asset $($calls.asset), waits $($calls.waits)"
if ($got -ne 'schema 3, tree 1, asset 1, waits 2') { throw "unexpected requests: $got ($message)" }
if ($message -notlike 'renderer-dev has no *') { throw "unexpected error: $message" }
Write-Host "ok: 503 is tried again, 404 is not ($got)"
exit 0
