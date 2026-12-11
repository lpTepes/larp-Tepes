<#
.SYNOPSIS
  Varre testes A/B do auto-profile.ps1 em sequencia (cada um ~3,5 min), so medindo fps.

.USAGE
  .\sweep.ps1 -Tests 'rotulo|LARP_A=1;LARP_B=2', 'outro|LARP_C=3' [-Repeat 1]
  Um teste 'base|' (sem switches) mede a referencia. Resultado em logs\bench.csv e na saida.
  A mesma rodada pode variar ~1 fps; so conte como ganho o que passar disso e se repetir.
#>
param([Parameter(Mandatory)][string]$List, [int]$Repeat = 1)   # $List: arquivo, um 'rotulo|LARP_A=1;LARP_B=2' por linha
$here = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
foreach ($t in (Get-Content -LiteralPath $List | Where-Object { $_.Trim() -and $_ -notmatch '^\s*#' })) {
    $label, $set = $t -split '\|', 2
    for ($r = 1; $r -le $Repeat; $r++) {
        Write-Host "=== $label ($r/$Repeat) $set" -ForegroundColor Cyan
        $a = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Join-Path $here 'tools\auto-profile.ps1'), '-NoStack', '-SettleSeconds', '20', '-Label', $label)
        if ($set) { $a += @('-Set', $set) }
        & powershell.exe @a 2>&1 | Select-Object -Last 2 | ForEach-Object { Write-Host "$_" }
        $newest = Get-ChildItem (Join-Path $here 'logs') -Filter 'auto-*-play.log' | Sort-Object LastWriteTime -Descending | Select-Object -First 1
        Add-Content -LiteralPath (Join-Path $here 'logs\sweep-runs.txt') -Value ('{0}={1}' -f $label, $newest.FullName)
        Start-Sleep -Seconds 5
    }
}


