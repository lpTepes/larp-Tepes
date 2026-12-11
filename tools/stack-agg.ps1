<#
.SYNOPSIS
  Soma o relatorio de pilha (diag-stack.ps1) por tipo de thread: onde cada tipo gasta CPU de verdade
  (so amostras rodando, sem as esperas), em % do CPU de todos os threads amostrados.

.USAGE
  .\stack-agg.ps1 [-File logs\stack-latest.txt] [-Top 25]
#>
param([string]$File = (Join-Path (Split-Path -Parent $PSScriptRoot) 'logs\stack-latest.txt'), [int]$Top = 25)
$t = Get-Content -LiteralPath $File
$threads = @(); $cur = $null; $mode = ''
foreach ($l in $t) {
    if ($l -match "^Thread (\d+) '([^']*)' inicio=(\S+) \| amostras=(\d+)") {
        $kind = if ($Matches[2] -like 'larp-xlate*') { 'xlate' } elseif ($Matches[2] -like 'larp*' -or $Matches[2] -like 'D3D*') { 'camada/driver: ' + $Matches[2] } elseif ($Matches[3] -like 'TITULO*') { 'titulo' } else { 'outro: ' + $Matches[2] }
        $cur = [pscustomobject]@{ Kind = $kind; N = [int]$Matches[4]; Wait = 0; Mod = @{}; Fn = @{} }
        $threads += $cur; $mode = ''
    } elseif (-not $cur) { continue }
    elseif ($l -match 'ESPERANDO: [\d,]+% das amostras \((\d+)\)') { $cur.Wait = [int]$Matches[1]; $mode = '' }
    elseif ($l -match '^  por modulo') { $mode = 'm' }
    elseif ($l -match '^  por funcao') { $mode = 'f' }
    elseif ($l -match '^  \S') { $mode = '' }
    elseif ($mode -and $l -match '^\s+([\d,]+)%\s+(.+)$') {
        $n = [math]::Round([double]($Matches[1] -replace ',', '.') * $cur.N / 100)
        $k = $Matches[2].Trim()
        if ($mode -eq 'm') { $cur.Mod[$k] = $n } else { $cur.Fn[$k] = $n }
    }
}
$running = ($threads | ForEach-Object { $_.N - $_.Wait } | Measure-Object -Sum).Sum
"threads: $($threads.Count); amostras rodando: $running de $(($threads | Measure-Object N -Sum).Sum)"
foreach ($g in ($threads | Group-Object Kind | Sort-Object { -(($_.Group | ForEach-Object { $_.N - $_.Wait } | Measure-Object -Sum).Sum) })) {
    $run = ($g.Group | ForEach-Object { $_.N - $_.Wait } | Measure-Object -Sum).Sum
    "`n== $($g.Name): $($g.Count) thread(s), {0:N1}% de todo o CPU amostrado" -f (100 * $run / $running)
    $mods = @{}; $fns = @{}
    foreach ($th in $g.Group) {
        foreach ($k in $th.Mod.Keys) { if ($k -notmatch '^ntdll') { $mods[$k] += $th.Mod[$k] } }
        foreach ($k in $th.Fn.Keys) { if ($k -notmatch 'Wait|Delay|^TITULO') { $fns[$k] += $th.Fn[$k] } }
    }
    "   modulos (sem ntdll):"
    $mods.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 5 | ForEach-Object { '     {0,5:N1}%  {1}' -f (100 * $_.Value / $running), $_.Key }
    "   funcoes (sem esperas e sem blocos do titulo):"
    $fns.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First $Top | ForEach-Object { '     {0,5:N2}%  {1}' -f (100 * $_.Value / $running), $_.Key.Substring(0, [math]::Min(110, $_.Key.Length)) }
}
