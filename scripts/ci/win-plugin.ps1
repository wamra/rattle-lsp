# Runs on the Windows VM (see the windows job in scripts/ci-local.sh).
# Checks the staged plugin tree: starts <plugin>\bin\rattle-lsp as a native
# process the way Claude Code does (Node child_process.spawn, no shell, the
# path without an extension), and checks that the Git Bash launcher still works.
# Usage: win-plugin.ps1 PLUGIN_DIR VERSION
param([Parameter(Mandatory = $true)][string]$Plugin, [Parameter(Mandatory = $true)][string]$Version)
$ErrorActionPreference = 'Stop'
$pluginDir = (Resolve-Path $Plugin).Path
$target = Join-Path $pluginDir 'bin\rattle-lsp'
$failed = 0
function Check([string]$name, [bool]$ok, $detail = '') {
    if ($ok) { Write-Output "PASS [plugin] $name" } else { $script:failed++; Write-Output "FAIL [plugin] $name :: $detail" }
}
$cpu = $env:PROCESSOR_IDENTIFIER
$expected = if ($env:PROCESSOR_ARCHITECTURE -match 'ARM' -or $env:PROCESSOR_ARCHITEW6432 -match 'ARM' -or $cpu -match '^ARM') { 'arm64' } else { 'amd64' }
Write-Output "[plugin] machine: $cpu ($expected expected)"

$node = Get-Command node -ErrorAction SilentlyContinue
if ($null -eq $node) {
    Write-Output 'FAIL [plugin] node is not installed on the VM, so the native spawn cannot be tested'
    $failed++
} else {
    $pwsh = (Get-Process -Id $PID).Path
    $js = Join-Path $PSScriptRoot 'win-plugin.js'
    $lines = & $node.Source $js $target $Version $pwsh $expected 2>&1
    $lines | ForEach-Object { Write-Output "[plugin] $_" }
    if ($LASTEXITCODE -ne 0) { $failed++ }
}

$bash = 'C:\Program Files\Git\bin\bash.exe'
if (Test-Path $bash) {
    $posix = ($pluginDir -replace '\\', '/')
    $v = (& $bash -c "'$posix/bin/rattle-lsp' --version" 2>&1 | Out-String).Trim()
    Check 'Git Bash: the sh launcher still starts a binary' ($v -eq "rattle-lsp $Version") $v
} else {
    Write-Output '[plugin] Git Bash not installed: sh launcher not tested'
}
if ($failed -ne 0) { exit 1 }
