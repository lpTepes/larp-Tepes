<#
.SYNOPSIS
  Resume uma rodada do auto-profile.ps1: fps e ms/frame medios na janela medida.

.USAGE
  .\bench-summary.ps1 [-Log logs\auto-<data>-play.log] [-Label nome]
  Sem -Log usa logs\play.log. A janela e do 40 s apos "the world is reached" ate +75 s (a mesma
  que o auto-profile mede), em linhas de 5 s: tira media, pior linha e draws por frame.
  Anexa uma linha em logs\bench.csv: data;rotulo;fps medio;ms medio;pior ms;draws.
#>
param([string]$Log = (Join-Path (Split-Path -Parent $PSScriptRoot) 'logs\play.log'), [string]$Label = '', [int]$From = 40, [int]$To = 75)
$ErrorActionPreference = 'Stop'
$ansi = '\x1b\[[0-9;]*m'
$lines = Get-Content -LiteralPath $Log | ForEach-Object { $_ -replace $ansi, '' }
$world = $lines | Select-String 'input script: the world is reached' | Select-Object -First 1
if (-not $world) { throw "sem 'world is reached' em $Log" }
$t0 = [datetime]::Parse($world.Line.Substring(0, 26), [Globalization.CultureInfo]::InvariantCulture, 'AssumeUniversal,AdjustToUniversal')
$rows = foreach ($l in $lines) {
    if ($l -notmatch '^(\S+)\s+INFO larp_gpu::host: ([\d.]+) fps, ([\d.]+) ms/frame') { continue }
    $stamp, $fpsV, $msV = $Matches[1], [double]$Matches[2], [double]$Matches[3]
    $t = [datetime]::Parse($stamp.Substring(0, 26), [Globalization.CultureInfo]::InvariantCulture, 'AssumeUniversal,AdjustToUniversal')
    $s = ($t - $t0).TotalSeconds
    if ($s -lt $From -or $s -gt $To) { continue }
    $d = if ($l -match '([\d.]+) draws/frame') { [double]$Matches[1] } else { 0 }
    [pscustomobject]@{ Fps = $fpsV; Ms = $msV; Draws = $d }
}
$rows = @($rows)
if ($rows.Count -eq 0) { throw 'nenhuma linha de frame na janela' }
$avgMs = ($rows | Measure-Object Ms -Average).Average
$worst = ($rows | Measure-Object Ms -Maximum).Maximum
$draws = ($rows | Measure-Object Draws -Average).Average
$fps = 1000 / $avgMs
$out = '{0:N1} fps, {1:N2} ms/frame, pior linha {2:N1} ms, {3:N0} draws/frame, {4} linhas' -f $fps, $avgMs, $worst, $draws, $rows.Count
Write-Host "[bench] $Label $out"
$csv = Join-Path (Split-Path -Parent $PSScriptRoot) 'logs\bench.csv'
('{0};{1};{2:N1};{3:N2};{4:N1};{5:N0}' -f (Get-Date -Format 'yyyy-MM-dd HH:mm'), $Label, $fps, $avgMs, $worst, $draws) | Add-Content -LiteralPath $csv
