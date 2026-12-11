<#
.SYNOPSIS
  Rodada de medicao sem ninguem jogando: abre o jogo, passa os menus com um controle simulado,
  espera o gameplay, mede a CPU (diag-cpu.ps1 e diag-stack.ps1) e fecha o jogo.

.USAGE
  powershell -NoProfile -ExecutionPolicy Bypass -File .\auto-profile.ps1 [-SettleSeconds 40] [-StackSeconds 20]

  - Copia os saves (data_dir do options.ini) para saves-backup\<data-hora> antes de abrir.
  - O controle simulado (logs\auto-input.txt) aperta A a cada 3 s ate o mundo carregar
    (um frame com 3000 draws ou mais); depois anda para frente e gira a camera devagar,
    para a medicao ser em movimento.
  - Resultado: logs\stack-latest.txt (onde cada thread gasta CPU), logs\cpu-diag-latest.txt e
    logs\play.log; copias com data em logs\auto-<data-hora>-*.
  - Desiste e fecha o jogo se o mundo nao carregar em -WorldTimeout segundos.
#>
param(
    [int]$SettleSeconds = 40,
    [int]$StackSeconds = 20,
    [int]$WorldTimeout = 360,
    [switch]$SeriesS,
    [string]$Set = '',        # 'LARP_A=1;LARP_B=2': switches deste teste (por cima do launch.ps1)
    [string]$Label = 'run',   # nome da linha em logs\bench.csv
    [switch]$NoStack          # so mede fps (sem amostrar pilhas): mais rapido
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$logs = Join-Path $here 'logs'
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
function Write-Step($m) { Write-Host "[auto] $(Get-Date -Format HH:mm:ss) $m" -ForegroundColor Cyan }

if (Get-Process -Name bandaid -ErrorAction SilentlyContinue) { throw 'bandaid.exe ja esta rodando: feche o jogo antes.' }

# 1. Backup dos saves.
$dataDir = $null
foreach ($line in Get-Content (Join-Path $here 'options.ini')) {
    if ($line -match '^\s*data_dir\s*=\s*(.+?)\s*$') { $dataDir = $Matches[1].Trim('"') }
}
if (-not $dataDir -or $dataDir -eq 'default') { $dataDir = Join-Path $env:LOCALAPPDATA 'larp\data' }
$lastBackup = Get-ChildItem (Join-Path $here 'saves-backup') -Directory -ErrorAction SilentlyContinue | Sort-Object Name | Select-Object -Last 1
if ((Test-Path -LiteralPath $dataDir) -and (-not $lastBackup -or $lastBackup.LastWriteTime -lt (Get-Date).AddHours(-6))) {
    $backup = Join-Path $here "saves-backup\$stamp"
    New-Item -ItemType Directory -Force $backup | Out-Null
    Copy-Item -Recurse -LiteralPath $dataDir -Destination $backup
    Write-Step "saves copiados para $backup"
}

# 2. O controle simulado.
# A tela "SELETOR DE CONTA (Y) / PLAYER (A)" nao aceita o A do controle simulado, mas aceita o Enter
# do teclado (rodada de 2026-12-09): Enter (vk 0D) e A alternados a cada 3 s.
$steps = @('# auto-profile.ps1: Enter e A a cada 3 s ate o mundo; depois anda e gira a camera.')
for ($s = 12; $s -le $WorldTimeout; $s += 3) { $steps += "${s}s key 0D 300"; $steps += "${s}s press A 150" }
$steps += '+3s stick r 0.35 0'
$inputFile = Join-Path $logs 'auto-input.txt'
New-Item -ItemType Directory -Force $logs | Out-Null
Set-Content -LiteralPath $inputFile -Value $steps -Encoding ASCII

# 3. Abre o jogo (o launch.ps1 tambem inicia o diag-cpu.ps1 -Auto).
$launch = Join-Path $here 'scripts\launch.ps1'
$launchArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$launch`"", '-InputScript', "`"$inputFile`"")
if ($SeriesS) { $launchArgs += '-SeriesS' }
if ($Set) { $launchArgs += @('-Overrides', "`"$Set`"") }
$launcher = Start-Process powershell.exe -ArgumentList $launchArgs -PassThru -WindowStyle Minimized
Write-Step "jogo iniciando (launcher PID $($launcher.Id))"

$game = $null
$deadline = (Get-Date).AddSeconds(90)
while (-not $game -and (Get-Date) -lt $deadline) {
    Start-Sleep -Seconds 1
    $game = Get-Process -Name bandaid -ErrorAction SilentlyContinue | Where-Object { $_.StartTime -gt $launcher.StartTime } | Select-Object -First 1
}
if (-not $game) { throw 'bandaid.exe nao abriu em 90 s (veja logs\play.log).' }
Write-Step "bandaid.exe PID $($game.Id); esperando o mundo carregar..."

# 4. Espera o mundo.
$playLog = Join-Path $logs 'play.log'
$worldAt = $null
$deadline = (Get-Date).AddSeconds($WorldTimeout + 30)
$result = 'ok'
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class AutoFocus { [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h); [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow(); }
"@
while (-not $worldAt) {
    Start-Sleep -Seconds 3
    # O Enter so chega ao jogo com a janela dele em foco.
    $game.Refresh()
    if ($game.HasExited) { $result = "o jogo fechou sozinho (codigo $($game.ExitCode))"; break }
    if ($game.MainWindowHandle -ne [IntPtr]::Zero -and [AutoFocus]::GetForegroundWindow() -ne $game.MainWindowHandle) {
        [void][AutoFocus]::SetForegroundWindow($game.MainWindowHandle)
    }
    if ((Get-Date) -gt $deadline) { $result = "o mundo nao carregou em $WorldTimeout s"; break }
    # Durante a execucao o log do jogo vai para play.log.err (o launch.ps1 junta no play.log no fim).
    $hit = Select-String -LiteralPath $playLog, "$playLog.err" -Pattern 'input script: the world is reached' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($hit) { $worldAt = Get-Date; Write-Step ($hit.Line -replace '\x1b\[[0-9;]*m', '' -replace '^\S+\s+', '') }
}

# 5. Mede.
if ($worldAt) {
    Write-Step "mundo carregado; esperando $SettleSeconds s para estabilizar (monitorando GPU/VRAM/temp/watts)"
    $smiPath = Join-Path $logs 'gpu-util.txt'
    $smi = Start-Process nvidia-smi -ArgumentList '--query-gpu=utilization.gpu,clocks.sm,power.draw,memory.used,temperature.gpu','--format=csv,noheader,nounits','-l','1' -PassThru -WindowStyle Hidden -RedirectStandardOutput $smiPath
    Start-Sleep -Seconds $SettleSeconds
    if ($NoStack) {
        Write-Step 'medindo fps (sem amostrar pilhas)'
        Start-Sleep -Seconds 24
    } else {
        Write-Step "amostrando pilhas por $StackSeconds s"
        & (Join-Path $here 'tools\diag-stack.ps1') -Seconds $StackSeconds -Threads 16
        # O diag-cpu.ps1 -Auto coleta sozinho; da tempo dele terminar.
        Start-Sleep -Seconds 10
    }
    if ($smi -and -not $smi.HasExited) { Stop-Process -Id $smi.Id -Force }
    $gpuRows = @(Get-Content $smiPath -ErrorAction SilentlyContinue | Where-Object { $_ -match '^\s*\d+' })
    if ($gpuRows.Count) {
        $gUtil = @(); $gClk = @(); $gPwr = @(); $gVram = @(); $gTemp = @()
        foreach ($r in $gpuRows) {
            $cols = $r -split ','
            if ($cols.Count -ge 5) {
                $gUtil += [double]$cols[0].Trim()
                $gClk  += [double]$cols[1].Trim()
                $gPwr  += [double]$cols[2].Trim()
                $gVram += [double]$cols[3].Trim()
                $gTemp += [double]$cols[4].Trim()
            }
        }
        if ($gUtil.Count) {
            Write-Step ('GPU ({0}s): uso media {1:N0}% (max {2:N0}%) | clock media {3:N0} MHz | power media {4:N0} W (max {5:N0} W) | VRAM max {6:N0} MB | temp max {7:N0} C' -f
                $gUtil.Count,
                ($gUtil | Measure-Object -Average).Average, ($gUtil | Measure-Object -Maximum).Maximum,
                ($gClk  | Measure-Object -Average).Average,
                ($gPwr  | Measure-Object -Average).Average, ($gPwr  | Measure-Object -Maximum).Maximum,
                ($gVram | Measure-Object -Maximum).Maximum,
                ($gTemp | Measure-Object -Maximum).Maximum)
        }
    }
}

# 6. Fecha o jogo que este script abriu.
if (-not $game.HasExited) {
    Write-Step 'fechando o jogo'
    Stop-Process -Id $game.Id -Force
    $game.WaitForExit(30000) | Out-Null
}
$launcher.WaitForExit(30000) | Out-Null

foreach ($f in 'play.log', 'stack-latest.txt', 'cpu-diag-latest.txt', 'gpu-util.txt') {
    $p = Join-Path $logs $f
    if (Test-Path -LiteralPath $p) { Copy-Item -LiteralPath $p (Join-Path $logs "auto-$stamp-$f") -Force }
}
Write-Step "fim: $result. Arquivos em logs\auto-$stamp-*"
if ($result -eq 'ok') {
    $win = if ($NoStack) { @{ From = $SettleSeconds; To = $SettleSeconds + 26 } } else { @{ From = $SettleSeconds; To = $SettleSeconds + $StackSeconds + 12 } }
    & (Join-Path $here 'tools\bench-summary.ps1') @win -Log (Join-Path $logs "auto-$stamp-play.log") -Label $(if ($Set) { "$Label [$Set]" } else { $Label })
}
if ($result -ne 'ok') { exit 1 }




