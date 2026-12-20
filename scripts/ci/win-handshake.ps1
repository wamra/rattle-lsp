# Runs on the Windows VM (see the windows job in scripts/ci-local.sh).
# Checks `--version` of a rattle-lsp binary, then drives a real stdio session:
# initialize, initialized, shutdown, exit. Passes when stdout holds exactly two
# protocol frames (the initialize and shutdown responses), the initialize result
# has capabilities, and the exit code is 0.
# Usage: win-handshake.ps1 EXE VERSION
param([Parameter(Mandatory = $true)][string]$Exe, [Parameter(Mandatory = $true)][string]$Version)
$ErrorActionPreference = 'Stop'
$exePath = (Resolve-Path $Exe).Path

$v = ((& $exePath --version) | Out-String).Trim()
if ($v -ne "rattle-lsp $Version") { Write-Output "FAIL: --version printed '$v', expected 'rattle-lsp $Version'"; exit 1 }

function Add-Frame($stream, [string]$json) {
    $body = [Text.Encoding]::UTF8.GetBytes($json)
    $head = [Text.Encoding]::ASCII.GetBytes("Content-Length: $($body.Length)`r`n`r`n")
    $stream.Write($head, 0, $head.Length)
    $stream.Write($body, 0, $body.Length)
}

$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $exePath
$psi.Arguments = 'serve'
$psi.RedirectStandardInput = $true
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$psi.UseShellExecute = $false
$p = [System.Diagnostics.Process]::Start($psi)
$out = New-Object System.IO.MemoryStream
$err = New-Object System.IO.MemoryStream
$outTask = $p.StandardOutput.BaseStream.CopyToAsync($out)
$errTask = $p.StandardError.BaseStream.CopyToAsync($err)

$in = New-Object System.IO.MemoryStream
Add-Frame $in '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"processId":null,"rootUri":null,"capabilities":{}}}'
Add-Frame $in '{"jsonrpc":"2.0","method":"initialized","params":{}}'
Add-Frame $in '{"jsonrpc":"2.0","id":2,"method":"shutdown","params":null}'
Add-Frame $in '{"jsonrpc":"2.0","method":"exit","params":null}'
$bytes = $in.ToArray()
$p.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
$p.StandardInput.BaseStream.Flush()
$p.StandardInput.Close()

if (-not $p.WaitForExit(30000)) { $p.Kill(); Write-Output "FAIL: server did not exit within 30 s"; exit 1 }
[void]$outTask.Wait(5000)
[void]$errTask.Wait(5000)
$text = [Text.Encoding]::UTF8.GetString($out.ToArray())
$frames = ([regex]::Matches($text, 'Content-Length: ')).Count
if (-not $text.StartsWith('Content-Length: ')) { Write-Output "FAIL: stdout does not start with a frame: $text"; exit 1 }
if ($frames -ne 2) { Write-Output "FAIL: expected 2 frames on stdout, found $frames"; exit 1 }
if ($text -notmatch '"capabilities"') { Write-Output "FAIL: initialize result has no capabilities"; exit 1 }
if ($p.ExitCode -ne 0) { Write-Output "FAIL: exit code $($p.ExitCode)"; exit 1 }
Write-Output "OK ${Exe}: $v; handshake, shutdown and exit 0"
