# Runs on the Windows VM. Starts the real Claude Code (claude.exe) with the
# staged plugin and asks for one LSP hover, to show that Claude Code starts the
# plugin's language server. The model is the host's Ollama.
# Usage: win-claude.ps1 PLUGIN_DIR LABEL [CLAUDE_EXE] [MODEL] [PROMPT]
param([Parameter(Mandatory = $true)][string]$Plugin, [Parameter(Mandatory = $true)][string]$Label,
      [string]$ClaudeExe = 'C:\ct\winkit\claude.exe',
      [string]$Model = 'qwen3-4b-ct32k',
      [string]$Prompt = 'Use the LSP tool (if it is not in your tool list, first call ToolSearch with query select:LSP). Call LSP once with operation hover, filePath app/src/main.rt, line 10, character 5. Then print the raw result and stop.')
$ErrorActionPreference = 'Stop'
if (-not (Test-Path $ClaudeExe)) { Write-Output "SKIPPED: $ClaudeExe not found"; exit 77 }
$pluginDir = (Resolve-Path $Plugin).Path
$sample = (Resolve-Path (Join-Path $PSScriptRoot '..\..\examples\sample')).Path
$work = Join-Path $env:TEMP ("claude-win-$Label-" + [guid]::NewGuid().ToString('N').Substring(0, 6))
$ws = Join-Path $work 'sample'; $home2 = Join-Path $work 'home'
New-Item -ItemType Directory -Force $ws, $home2 | Out-Null
Copy-Item -Recurse -Force "$sample\*" $ws
git -C $ws init -q 2>&1 | Out-Null
git -C $ws -c user.name=t -c user.email=t@t add -A 2>&1 | Out-Null
git -C $ws -c user.name=t -c user.email=t@t commit -q -m init 2>&1 | Out-Null
$env:HOME = $home2; $env:USERPROFILE = $home2; $env:CLAUDE_CONFIG_DIR = "$home2\.claude"
$env:ANTHROPIC_BASE_URL = 'http://172.16.215.1:11434'; $env:ANTHROPIC_AUTH_TOKEN = 'ollama'; $env:ANTHROPIC_API_KEY = ''
$env:CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC = '1'; $env:DISABLE_AUTOUPDATER = '1'; $env:DISABLE_TELEMETRY = '1'
$env:CLAUDE_CODE_GIT_BASH_PATH = 'C:\Program Files\Git\bin\bash.exe'
$dbg = Join-Path $work 'debug.log'; $out = Join-Path $work 'out.txt'; $err = Join-Path $work 'err.txt'
$argl = @('-p', '--model', $Model, '--plugin-dir', $pluginDir, '--allowedTools', 'LSP', '--max-turns', '6', '--debug-file', $dbg, '--output-format', 'text')
# The prompt goes in on standard input: Start-Process does not quote arguments that hold spaces.
$pin = Join-Path $work 'prompt.txt'; Set-Content -Path $pin -Value $Prompt -Encoding utf8
$p = Start-Process -FilePath $ClaudeExe -ArgumentList $argl -WorkingDirectory $ws -NoNewWindow -PassThru -RedirectStandardInput $pin -RedirectStandardOutput $out -RedirectStandardError $err
$seen = @{}
$deadline = (Get-Date).AddSeconds(240)
while (-not $p.HasExited -and (Get-Date) -lt $deadline) {
    $all = Get-CimInstance Win32_Process
    foreach ($q in ($all | ? { $_.Name -like 'rattle-lsp*' })) {
        $chain = @(); $cur = $q
        while ($cur) { $chain += "$($cur.Name)($($cur.ProcessId))"; $cur = $all | ? { $_.ProcessId -eq $cur.ParentProcessId } | select -First 1 }
        $seen[$q.ProcessId] = ($chain -join ' <- ')
    }
    Start-Sleep -Milliseconds 700
}
if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force; Write-Output "TIMEOUT: killed claude.exe pid $($p.Id)" }
Start-Sleep 2
Write-Output "== [$Label] claude: $(& $ClaudeExe --version)"
Write-Output "== [$Label] command: claude.exe $($argl -join ' ')"
Write-Output "== [$Label] process chains seen:"; $seen.Values | Sort-Object -Unique | % { Write-Output "  $_" }
Write-Output "== [$Label] debug log (lsp / plugin / spawn lines):"
if (Test-Path $dbg) { Select-String -Path $dbg -Pattern 'LSP|rattle|spawn|ENOENT' -CaseSensitive:$true | % { $_.Line } | Select-Object -Last 45 | % { Write-Output "  $_" } }
Write-Output "== [$Label] session output:"; if (Test-Path $out) { Get-Content $out -TotalCount 40 | % { Write-Output "  $_" } }
if ((Get-Item $err).Length -gt 0) { Write-Output "== [$Label] stderr:"; Get-Content $err -TotalCount 15 | % { Write-Output "  $_" } }
Get-Process -Name 'rattle-lsp*' -ErrorAction SilentlyContinue | Stop-Process -Force
Copy-Item $dbg (Join-Path $PSScriptRoot "..\..\.ci-stage\debug-$Label.log") -ErrorAction SilentlyContinue
Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
