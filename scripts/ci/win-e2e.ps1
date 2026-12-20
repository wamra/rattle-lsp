# Runs on the Windows VM (see the windows job in scripts/ci-local.sh).
# Drives a rattle-lsp binary over stdio against a copy of examples/sample in a
# temp directory whose name has a space and a non-ASCII letter, then runs the
# rename and check commands on another copy. Prints one PASS or FAIL line per
# check and exits 1 when any check failed.
# Usage: win-e2e.ps1 EXE LABEL
param([Parameter(Mandatory = $true)][string]$Exe, [Parameter(Mandatory = $true)][string]$Label)
$ErrorActionPreference = 'Stop'
$exePath = (Resolve-Path $Exe).Path
$repo = (Get-Location).Path
$sampleSrc = Join-Path $repo 'examples\sample'
$eacute = [string][char]0xE9
$clef = [char]::ConvertFromUtf32(0x1D11E)
$utf8 = New-Object System.Text.UTF8Encoding($false)
$script:failed = 0
$script:passed = 0
$bs = [string][char]92

function Check([string]$name, [bool]$ok, $detail = '') {
    if ($ok) { $script:passed++; Write-Output "PASS [$Label] $name" }
    else { $script:failed++; Write-Output "FAIL [$Label] $name :: $detail" }
}
function Show($v) { if ($null -eq $v) { return 'null' }; ($v | ConvertTo-Json -Depth 8 -Compress) }

function NewWorkspace([string]$tag) {
    $root = Join-Path $env:TEMP ("rattle e2e $eacute $tag " + [guid]::NewGuid().ToString('N').Substring(0, 6))
    New-Item -ItemType Directory -Force $root | Out-Null
    Copy-Item -Recurse -Force (Join-Path $sampleSrc '*') $root
    return $root
}
function WriteText([string]$path, [string]$text) {
    New-Item -ItemType Directory -Force (Split-Path $path) | Out-Null
    [IO.File]::WriteAllText($path, $text, $utf8)
}
function ReadText([string]$path) { [IO.File]::ReadAllText($path, $utf8) }

# ---- URIs -----------------------------------------------------------------
function Encode([string]$s) {
    $sb = New-Object System.Text.StringBuilder
    foreach ($b in $utf8.GetBytes($s)) {
        $c = [char]$b
        if (($c -match '[A-Za-z0-9\-._~/]') -and $b -lt 128) { [void]$sb.Append($c) } else { [void]$sb.Append(('%{0:X2}' -f $b)) }
    }
    $sb.ToString()
}
# file:///C:/dir/a%20b.rt
function PlainUri([string]$path) { 'file:///' + $path.Substring(0, 2) + (Encode $path.Substring(2).Replace($bs, '/')) }
# file:///c%3A/dir/a%20b.rt (lowercase drive, escaped colon: what VS Code sends)
function EditorUri([string]$path) { 'file:///' + $path.Substring(0, 1).ToLowerInvariant() + '%3A' + (Encode $path.Substring(2).Replace($bs, '/')) }
function UriToPath([string]$uri) {
    $p = [Uri]::UnescapeDataString($uri.Substring('file:///'.Length)).Replace('/', $bs)
    $p
}
function SamePath([string]$a, [string]$b) { [string]::Equals($a, $b, [StringComparison]::OrdinalIgnoreCase) }

# ---- LSP client -----------------------------------------------------------
$script:proc = $null; $script:nextId = 0; $script:notes = New-Object System.Collections.ArrayList
function ReadExact([int]$n) {
    $buf = New-Object byte[] $n; $off = 0
    while ($off -lt $n) {
        $t = $script:proc.StandardOutput.BaseStream.ReadAsync($buf, $off, $n - $off)
        if (-not $t.Wait(60000)) { throw 'timed out reading from the server' }
        if ($t.Result -le 0) { throw 'the server closed stdout' }
        $off += $t.Result
    }
    , $buf
}
function ReadFrame {
    $h = New-Object System.Text.StringBuilder
    while ($true) {
        $b = ReadExact 1
        [void]$h.Append([char]$b[0])
        if ($h.Length -ge 4 -and $h.ToString().EndsWith("`r`n`r`n")) { break }
        if ($h.Length -gt 200) { throw "stdout is not a protocol frame: $h" }
    }
    $m = [regex]::Match($h.ToString(), '^Content-Length: (\d+)\r\n')
    if (-not $m.Success) { throw "bad frame header: $h" }
    $body = ReadExact ([int]$m.Groups[1].Value)
    $utf8.GetString($body) | ConvertFrom-Json
}
function Send($obj) {
    $body = $utf8.GetBytes(($obj | ConvertTo-Json -Depth 20 -Compress))
    $head = [Text.Encoding]::ASCII.GetBytes("Content-Length: $($body.Length)`r`n`r`n")
    $s = $script:proc.StandardInput.BaseStream
    $s.Write($head, 0, $head.Length); $s.Write($body, 0, $body.Length); $s.Flush()
}
function Notify([string]$method, $params) { Send ([ordered]@{ jsonrpc = '2.0'; method = $method; params = $params }) }
function Request([string]$method, $params) {
    $script:nextId++; $id = $script:nextId
    Send ([ordered]@{ jsonrpc = '2.0'; id = $id; method = $method; params = $params })
    while ($true) {
        $f = ReadFrame
        $hasMethod = $null -ne $f.PSObject.Properties['method']
        $hasId = $null -ne $f.PSObject.Properties['id']
        if ($hasMethod -and $hasId) { Send ([ordered]@{ jsonrpc = '2.0'; id = $f.id; result = $null }); continue }
        if ($hasMethod) { [void]$script:notes.Add($f); continue }
        if ($f.id -eq $id) {
            if ($null -ne $f.PSObject.Properties['error']) { throw "$method failed: $(Show $f.error)" }
            return $f.result
        }
    }
}
function DiagnosticsFor([string]$uri) {
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline) {
        for ($i = $script:notes.Count - 1; $i -ge 0; $i--) {
            $n = $script:notes[$i]
            if ($n.method -eq 'textDocument/publishDiagnostics' -and $n.params.uri -eq $uri) { return , @($n.params.diagnostics) }
        }
        $f = ReadFrame
        if ($null -ne $f.PSObject.Properties['method']) {
            if ($null -ne $f.PSObject.Properties['id']) { Send ([ordered]@{ jsonrpc = '2.0'; id = $f.id; result = $null }) } else { [void]$script:notes.Add($f) }
        }
    }
    throw "no diagnostics published for $uri"
}
function StartServer([string]$exe) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $exe; $psi.ArgumentList.Add('serve')
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $psi.UseShellExecute = $false
    $script:proc = [System.Diagnostics.Process]::Start($psi)
    $script:errTask = $script:proc.StandardError.ReadToEndAsync()
    $script:nextId = 0; $script:notes.Clear()
}
function StopServer {
    try { [void](Request 'shutdown' $null); Notify 'exit' $null } catch { }
    if (-not $script:proc.WaitForExit(15000)) { $script:proc.Kill(); return -999 }
    return $script:proc.ExitCode
}
function Pos([string]$text, [string]$needle, [int]$nth, [int]$delta) {
    $idx = -1
    for ($k = 0; $k -le $nth; $k++) { $idx = $text.IndexOf($needle, $idx + 1, [StringComparison]::Ordinal); if ($idx -lt 0) { throw "'$needle' #$nth not in text" } }
    $before = $text.Substring(0, $idx)
    $line = ($before.ToCharArray() | ? { $_ -eq "`n" }).Count
    $col = $idx - ($before.LastIndexOf("`n") + 1) + $delta
    [ordered]@{ line = $line; character = $col }
}
function Doc([string]$uri) { [ordered]@{ uri = $uri } }
function At([string]$uri, $pos) { [ordered]@{ textDocument = (Doc $uri); position = $pos } }
function OpenDoc([string]$uri, [string]$text) {
    Notify 'textDocument/didOpen' ([ordered]@{ textDocument = [ordered]@{ uri = $uri; languageId = 'rattle'; version = 1; text = $text } })
}
function Locs($r) {
    $a = @($r); $out = @()
    foreach ($l in $a) {
        if ($null -eq $l) { continue }
        if ($null -ne $l.PSObject.Properties['targetUri']) { $out += [pscustomobject]@{ uri = $l.targetUri; range = $l.targetSelectionRange } }
        else { $out += [pscustomobject]@{ uri = $l.uri; range = $l.range } }
    }
    , $out
}

# ---- 1. the language server over stdio ------------------------------------
$ws = NewWorkspace 'lsp'
$mainPath = Join-Path $ws 'app\src\main.rt'
$libPath = Join-Path $ws 'geometry\src\lib.rt'
$crlfPath = Join-Path $ws 'app\src\crlf.rt'
$uniPath = Join-Path $ws 'app\src\uni.rt'
$badPath = Join-Path $ws 'app\src\bad.rt'
$crlfBadPath = Join-Path $ws 'app\src\crlfbad.rt'
$crlfText = "fn alpha() -> u32 { 1 }`r`nfn beta() -> u32 { alpha() }`r`n"
$uniText = "/* $eacute$clef */ fn gamma() -> u32 { 1 } fn eps() -> u32 { gamma() }`nfn zeta() -> u32 { gamma() }`n"
$badText = "fn fine() -> u32 { 1 }`nfn broken( -> u32 { 2 }`n"
$crlfBadText = "fn fine() -> u32 { 1 }`r`nfn broken( -> u32 { 2 }`r`n"
WriteText $crlfPath $crlfText
WriteText $uniPath $uniText
WriteText $badPath $badText
WriteText $crlfBadPath $crlfBadText
WriteText $mainPath ((ReadText $mainPath) + "mod crlf;`nmod uni;`n")
$mainText = ReadText $mainPath
$libText = ReadText $libPath

try {
    StartServer $exePath
    $init = Request 'initialize' ([ordered]@{
            processId = $PID; rootUri = (EditorUri $ws)
            workspaceFolders = @([ordered]@{ uri = (EditorUri $ws); name = 'sample' })
            capabilities = [ordered]@{}
        })
    Check 'initialize returns capabilities' ($null -ne $init.capabilities.definitionProvider -or $null -ne $init.capabilities.textDocumentSync) (Show $init)
    Notify 'initialized' ([ordered]@{})
    $mainUri = PlainUri $mainPath
    OpenDoc $mainUri $mainText
    # wait for the index
    $deadline = (Get-Date).AddSeconds(90); $syms = @()
    while ((Get-Date) -lt $deadline) {
        $syms = @(Request 'workspace/symbol' ([ordered]@{ query = 'Rect' }))
        if ($syms.Count -gt 0 -and $null -ne $syms[0]) { break }
        Start-Sleep -Milliseconds 500
    }
    Check 'workspace/symbol finds Rect' (@($syms | ? { $_.name -eq 'Rect' }).Count -ge 1) (Show $syms)
    $rectSym = @($syms | ? { $_.name -eq 'Rect' })[0]
    Check 'workspace/symbol Rect is in geometry/src/shapes.rt' ($null -ne $rectSym -and (SamePath (UriToPath $rectSym.location.uri) (Join-Path $ws 'geometry\src\shapes.rt'))) (Show $rectSym)

    $callPos = Pos $mainText 'clamp(value' 0 2
    $def = Locs (Request 'textDocument/definition' (At $mainUri $callPos))
    $declPos = Pos $libText 'pub fn clamp' 0 7
    Check 'definition: cross-crate, lands in geometry/src/lib.rt' ($def.Count -ge 1 -and (SamePath (UriToPath $def[0].uri) $libPath)) (Show $def)
    Check 'definition: at the line and column of the name' ($def.Count -ge 1 -and $def[0].range.start.line -eq $declPos.line -and $def[0].range.start.character -eq $declPos.character) (Show $def)

    $refs = Locs (Request 'textDocument/references' ([ordered]@{ textDocument = (Doc $mainUri); position = $callPos; context = [ordered]@{ includeDeclaration = $true } }))
    Check 'references: 3 for clamp' ($refs.Count -eq 3) (Show $refs)

    $hover = Request 'textDocument/hover' (At $mainUri $callPos)
    $hv = if ($null -eq $hover) { '' } else { Show $hover.contents }
    Check 'hover contains requires' ($hv -match 'requires') $hv

    $libUri = PlainUri $libPath
    OpenDoc $libUri $libText
    $prep = @(Request 'textDocument/prepareCallHierarchy' (At $libUri $declPos))
    Check 'call hierarchy: prepare finds clamp' ($prep.Count -ge 1 -and $null -ne $prep[0] -and $prep[0].name -eq 'clamp') (Show $prep)
    if ($prep.Count -ge 1 -and $null -ne $prep[0]) {
        $inc = @(Request 'callHierarchy/incomingCalls' ([ordered]@{ item = $prep[0] }))
        Check 'call hierarchy: incoming call from report' (@($inc | ? { $null -ne $_ -and $_.from.name -eq 'report' }).Count -eq 1) (Show $inc)
    }

    $badUri = PlainUri $badPath
    OpenDoc $badUri $badText
    $d = DiagnosticsFor $badUri
    $bp = Pos $badText 'fn broken(' 0 0
    Check 'diagnostics: syntax error on the broken line' ($d.Count -ge 1 -and $d[0].severity -eq 1 -and $d[0].range.start.line -eq $bp.line -and $d[0].range.start.character -ge 9 -and $d[0].range.start.character -le 13) (Show $d)

    $crlfBadUri = PlainUri $crlfBadPath
    OpenDoc $crlfBadUri $crlfBadText
    $d = DiagnosticsFor $crlfBadUri
    Check 'diagnostics: CRLF file, same range as the LF file' ($d.Count -ge 1 -and $d[0].range.start.line -eq 1 -and $d[0].range.start.character -ge 9 -and $d[0].range.start.character -le 13) (Show $d)

    $crlfUri = PlainUri $crlfPath
    OpenDoc $crlfUri $crlfText
    $d = DiagnosticsFor $crlfUri
    Check 'diagnostics: clean CRLF file has none' ($d.Count -eq 0) (Show $d)
    $cp = Pos $crlfText 'alpha() }' 0 1
    $def = Locs (Request 'textDocument/definition' (At $crlfUri $cp))
    Check 'definition in a CRLF file (line 1 -> line 0, column 3)' ($def.Count -ge 1 -and (SamePath (UriToPath $def[0].uri) $crlfPath) -and $def[0].range.start.line -eq 0 -and $def[0].range.start.character -eq 3) (Show $def)

    $uniUri = PlainUri $uniPath
    OpenDoc $uniUri $uniText
    $gamma = Pos $uniText 'gamma()' 0 0
    $gammaUse = Pos $uniText 'gamma() }' 0 1
    $def = Locs (Request 'textDocument/definition' (At $uniUri $gammaUse))
    Check 'non-ASCII: definition column counts UTF-16 units' ($def.Count -ge 1 -and $def[0].range.start.line -eq 0 -and $def[0].range.start.character -eq ($gamma.character) -and $def[0].range.end.character -eq ($gamma.character + 5)) ("expected col $($gamma.character): " + (Show $def))
    $refs = Locs (Request 'textDocument/references' ([ordered]@{ textDocument = (Doc $uniUri); position = $gammaUse; context = [ordered]@{ includeDeclaration = $true } }))
    $cols = @($refs | % { "$($_.range.start.line):$($_.range.start.character)" })
    $expect = @("0:$($gamma.character)", "0:$((Pos $uniText 'gamma() }' 0 0).character)", "1:$((Pos $uniText 'gamma() }' 1 0).character)")
    Check 'non-ASCII: references after an astral character' ($refs.Count -eq 3 -and @($expect | ? { $cols -contains $_ }).Count -eq 3) ("got $($cols -join ',') expected $($expect -join ',')")

    $code = StopServer
    Check 'server exits 0 after shutdown and exit' ($code -eq 0) "exit code $code"
    $errText = $script:errTask.Result
    Check 'server wrote nothing unexpected to stderr' ($errText.Trim().Length -eq 0) $errText
}
catch {
    Check 'language server session' $false ($_ | Out-String)
    try { if (-not $script:proc.HasExited) { $script:proc.Kill() } } catch { }
}
Remove-Item -Recurse -Force $ws -ErrorAction SilentlyContinue

# ---- 2. the command line ---------------------------------------------------
function RunCli([string]$cwd, [string[]]$cliArgs) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $exePath; $psi.WorkingDirectory = $cwd
    foreach ($a in $cliArgs) { $psi.ArgumentList.Add($a) }
    $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true; $psi.UseShellExecute = $false
    $psi.StandardOutputEncoding = $utf8; $psi.StandardErrorEncoding = $utf8
    $p = [System.Diagnostics.Process]::Start($psi)
    $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit(120000)) { $p.Kill(); return @{ code = -999; out = ''; err = 'timeout' } }
    @{ code = $p.ExitCode; out = $o.Result; err = $e.Result }
}
function Snapshot([string]$root) {
    $h = [ordered]@{}
    Get-ChildItem -Recurse -File $root -Filter *.rt | % { $h[$_.FullName] = (Get-FileHash $_.FullName -Algorithm SHA256).Hash }
    $h
}
function SameSnapshot($a, $b) { (Show $a) -eq (Show $b) }

$cw = NewWorkspace 'cli'
$clampLib = 'geometry\src\lib.rt:4:8'
$r = RunCli $cw @('check', 'app\src\main.rt', 'geometry\src\lib.rt', 'geometry\src\shapes.rt')
Check 'check: sample is clean (exit 0, no output)' ($r.code -eq 0 -and $r.out.Trim() -eq '') "$($r.code) $($r.out) $($r.err)"
WriteText (Join-Path $cw 'app\src\bad.rt') $badText
$r = RunCli $cw @('check', 'app\src\bad.rt')
Check 'check: broken file exits 1 with path:line:col' ($r.code -eq 1 -and $r.out -match '(?m)^app/src/bad\.rt:2:(\d+): error: ') "$($r.code) $($r.out) $($r.err)"
$m = [regex]::Match($r.out, '(?m)^app/src/bad\.rt:2:(\d+): error: ')
Check 'check: column is in the broken declaration' ($m.Success -and [int]$m.Groups[1].Value -ge 10 -and [int]$m.Groups[1].Value -le 14) $r.out
WriteText (Join-Path $cw 'app\src\badcrlf.rt') $crlfBadText
$r = RunCli $cw @('check', 'app\src\badcrlf.rt')
Check 'check: CRLF file reports the same line' ($r.code -eq 1 -and $r.out -match '(?m)^app/src/badcrlf\.rt:2:(\d+): error: ') "$($r.code) $($r.out)"
WriteText (Join-Path $cw 'app\src\uni.rt') "/* $eacute$clef */ fn broken( -> u32 { 2 }`n"
$r = RunCli $cw @('check', 'app\src\uni.rt')
$m = [regex]::Match($r.out, '(?m)^app/src/uni\.rt:1:(\d+): error: ')
$expectCol = ("/* $eacute$clef */ fn broken(").Length + 1
Check 'check: columns count UTF-16 units after non-ASCII text' ($r.code -eq 1 -and $m.Success -and [Math]::Abs([int]$m.Groups[1].Value - $expectCol) -le 3) "expected about $expectCol, got $($r.out)"
Remove-Item (Join-Path $cw 'app\src\bad.rt'), (Join-Path $cw 'app\src\badcrlf.rt'), (Join-Path $cw 'app\src\uni.rt')

$lower = $cw.Substring(0, 1).ToLowerInvariant() + $cw.Substring(1)
$upper = $cw.Substring(0, 1).ToUpperInvariant() + $cw.Substring(1)
$before = Snapshot $cw
$r = RunCli $cw @('rename', $clampLib, 'limit')
Check 'rename dry run: exit 0, 3 edits' ($r.code -eq 0 -and $r.out -match '3 edits in 2 files \(dry run' -and ([regex]::Matches($r.out, ' clamp -> limit')).Count -eq 3) "$($r.code) $($r.out) $($r.err)"
Check 'rename dry run: lists paths with forward slashes' ($r.out -match 'geometry/src/lib\.rt:4:8-5 clamp -> limit' -and $r.out -match 'app/src/main\.rt:\d+:\d+-5 clamp -> limit') $r.out
Check 'rename dry run: nothing written' (SameSnapshot $before (Snapshot $cw))
$variants = @(
    @('absolute path, lowercase drive', ((Join-Path $lower 'geometry\src\lib.rt') + ':4:8')),
    @('absolute path, uppercase drive', ((Join-Path $upper 'geometry\src\lib.rt') + ':4:8')),
    @('relative path with .\', '.\geometry\src\lib.rt:4:8'),
    @('forward slashes', 'geometry/src/lib.rt:4:8')
)
foreach ($variant in $variants) {
    $r = RunCli $cw @('rename', $variant[1], 'limit')
    Check "rename dry run: $($variant[0])" ($r.code -eq 0 -and $r.out -match '3 edits in 2 files \(dry run') "$($r.code) $($r.out) $($r.err)"
}
$r = RunCli $cw @('rename', '--root', $lower, $clampLib, 'limit')
Check 'rename dry run: --root with a lowercase drive' ($r.code -eq 0 -and $r.out -match '3 edits in 2 files \(dry run') "$($r.code) $($r.out) $($r.err)"
$r = RunCli $cw @('rename', '--json', $clampLib, 'limit')
$j = try { $r.out | ConvertFrom-Json } catch { $null }
Check 'rename --json: planned, 3 edits' ($r.code -eq 0 -and $null -ne $j -and $j.status -eq 'planned' -and $j.edit_count -eq 3) $r.out
Check 'rename dry runs: still nothing written' (SameSnapshot $before (Snapshot $cw))

$mainCw = Join-Path $cw 'app\src\main.rt'
$mainCrlf = (ReadText $mainCw).Replace("`r`n", "`n").Replace("`n", "`r`n")
WriteText $mainCw $mainCrlf
$r = RunCli $cw @('rename', '--apply', ($upper.Substring(0, 0) + 'geometry\src\lib.rt:4:8'), 'limit')
Check 'rename --apply: exit 0, applied 3 edits' ($r.code -eq 0 -and $r.out -match 'applied: 3 edits in 2 files') "$($r.code) $($r.out) $($r.err)"
$newMain = ReadText $mainCw
$newLib = ReadText (Join-Path $cw 'geometry\src\lib.rt')
Check 'rename --apply: files changed' ($newLib -match 'pub fn limit\(' -and $newMain -match 'limit\(value' -and $newMain -notmatch 'clamp') ''
Check 'rename --apply: CRLF preserved in the CRLF file' ($newMain.Contains("`r`n") -and -not [regex]::IsMatch($newMain, "(?<!`r)`n")) 'a bare LF appeared'
Check 'rename --apply: no temporary file left' (@(Get-ChildItem -Recurse -File $cw | ? { $_.Name -like '*rattle-rename*' }).Count -eq 0) ''
$r = RunCli $cw @('check', 'app\src\main.rt', 'geometry\src\lib.rt', 'geometry\src\shapes.rt')
Check 'check after apply: clean' ($r.code -eq 0 -and $r.out.Trim() -eq '') "$($r.code) $($r.out)"
$r = RunCli $cw @('rename', 'geometry\src\lib.rt:4:8', 'limit2')
Check 'rename after apply: plans the new name (3 edits)' ($r.code -eq 0 -and $r.out -match '3 edits in 2 files') "$($r.code) $($r.out)"

$cw2 = NewWorkspace 'refuse'
$before2 = Snapshot $cw2
$mainPos = Pos (ReadText (Join-Path $cw2 'app\src\main.rt')) 'main()' 0 0
$r = RunCli $cw2 @('rename', '--apply', ("app\src\main.rt:$($mainPos.line + 1):$($mainPos.character + 1)"), 'start')
Check 'rename refusal: exit 2 with the sentence' ($r.code -eq 2 -and $r.out.StartsWith('Rename refused:')) "$($r.code) $($r.out) $($r.err)"
Check 'rename refusal: nothing written' (SameSnapshot $before2 (Snapshot $cw2))
Remove-Item -Recurse -Force $cw, $cw2 -ErrorAction SilentlyContinue

Write-Output "[$Label] $script:passed passed, $script:failed failed ($exePath)"
if ($script:failed -ne 0) { exit 1 }
