<#
.SYNOPSIS
  Diagnostico automatico de CPU por thread (com nome real via GetThreadDescription),
  por nucleo logico (0-15, independente do idioma do Windows) e por paginacao/RAM
  para o LarpCity (Ryzen 7 5700X3D).

.USAGE
  - Automatico (iniciado pelo user.ps1 ao clicar em series-x.cmd):
      powershell -NoProfile -ExecutionPolicy Bypass -File .\diag-cpu.ps1 -Auto
    Aguarda o bandaid.exe abrir e entrar em gameplay real (draws/frame >= 1500 no play.log),
    espera 5s estabilizar e coleta 20s automaticamente em logs\cpu-diag-latest.txt.
  - Manual:
      .\run-diag-cpu.cmd
#>
param(
    [int]$Seconds = 20,
    [switch]$Auto,
    [string]$OutName = 'cpu-diag-latest.txt',
    [string]$LogBase = 'play.log'
)

$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$logsDir = Join-Path $here 'logs'
New-Item -ItemType Directory -Force $logsDir | Out-Null
$outFile = Join-Path $logsDir $OutName
$playLog = Join-Path $logsDir $LogBase
$playErr = Join-Path $logsDir "$LogBase.err"

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class ThreadNameHelper {
    const uint THREAD_QUERY_LIMITED_INFORMATION = 0x0800;

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenThread(uint dwDesiredAccess, bool bInheritHandle, uint dwThreadId);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CloseHandle(IntPtr hObject);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern int GetThreadDescription(IntPtr hThread, out IntPtr ppszThreadDescription);

    [DllImport("kernel32.dll")]
    static extern IntPtr LocalFree(IntPtr hMem);

    public static string GetName(int tid) {
        IntPtr h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, (uint)tid);
        if (h == IntPtr.Zero) return "";
        try {
            IntPtr ptr;
            int hr = GetThreadDescription(h, out ptr);
            if (hr >= 0 && ptr != IntPtr.Zero) {
                try {
                    return Marshal.PtrToStringUni(ptr) ?? "";
                } finally {
                    LocalFree(ptr);
                }
            }
            return "";
        } finally {
            CloseHandle(h);
        }
    }
}

// Mapa de memoria do processo: cada alocacao (AllocationBase) com o quanto esta
// reservado, comprometido (commit) e residente na RAM (working set).
public static class MemMap {
    [StructLayout(LayoutKind.Sequential)]
    struct MBI {
        public IntPtr BaseAddress; public IntPtr AllocationBase; public uint AllocationProtect;
        public ushort PartitionId; public IntPtr RegionSize; public uint State; public uint Protect; public uint Type;
    }
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr OpenProcess(uint a, bool i, int pid);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr VirtualQueryEx(IntPtr p, IntPtr a, out MBI m, IntPtr len);
    [DllImport("psapi.dll", SetLastError = true)] static extern bool QueryWorkingSet(IntPtr p, IntPtr buf, int cb);

    class Alloc { public ulong Base, End, Reserved, Commit, Resident; public uint Type, Protect; public int Regions; }

    static string Mb(ulong b) { return (b / 1048576.0).ToString("N0").PadLeft(7); }
    static string Kind(uint t) { return t == 0x20000 ? "private" : t == 0x40000 ? "mapped " : t == 0x1000000 ? "image  " : "?      "; }
    static string Prot(uint p) {
        uint b = p & 0xFF; string s;
        switch (b) { case 0x01: s = "NA"; break; case 0x02: s = "R"; break; case 0x04: s = "RW"; break; case 0x08: s = "WC"; break;
            case 0x10: s = "X"; break; case 0x20: s = "RX"; break; case 0x40: s = "RWX"; break; case 0x80: s = "RWXC"; break; default: s = "0x" + b.ToString("x"); break; }
        if ((p & 0x400) != 0) s += "+WCOMB"; if ((p & 0x200) != 0) s += "+NOCACHE"; if ((p & 0x100) != 0) s += "+GUARD";
        return s;
    }

    public static string Report(int pid, int top) {
        IntPtr h = OpenProcess(0x0400 | 0x0010, false, pid);
        if (h == IntPtr.Zero) return "nao abriu o processo (erro " + Marshal.GetLastWin32Error() + ")";
        try {
            var allocs = new System.Collections.Generic.Dictionary<ulong, Alloc>();
            ulong addr = 0; MBI m; IntPtr sz = (IntPtr)Marshal.SizeOf(typeof(MBI));
            while (VirtualQueryEx(h, (IntPtr)(long)addr, out m, sz) != IntPtr.Zero) {
                ulong rs = (ulong)(long)m.RegionSize; if (rs == 0) break;
                if (m.State != 0x10000) { // nao MEM_FREE
                    ulong ab = (ulong)(long)m.AllocationBase; Alloc a;
                    if (!allocs.TryGetValue(ab, out a)) { a = new Alloc(); a.Base = ab; a.End = ab; a.Type = m.Type; allocs[ab] = a; }
                    ulong e = addr + rs; if (e > a.End) a.End = e;
                    a.Reserved += rs; a.Regions++;
                    if (m.State == 0x1000) { a.Commit += rs; if (a.Protect == 0) a.Protect = m.Protect; }
                }
                ulong next = addr + rs; if (next <= addr) break; addr = next;
            }
            // Working set: as paginas residentes, atribuidas a cada alocacao.
            var list = new System.Collections.Generic.List<Alloc>(allocs.Values);
            list.Sort(delegate(Alloc x, Alloc y) { return x.Base.CompareTo(y.Base); });
            ulong[] bases = new ulong[list.Count]; for (int i = 0; i < list.Count; i++) bases[i] = list[i].Base;
            int cb = 16 << 20; IntPtr buf = IntPtr.Zero; bool ok = false; ulong wsPages = 0;
            for (int t = 0; t < 4 && !ok; t++) {
                buf = Marshal.AllocHGlobal(cb);
                ok = QueryWorkingSet(h, buf, cb);
                if (!ok) { long n = Marshal.ReadInt64(buf); Marshal.FreeHGlobal(buf); buf = IntPtr.Zero; cb = (int)Math.Min(int.MaxValue - 1024L, (n + 65536) * 8 + 8); }
            }
            if (ok) {
                long n = Marshal.ReadInt64(buf); wsPages = (ulong)n;
                for (long i = 0; i < n; i++) {
                    ulong va = (ulong)Marshal.ReadInt64(buf, (int)(8 + i * 8)) & ~0xFFFUL;
                    int lo = 0, hi = bases.Length - 1, f = -1;
                    while (lo <= hi) { int mid = (lo + hi) / 2; if (bases[mid] <= va) { f = mid; lo = mid + 1; } else hi = mid - 1; }
                    if (f >= 0 && va < list[f].End) list[f].Resident += 4096;
                }
                Marshal.FreeHGlobal(buf);
            }
            var sb = new System.Text.StringBuilder();
            ulong[] tc = new ulong[3], tr = new ulong[3], tres = new ulong[3];
            ulong bigC = 0, bigR = 0, smallC = 0, smallR = 0; int bigN = 0;
            foreach (var a in list) {
                int k = a.Type == 0x20000 ? 0 : a.Type == 0x40000 ? 1 : 2;
                tc[k] += a.Commit; tr[k] += a.Resident; tres[k] += a.Reserved;
                if (a.Type == 0x20000) { if (a.Reserved >= (256UL << 20)) { bigC += a.Commit; bigR += a.Resident; bigN++; } else { smallC += a.Commit; smallR += a.Resident; } }
            }
            sb.AppendLine("Por tipo (MB):           commit   residente   reservado");
            string[] nm = { "private", "mapped ", "image  " };
            for (int k = 0; k < 3; k++) sb.AppendLine("  " + nm[k] + "            " + Mb(tc[k]) + "     " + Mb(tr[k]) + "     " + Mb(tres[k]));
            sb.AppendLine("  working set total: " + Mb(wsPages * 4096).Trim() + " MB" + (ok ? "" : " (QueryWorkingSet falhou)"));
            ulong wcC = 0, wcR = 0; int wcN = 0;
            foreach (var a in list) { if (a.Type == 0x20000 && (a.Protect & 0x400) != 0) { wcC += a.Commit; wcR += a.Resident; wcN++; } }
            sb.AppendLine("Write-combined (buffers do driver/upload, " + wcN + " alocacoes): commit " + Mb(wcC).Trim() + " MB, residente " + Mb(wcR).Trim() + " MB");
            sb.AppendLine("Private em reservas >= 256 MB (" + bigN + " reservas): commit " + Mb(bigC).Trim() + " MB, residente " + Mb(bigR).Trim() + " MB");
            sb.AppendLine("Private em reservas menores:              commit " + Mb(smallC).Trim() + " MB, residente " + Mb(smallR).Trim() + " MB");
            sb.AppendLine("");
            sb.AppendLine("Top " + top + " alocacoes por commit (MB):");
            sb.AppendLine("  base                reservado  commit  residente  tipo     protecao  regioes");
            list.Sort(delegate(Alloc x, Alloc y) { return y.Commit.CompareTo(x.Commit); });
            for (int i = 0; i < Math.Min(top, list.Count); i++) {
                var a = list[i];
                sb.AppendLine("  0x" + a.Base.ToString("x12") + "   " + Mb(a.Reserved) + " " + Mb(a.Commit) + "    " + Mb(a.Resident) + "  " + Kind(a.Type) + "  " + Prot(a.Protect).PadRight(9) + " " + a.Regions);
            }
            return sb.ToString();
        } finally { CloseHandle(h); }
    }
}
"@

if ($Auto) {
    Write-Host "[diag-cpu] Modo automatico: aguardando bandaid.exe iniciar..." -ForegroundColor Cyan
    $waitStart = Get-Date
    $proc = $null
    while (-not $proc -and ((Get-Date) - $waitStart).TotalSeconds -lt 120) {
        $proc = Get-Process -Name 'bandaid','larp' -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $proc) { Start-Sleep -Seconds 1 }
    }
    if (-not $proc) {
        Write-Host "[diag-cpu] bandaid.exe nao iniciou em 120s. Encerrando." -ForegroundColor Yellow
        exit 0
    }
    Write-Host "[diag-cpu] bandaid.exe detectado (PID $($proc.Id)). Aguardando entrar em gameplay (draws/frame >= 1500)..." -ForegroundColor Cyan
    while ($true) {
        $proc.Refresh()
        if ($proc.HasExited) {
            Write-Host "[diag-cpu] bandaid.exe fechou antes de entrar em gameplay." -ForegroundColor Yellow
            exit 0
        }
        $ready = $false
        foreach ($logPath in @($playErr, $playLog)) {
            if (Test-Path -LiteralPath $logPath) {
                try {
                    $tail = Get-Content -LiteralPath $logPath -Tail 20 -ErrorAction SilentlyContinue
                    foreach ($line in $tail) {
                        if ($line -match '(\d+)\s+draws/frame' -and [int]$Matches[1] -ge 1500) {
                            Write-Host "[diag-cpu] Gameplay detectado ($($Matches[1]) draws/frame)! Aguardando 5s para estabilizar..." -ForegroundColor Green
                            Start-Sleep -Seconds 5
                            $ready = $true
                            break
                        }
                    }
                    if ($ready) { break }
                } catch {}
            }
        }
        if ($ready) { break }
        Start-Sleep -Seconds 2
    }
} else {
    $proc = Get-Process -Name 'bandaid','larp' -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $proc) {
        Write-Error "Processo 'bandaid.exe' nao encontrado. Inicie o jogo primeiro e entre no gameplay."
        exit 1
    }
}

$proc.Refresh()
if ($proc.HasExited) { exit 0 }

Write-Host "[diag-cpu] Coletando diagnostico do bandaid.exe (PID $($proc.Id)) por $Seconds segundos..." -ForegroundColor Cyan

# Snapshot inicial por thread
$startSnap = @{}
foreach ($t in $proc.Threads) {
    try {
        $startSnap[$t.Id] = [PSCustomObject]@{
            UserMs   = $t.UserProcessorTime.TotalMilliseconds
            KernelMs = $t.PrivilegedProcessorTime.TotalMilliseconds
            TotalMs  = $t.TotalProcessorTime.TotalMilliseconds
            Prio     = $t.CurrentPriority
        }
    } catch {}
}

$t0 = Get-Date
$coreSamples = @{}
$faultSamples = New-Object System.Collections.Generic.List[double]
$commitSamples = New-Object System.Collections.Generic.List[double]
$commitLimitMB = 0
$wsSamples = New-Object System.Collections.Generic.List[double]

for ($i = 0; $i -lt $Seconds; $i++) {
    try {
        $cpus = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfOS_Processor -ErrorAction Stop
        foreach ($c in $cpus) {
            $inst = $c.Name
            if (-not $coreSamples.ContainsKey($inst)) {
                $coreSamples[$inst] = New-Object System.Collections.Generic.List[double]
            }
            $coreSamples[$inst].Add([double]$c.PercentProcessorTime)
        }
        $mem = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfOS_Memory -ErrorAction Stop
        if ($mem) {
            $faultSamples.Add([double]$mem.PagesPersec)
            $commitSamples.Add([double]$mem.CommittedBytes / 1MB)
            $commitLimitMB = [Math]::Round([double]$mem.CommitLimit / 1MB, 0)
        }
    } catch {}

    try {
        $proc.Refresh()
        if ($proc.HasExited) { break }
        $wsSamples.Add($proc.WorkingSet64 / 1MB)
    } catch { break }

    Start-Sleep -Milliseconds 850
}

$elapsedSec = ((Get-Date) - $t0).TotalSeconds
if ($elapsedSec -lt 0.5) { $elapsedSec = 1.0 }

$proc.Refresh()
$threadStats = New-Object System.Collections.Generic.List[object]
foreach ($t in $proc.Threads) {
    try {
        $tid = $t.Id
        $endUser = $t.UserProcessorTime.TotalMilliseconds
        $endKernel = $t.PrivilegedProcessorTime.TotalMilliseconds
        $endTotal = $t.TotalProcessorTime.TotalMilliseconds

        $u0 = 0.0; $k0 = 0.0; $tot0 = 0.0
        if ($startSnap.ContainsKey($tid)) {
            $u0 = $startSnap[$tid].UserMs
            $k0 = $startSnap[$tid].KernelMs
            $tot0 = $startSnap[$tid].TotalMs
        }
        $dUser = [Math]::Max(0.0, $endUser - $u0)
        $dKernel = [Math]::Max(0.0, $endKernel - $k0)
        $dTotal = [Math]::Max(0.0, $endTotal - $tot0)
        $msPerSec = $dTotal / $elapsedSec
        $pctOfOneCore = $msPerSec / 10.0

        if ($dTotal -gt 1.0) {
            $name = [ThreadNameHelper]::GetName($tid)
            if (-not $name) { $name = "(unnamed)" }
            $threadStats.Add([PSCustomObject]@{
                TID        = $tid
                CorePct    = [Math]::Round($pctOfOneCore, 1)
                MsPerSec   = [Math]::Round($msPerSec, 1)
                UserMsSec  = [Math]::Round($dUser / $elapsedSec, 1)
                KernMsSec  = [Math]::Round($dKernel / $elapsedSec, 1)
                Prio       = $t.CurrentPriority
                Name       = $name
            })
        }
    } catch {}
}

$sb = New-Object System.Text.StringBuilder
[void]$sb.AppendLine("======================================================================")
[void]$sb.AppendLine("LarpCity CPU/Thread Diagnostic Report - $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')")
[void]$sb.AppendLine("PID: $($proc.Id) | Window: $([Math]::Round($elapsedSec, 1))s | Total threads: $($proc.Threads.Count)")
[void]$sb.AppendLine("======================================================================")
[void]$sb.AppendLine("")

$avgWs = if ($wsSamples.Count) { [Math]::Round(($wsSamples | Measure-Object -Average).Average, 0) } else { 0 }
$avgCommit = if ($commitSamples.Count) { [Math]::Round(($commitSamples | Measure-Object -Average).Average, 0) } else { 0 }
$avgPages = if ($faultSamples.Count) { [Math]::Round(($faultSamples | Measure-Object -Average).Average, 1) } else { 0 }
$maxPages = if ($faultSamples.Count) { [Math]::Round(($faultSamples | Measure-Object -Maximum).Maximum, 1) } else { 0 }
$procCommit = [Math]::Round($proc.PrivateMemorySize64 / 1MB, 0)

[void]$sb.AppendLine("--- MEMORIA / PAGINACAO ---")
[void]$sb.AppendLine("bandaid.exe WorkingSet medio: $avgWs MB | Private/Commit: $procCommit MB")
[void]$sb.AppendLine("Sistema Commit medio: $avgCommit MB / $commitLimitMB MB | Pages/sec: media=$avgPages, pico=$maxPages")
[void]$sb.AppendLine("  (Pages/sec inclui leitura de arquivos mapeados do jogo; o pagefile abaixo e o que mede falta de RAM)")
try {
    $ramFreeMB = [Math]::Round((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1KB, 0)
    $ramTotalMB = [Math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1MB, 0)
    [void]$sb.AppendLine("RAM fisica: $ramFreeMB MB livres de $ramTotalMB MB (no fim da coleta)")
    foreach ($pf in Get-CimInstance Win32_PageFileUsage) {
        [void]$sb.AppendLine("Pagefile $($pf.Name): em uso $($pf.CurrentUsage) MB, pico desde o boot $($pf.PeakUsage) MB, alocado $($pf.AllocatedBaseSize) MB")
    }
} catch {}
[void]$sb.AppendLine("")

[void]$sb.AppendLine("--- MAPA DE MEMORIA DO PROCESSO (no fim da coleta) ---")
try {
    $mapStart = Get-Date
    [void]$sb.AppendLine(([MemMap]::Report($proc.Id, 30)).TrimEnd())
    [void]$sb.AppendLine("  (mapa feito em $([Math]::Round(((Get-Date) - $mapStart).TotalSeconds, 1)) s)")
} catch {
    [void]$sb.AppendLine("mapa falhou: $($_.Exception.Message)")
}
[void]$sb.AppendLine("")

[void]$sb.AppendLine("--- USO POR NUCLEO LOGICO (5700X3D: 0-15) ---")
$coreKeys = $coreSamples.Keys | Where-Object { $_ -ne '_Total' } | Sort-Object { [int]$_ }
if ($coreSamples.ContainsKey('_Total')) {
    $totAvg = [Math]::Round(($coreSamples['_Total'] | Measure-Object -Average).Average, 1)
    [void]$sb.AppendLine("CPU Total Media: $totAvg%")
}
$coreLine = @()
foreach ($k in $coreKeys) {
    $avg = [Math]::Round(($coreSamples[$k] | Measure-Object -Average).Average, 1)
    $max = [Math]::Round(($coreSamples[$k] | Measure-Object -Maximum).Maximum, 1)
    $coreLine += ("CPU{0,2}: {1,5}% (max {2,5}%)" -f $k, $avg, $max)
}
for ($idx = 0; $idx -lt $coreLine.Count; $idx += 2) {
    $pair = $coreLine[$idx]
    if ($idx + 1 -lt $coreLine.Count) { $pair += "   |   " + $coreLine[$idx + 1] }
    [void]$sb.AppendLine($pair)
}
[void]$sb.AppendLine("")

[void]$sb.AppendLine("--- TOP 25 THREADS MAIS PESADAS (ms de CPU por segundo; 1000 ms/s = 100% de 1 thread) ---")
$topThreads = $threadStats | Sort-Object MsPerSec -Descending | Select-Object -First 25
$table = ($topThreads | Format-Table -AutoSize TID, CorePct, MsPerSec, UserMsSec, KernMsSec, Prio, Name | Out-String)
[void]$sb.AppendLine($table.TrimEnd())
[void]$sb.AppendLine("")

[void]$sb.AppendLine("--- RESUMO AGRUPADO POR TIPO DE TAREFA (Nome da Thread) ---")
$grouped = $threadStats | Group-Object Name | ForEach-Object {
    [PSCustomObject]@{
        Threads  = $_.Count
        SumMsSec = [Math]::Round(($_.Group | Measure-Object MsPerSec -Sum).Sum, 1)
        MaxMsSec = [Math]::Round(($_.Group | Measure-Object MsPerSec -Maximum).Maximum, 1)
        TaskName = $_.Name
    }
} | Sort-Object SumMsSec -Descending | Select-Object -First 20
$gtable = ($grouped | Format-Table -AutoSize Threads, SumMsSec, MaxMsSec, TaskName | Out-String)
[void]$sb.AppendLine($gtable.TrimEnd())

if (Test-Path -LiteralPath $playLog) {
    [void]$sb.AppendLine("")
    [void]$sb.AppendLine("--- ULTIMAS LINHAS DE TELEMETRIA DO logs\play.log ---")
    $tail = Get-Content -LiteralPath $playLog -Tail 35 | Where-Object {
        $_ -match 'draws/frame|times between presents|Reflex:|memory: process'
    }
    foreach ($line in $tail) {
        [void]$sb.AppendLine($line)
    }
}

$report = $sb.ToString()
Set-Content -LiteralPath $outFile -Value $report -Encoding UTF8
Write-Host "[diag-cpu] Relatorio salvo em: $outFile" -ForegroundColor Green
if (-not $Auto) {
    Write-Host $report
}

