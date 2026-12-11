<#
.SYNOPSIS
  Compara rodadas do auto-profile descontando o efeito da cena (quantos draws cada rodada pegou).

.USAGE
  .\bench-fit.ps1 -Runs 'rotulo=logs\auto-...-play.log','outro=logs\...' [-From 20] [-To 46]
  Ajusta ms/frame = a + b * draws/frame com todas as linhas de 5 s juntas e mostra, por rodada,
  a media de ms/frame, de draws e o RESIDUO (ms a mais ou a menos do que os draws explicam).
  Um residuo negativo e uma rodada mais rapida do que a cena justificaria: o que conta como ganho.
#>
param([Parameter(Mandatory)][string[]]$Runs, [int]$From = 20, [int]$To = 46)
$ansi = '\x1b\[[0-9;]*m'
$pts = foreach ($r in $Runs) {
    $label, $path = $r -split '=', 2
    $lines = Get-Content -LiteralPath $path | ForEach-Object { $_ -replace $ansi, '' }
    $w = $lines | Select-String 'input script: the world is reached' | Select-Object -First 1
    $t0 = [datetime]::Parse($w.Line.Substring(0, 26), [Globalization.CultureInfo]::InvariantCulture, 'AssumeUniversal,AdjustToUniversal')
    foreach ($l in $lines) {
        if ($l -notmatch '^(\S+)\s+INFO larp_gpu::host: ([\d.]+) fps, ([\d.]+) ms/frame') { continue }
        $stamp, $ms = $Matches[1], [double]$Matches[3]
        $s = ([datetime]::Parse($stamp.Substring(0, 26), [Globalization.CultureInfo]::InvariantCulture, 'AssumeUniversal,AdjustToUniversal') - $t0).TotalSeconds
        if ($s -lt $From -or $s -gt $To) { continue }
        if ($l -notmatch '([\d.]+) draws/frame') { continue }
        [pscustomobject]@{ Run = $label; Ms = $ms; Draws = [double]$Matches[1] }
    }
}
$n = $pts.Count
$mx = ($pts | Measure-Object Draws -Average).Average; $my = ($pts | Measure-Object Ms -Average).Average
$sxy = 0.0; $sxx = 0.0
foreach ($p in $pts) { $sxy += ($p.Draws - $mx) * ($p.Ms - $my); $sxx += ($p.Draws - $mx) * ($p.Draws - $mx) }
$b = $sxy / $sxx; $a = $my - $b * $mx
Write-Host ('ajuste: ms = {0:N2} + {1:N3} ms por 1000 draws  ({2} linhas)' -f $a, ($b * 1000), $n)
$pts | Group-Object Run | ForEach-Object {
    $d = ($_.Group | Measure-Object Draws -Average).Average; $m = ($_.Group | Measure-Object Ms -Average).Average
    [pscustomobject]@{ Run = $_.Name; Draws = [int]$d; Ms = [math]::Round($m, 2); Residuo = [math]::Round($m - ($a + $b * $d), 2) }
} | Format-Table -AutoSize
