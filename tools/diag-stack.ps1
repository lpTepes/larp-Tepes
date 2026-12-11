<#
.SYNOPSIS
  Amostrador de pilha dos threads mais pesados do bandaid.exe (onde cada um gasta CPU).

.USAGE
  Com o jogo em gameplay:
      powershell -NoProfile -ExecutionPolicy Bypass -File .\diag-stack.ps1 [-Seconds 15] [-Threads 6]
  Escreve logs\stack-latest.txt.

  Cada amostra pausa o thread por alguns microssegundos (SuspendThread), le onde ele executa
  (RIP) e as 96 palavras do topo da pilha, e o solta. O RIP vira modulo!funcao pelos simbolos
  (bandaid.pdb ao lado do exe; os do Windows se houver). O codigo do jogo nao tem simbolos: sai
  como titulo+offset, e para amostras dentro da camada ou do Windows, o primeiro endereco de
  retorno do jogo na pilha diz de onde no jogo a chamada veio (heuristica: le a pilha crua).
#>
param(
    [int]$Seconds = 15,
    [int]$Threads = 6,
    [string]$OutName = 'stack-latest.txt'
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$logsDir = Join-Path $here 'logs'
$outFile = Join-Path $logsDir $OutName

Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class StackSampler {
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr OpenThread(uint access, bool inherit, uint tid);
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)] static extern uint SuspendThread(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)] static extern uint ResumeThread(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetThreadContext(IntPtr h, IntPtr ctx);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool ReadProcessMemory(IntPtr p, IntPtr addr, byte[] buf, IntPtr size, out IntPtr read);
    [DllImport("kernel32.dll", SetLastError = true)] static extern int GetThreadDescription(IntPtr h, out IntPtr desc);
    [DllImport("kernel32.dll")] static extern IntPtr LocalFree(IntPtr m);
    [DllImport("ntdll.dll")] static extern int NtQueryInformationThread(IntPtr h, int cls, out IntPtr info, int len, IntPtr retLen);
    [DllImport("psapi.dll", SetLastError = true)] static extern bool EnumProcessModulesEx(IntPtr p, IntPtr[] mods, int cb, out int needed, uint filter);
    [DllImport("psapi.dll", CharSet = CharSet.Unicode)] static extern uint GetModuleBaseNameW(IntPtr p, IntPtr mod, StringBuilder name, int size);
    [StructLayout(LayoutKind.Sequential)] struct MODINFO { public IntPtr Base; public uint Size; public IntPtr Entry; }
    [DllImport("psapi.dll", SetLastError = true)] static extern bool GetModuleInformation(IntPtr p, IntPtr mod, out MODINFO info, int cb);
    [DllImport("dbghelp.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool SymInitializeW(IntPtr p, string path, bool invade);
    [DllImport("dbghelp.dll", SetLastError = true)] static extern uint SymSetOptions(uint o);
    [DllImport("dbghelp.dll", CharSet = CharSet.Unicode, SetLastError = true)] static extern bool SymFromAddrW(IntPtr p, ulong addr, out ulong disp, IntPtr sym);
    [DllImport("dbghelp.dll", SetLastError = true)] static extern bool SymCleanup(IntPtr p);
    [DllImport("winmm.dll")] static extern uint timeBeginPeriod(uint ms);
    [DllImport("winmm.dll")] static extern uint timeEndPeriod(uint ms);

    class Mod { public string Name; public ulong Base, End; }
    static List<Mod> mods = new List<Mod>();
    static ulong titleBase, titleEnd;

    static Mod ModOf(ulong a) {
        // `mods` esta ordenada por Base (Run): busca binaria.
        int lo = 0, hi = mods.Count - 1;
        while (lo <= hi) {
            int mid = (lo + hi) >> 1; var m = mods[mid];
            if (a < m.Base) hi = mid - 1; else if (a >= m.End) lo = mid + 1; else return m;
        }
        return null;
    }
    static bool IsTitle(ulong a) { return a >= titleBase && a < titleEnd; }

    // O valor `v` na pilha e um endereco de retorno se a instrucao antes dele e uma chamada
    // (E8 rel32; FF /2 em varias formas): descarta lixo de pilha que so parece um endereco do titulo.
    static Dictionary<ulong, bool> callCache = new Dictionary<ulong, bool>();
    static bool AfterCall(ulong v) {
        bool r;
        if (callCache.TryGetValue(v, out r)) return r;
        var b = new byte[8]; IntPtr rd;
        r = false;
        if (ReadProcessMemory(proc, (IntPtr)(long)(v - 8), b, (IntPtr)8, out rd) && (long)rd == 8) {
            // b[k] e o byte em v-8+k: v-5 = b[3], v-6 = b[2], v-3 = b[5], v-2 = b[6], v-4 = b[4].
            r = b[3] == 0xE8
                || (b[2] == 0xFF && (b[3] == 0x15 || (b[3] & 0xF8) == 0x90))
                || (b[5] == 0xFF && (b[6] & 0xF8) == 0x50)
                || (b[4] == 0xFF && b[5] == 0x54)
                || (b[6] == 0xFF && ((b[7] & 0xF8) == 0xD0 || (b[7] & 0xF8) == 0x10));
        }
        callCache[v] = r;
        return r;
    }

    static Dictionary<ulong, string> symCache = new Dictionary<ulong, string>();
    static IntPtr symBuf = IntPtr.Zero;
    static IntPtr proc;

    static string Name(ulong a) {
        if (a == 0) return "(nada)";
        if (IsTitle(a)) return "TITULO+0x" + (a - titleBase).ToString("x");
        string s;
        if (symCache.TryGetValue(a, out s)) return s;
        var m = ModOf(a);
        string mod = m == null ? "?" : m.Name;
        ulong disp;
        // SYMBOL_INFOW: SizeOfStruct=88, MaxNameLen at offset 80, Name at offset 84.
        Marshal.WriteInt32(symBuf, 0, 88);
        Marshal.WriteInt32(symBuf, 80, 500);
        if (SymFromAddrW(proc, a, out disp, symBuf)) {
            int len = Marshal.ReadInt32(symBuf, 76);
            string fn = Marshal.PtrToStringUni(IntPtr.Add(symBuf, 84), Math.Min(len, 500));
            s = mod + "!" + fn;
        } else {
            s = m == null ? "?0x" + a.ToString("x") : mod + "+0x" + (a - m.Base).ToString("x");
        }
        symCache[a] = s;
        return s;
    }

    static string ThreadName(uint tid) {
        IntPtr h = OpenThread(0x0800, false, tid);
        if (h == IntPtr.Zero) return "";
        try {
            IntPtr p; string n = "";
            if (GetThreadDescription(h, out p) >= 0 && p != IntPtr.Zero) { n = Marshal.PtrToStringUni(p) ?? ""; LocalFree(p); }
            return n;
        } finally { CloseHandle(h); }
    }

    public static string Run(int pid, int[] tids, int seconds, ulong tBase, ulong tSize, string symPath) {
        titleBase = tBase; titleEnd = tBase + tSize;
        proc = OpenProcess(0x0410 | 0x0008 | 0x0020, false, pid);
        if (proc == IntPtr.Zero) return "nao abriu o processo: " + Marshal.GetLastWin32Error();
        var sb = new StringBuilder();
        try {
            var hs = new IntPtr[4096]; int need;
            if (EnumProcessModulesEx(proc, hs, hs.Length * IntPtr.Size, out need, 3)) {
                for (int i = 0; i < need / IntPtr.Size; i++) {
                    var nb = new StringBuilder(260); GetModuleBaseNameW(proc, hs[i], nb, 260);
                    MODINFO mi; GetModuleInformation(proc, hs[i], out mi, Marshal.SizeOf(typeof(MODINFO)));
                    mods.Add(new Mod { Name = nb.ToString(), Base = (ulong)(long)mi.Base, End = (ulong)(long)mi.Base + mi.Size });
                }
            }
            mods.Sort(delegate(Mod a, Mod b) { return a.Base.CompareTo(b.Base); });
            SymSetOptions(0x2 | 0x4 | 0x200000); // UNDNAME | DEFERRED_LOADS | ... (sem servidor de simbolos)
            SymInitializeW(proc, symPath, true);
            symBuf = Marshal.AllocHGlobal(88 + 1024);

            // CONTEXT x64: 1232 bytes, alinhado em 16; ContextFlags em 0x30; Rsp em 0x98; Rip em 0xF8.
            IntPtr raw = Marshal.AllocHGlobal(1232 + 16);
            IntPtr ctx = (IntPtr)(((long)raw + 15) & ~15L);
            var handles = new IntPtr[tids.Length];
            var names = new string[tids.Length];
            var starts = new string[tids.Length];
            for (int i = 0; i < tids.Length; i++) {
                handles[i] = OpenThread(0x0002 | 0x0008 | 0x0040 | 0x0010, false, (uint)tids[i]); // SUSPEND_RESUME|GET_CONTEXT|QUERY_INFORMATION|SET_CONTEXT(no)
                names[i] = ThreadName((uint)tids[i]);
                IntPtr st;
                starts[i] = NtQueryInformationThread(handles[i], 9, out st, IntPtr.Size, IntPtr.Zero) == 0 ? Name((ulong)(long)st) : "?";
            }
            var hits = new Dictionary<string, int>[tids.Length];
            var callers = new Dictionary<string, int>[tids.Length];
            var modHits = new Dictionary<string, int>[tids.Length];
            var total = new int[tids.Length];
            for (int i = 0; i < tids.Length; i++) { hits[i] = new Dictionary<string, int>(); callers[i] = new Dictionary<string, int>(); modHits[i] = new Dictionary<string, int>(); }
            var stack = new byte[512 * 8]; // 4 KB do topo da pilha
            var rips = new List<ulong>[tids.Length];
            var callerAddr = new List<ulong>[tids.Length];
            var keys = new List<ulong>[tids.Length];       // rcx na espera: handle (NtWaitForSingleObject) ou chave (WaitForAlertByThreadId)
            var chains = new List<ulong[]>[tids.Length];   // ate 6 enderecos de retorno (em qualquer modulo) que seguem uma instrucao call
            for (int i = 0; i < tids.Length; i++) { rips[i] = new List<ulong>(); callerAddr[i] = new List<ulong>(); keys[i] = new List<ulong>(); chains[i] = new List<ulong[]>(); }

            timeBeginPeriod(1);
            var end = DateTime.UtcNow.AddSeconds(seconds);
            while (DateTime.UtcNow < end) {
                for (int i = 0; i < tids.Length; i++) {
                    ulong rip = 0, rsp = 0, caller = 0, key = 0; ulong[] chain = null;
                    if (handles[i] != IntPtr.Zero && SuspendThread(handles[i]) != 0xFFFFFFFF) {
                        try {
                            Marshal.WriteInt32(ctx, 0x30, 0x00100003); // CONTEXT_CONTROL | CONTEXT_INTEGER
                            if (GetThreadContext(handles[i], ctx)) {
                                rip = (ulong)Marshal.ReadInt64(ctx, 0xF8);
                                rsp = (ulong)Marshal.ReadInt64(ctx, 0x98);
                                key = (ulong)Marshal.ReadInt64(ctx, 0x80);
                                // Le a pilha por paginas: um thread parado perto da base da pilha faria falhar
                                // uma leitura unica de 4 KB que passasse do fim dela.
                                long got = 0;
                                while (got < stack.Length) {
                                    long at = (long)rsp + got;
                                    int want = (int)Math.Min(stack.Length - got, 0x1000 - (at & 0xFFF));
                                    var part = new byte[want]; IntPtr pr;
                                    if (!ReadProcessMemory(proc, (IntPtr)at, part, (IntPtr)want, out pr) || (long)pr != want) break;
                                    Buffer.BlockCopy(part, 0, stack, (int)got, want);
                                    got += want;
                                }
                                IntPtr rd = (IntPtr)got;
                                if (got > 0) {
                                    var fr = new ulong[6]; int found = 0;
                                    for (int k = 0; k + 8 <= (int)(long)rd && found < 6; k += 8) {
                                        ulong v = BitConverter.ToUInt64(stack, k);
                                        if (v < 0x10000UL || ModOf(v) == null || !AfterCall(v)) continue;
                                        if (caller == 0 && IsTitle(v)) caller = v;
                                        fr[found++] = v;
                                    }
                                    if (found > 0) { chain = new ulong[found]; Array.Copy(fr, chain, found); }
                                }
                            }
                        } finally { ResumeThread(handles[i]); }
                    }
                    // Sempre uma entrada por rodada: o indice j e a rodada, para cruzar threads.
                    rips[i].Add(rip); callerAddr[i].Add(caller); keys[i].Add(key); chains[i].Add(chain);
                }
                System.Threading.Thread.Sleep(1);
            }
            timeEndPeriod(1);
            Marshal.FreeHGlobal(raw);

            // Espera = parado numa chamada de espera do ntdll (nome da funcao).
            int rounds = rips[0].Count;
            var waiting = new bool[tids.Length][];
            for (int i = 0; i < tids.Length; i++) {
                waiting[i] = new bool[rounds];
                for (int j = 0; j < rounds; j++) {
                    if (rips[i][j] == 0 || IsTitle(rips[i][j])) continue;
                    string n = Name(rips[i][j]);
                    waiting[i][j] = n.StartsWith("ntdll.dll!") && (n.Contains("Wait") || n.Contains("Delay") || n.Contains("RemoveIoCompletion"));
                }
            }

            for (int i = 0; i < tids.Length; i++) {
                for (int j = 0; j < rips[i].Count; j++) {
                    if (rips[i][j] == 0) continue;
                    ulong a = rips[i][j];
                    string n = Name(a);
                    // Agrupa o titulo em blocos de 0x100 (funcoes sem simbolo).
                    if (IsTitle(a)) n = "TITULO+0x" + ((a - titleBase) & ~0xFFUL).ToString("x") + "..";
                    int c; hits[i].TryGetValue(n, out c); hits[i][n] = c + 1;
                    var m = IsTitle(a) ? "TITULO (codigo do jogo)" : (ModOf(a) == null ? "? (fora de modulo: JIT/thunks)" : ModOf(a).Name);
                    modHits[i].TryGetValue(m, out c); modHits[i][m] = c + 1;
                    if (!IsTitle(a) && callerAddr[i][j] != 0) {
                        string cn = "TITULO+0x" + (callerAddr[i][j] - titleBase).ToString("x");
                        callers[i].TryGetValue(cn, out c); callers[i][cn] = c + 1;
                    }
                    total[i]++;
                }
            }
            for (int i = 0; i < tids.Length; i++) {
                sb.AppendLine("======================================================================");
                sb.AppendLine("Thread " + tids[i] + " '" + names[i] + "' inicio=" + starts[i] + " | amostras=" + total[i]);
                if (total[i] == 0) { sb.AppendLine("  (sem amostras)"); continue; }
                sb.AppendLine("  por modulo:");
                foreach (var kv in Top(modHits[i], 12)) sb.AppendLine("    " + Pct(kv.Value, total[i]) + "  " + kv.Key);
                sb.AppendLine("  por funcao (top 30):");
                foreach (var kv in Top(hits[i], 30)) sb.AppendLine("    " + Pct(kv.Value, total[i]) + "  " + kv.Key);
                if (callers[i].Count > 0) {
                    sb.AppendLine("  de onde no jogo vieram as amostras fora do jogo (1o retorno do titulo na pilha, top 15):");
                    foreach (var kv in Top(callers[i], 15)) sb.AppendLine("    " + Pct(kv.Value, total[i]) + "  " + kv.Key);
                }
                // --- Esperas ---
                int nw = 0; for (int j = 0; j < rounds; j++) if (waiting[i][j]) nw++;
                sb.AppendLine("  ESPERANDO: " + Pct(nw, total[i]).Trim() + " das amostras (" + nw + ")");
                if (nw == 0) continue;
                var chainHits = new Dictionary<string, int>();
                var keyHits = new Dictionary<string, int>();
                var busyHits = new Dictionary<string, int>();
                for (int j = 0; j < rounds; j++) {
                    if (!waiting[i][j]) continue;
                    int c;
                    string ch = "(nenhum retorno achado nos 4 KB do topo da pilha)";
                    if (chains[i][j] != null) {
                        var parts = new List<string>();
                        foreach (ulong fa in chains[i][j]) parts.Add(IsTitle(fa) ? "T+" + (fa - titleBase).ToString("x") : Name(fa));
                        ch = string.Join(" < ", parts.ToArray());
                    }
                    chainHits.TryGetValue(ch, out c); chainHits[ch] = c + 1;
                    string fn = Name(rips[i][j]);
                    string kk = fn + " chave=0x" + keys[i][j].ToString("x");
                    // Uma chave que e endereco dentro de um modulo (ex.: dado do bandaid.exe) vira nome de simbolo.
                    if (keys[i][j] > 0x10000UL && ModOf(keys[i][j]) != null) kk += " (" + Name(keys[i][j]) + ")";
                    keyHits.TryGetValue(kk, out c); keyHits[kk] = c + 1;
                    for (int o = 0; o < tids.Length; o++) {
                        if (o == i || rips[o][j] == 0 || waiting[o][j]) continue;
                        string who = tids[o] + " " + names[o];
                        busyHits.TryGetValue(who, out c); busyHits[who] = c + 1;
                    }
                }
                sb.AppendLine("  pilha de quem espera (ate 6 retornos, do mais interno ao mais externo; T+ = titulo, offset em hex; top 10):");
                foreach (var kv in Top(chainHits, 10)) sb.AppendLine("    " + Pct(kv.Value, nw) + "  " + kv.Key);
                sb.AppendLine("  espera onde (funcao e chave/handle em rcx; top 8):");
                foreach (var kv in Top(keyHits, 8)) sb.AppendLine("    " + Pct(kv.Value, nw) + "  " + kv.Key);
                sb.AppendLine("  enquanto espera, quem esta rodando (% das rodadas de espera; top 6):");
                foreach (var kv in Top(busyHits, 6)) sb.AppendLine("    " + Pct(kv.Value, nw) + "  " + kv.Key);
            }
            // Chaves de espera compartilhadas entre threads: quem espera pelo mesmo objeto.
            var shared = new Dictionary<string, HashSet<int>>();
            for (int i = 0; i < tids.Length; i++)
                for (int j = 0; j < rounds; j++) {
                    if (!waiting[i][j]) continue;
                    string kk = Name(rips[i][j]) + " 0x" + keys[i][j].ToString("x");
                    HashSet<int> set; if (!shared.TryGetValue(kk, out set)) { set = new HashSet<int>(); shared[kk] = set; }
                    set.Add(tids[i]);
                }
            sb.AppendLine("======================================================================");
            sb.AppendLine("Esperas em que mais de um thread aparece (mesmo handle/chave):");
            var multi = new List<KeyValuePair<string, HashSet<int>>>();
            foreach (var kv in shared) if (kv.Value.Count > 1) multi.Add(kv);
            multi.Sort(delegate(KeyValuePair<string, HashSet<int>> a, KeyValuePair<string, HashSet<int>> b) { return b.Value.Count.CompareTo(a.Value.Count); });
            for (int m = 0; m < multi.Count && m < 15; m++) sb.AppendLine("    " + multi[m].Key + " <- threads " + string.Join(",", multi[m].Value));
            if (multi.Count == 0) sb.AppendLine("    (nenhuma)");
            for (int i = 0; i < tids.Length; i++) if (handles[i] != IntPtr.Zero) CloseHandle(handles[i]);
        } finally {
            SymCleanup(proc);
            if (symBuf != IntPtr.Zero) Marshal.FreeHGlobal(symBuf);
            CloseHandle(proc);
        }
        return sb.ToString();
    }

    static string Pct(int v, int t) { return (100.0 * v / t).ToString("0.0").PadLeft(5) + "%"; }
    static List<KeyValuePair<string, int>> Top(Dictionary<string, int> d, int n) {
        var l = new List<KeyValuePair<string, int>>(d);
        l.Sort(delegate(KeyValuePair<string, int> a, KeyValuePair<string, int> b) { return b.Value.CompareTo(a.Value); });
        if (l.Count > n) l.RemoveRange(n, l.Count - n);
        return l;
    }
}
"@

$proc = Get-Process -Name 'bandaid' -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Error "bandaid.exe nao esta rodando. Abra o jogo e entre no gameplay."; exit 1 }

# Onde o loader mapeou o exe do jogo (play.log) e o tamanho da imagem (cabecalho PE do arquivo).
$playLog = Join-Path $logsDir 'play.log'
$mapLine = Get-Content -LiteralPath $playLog -TotalCount 40 | Where-Object { $_ -match '^mapped at\s+0x([0-9a-f]+)' } | Select-Object -First 1
if (-not $mapLine) { Write-Error "nao achei 'mapped at' no play.log"; exit 1 }
$titleBase = [Convert]::ToUInt64(($mapLine -replace '^mapped at\s+0x([0-9a-f]+).*', '$1'), 16)
$gameDir = (Get-Content (Join-Path $here 'game-dir.txt') -TotalCount 1).Trim()
$exePath = Join-Path $gameDir 'game_scarlett_master.exe'
$fs = [IO.File]::OpenRead($exePath); $hdr = New-Object byte[] 4096; [void]$fs.Read($hdr, 0, 4096); $fs.Close()
$pe = [BitConverter]::ToInt32($hdr, 0x3C)
$titleSize = [BitConverter]::ToUInt32($hdr, $pe + 24 + 56) # OptionalHeader.SizeOfImage (PE32+)

# Os threads mais pesados numa janela de 2 s.
$t0 = @{}; foreach ($t in $proc.Threads) { try { $t0[$t.Id] = $t.TotalProcessorTime.TotalMilliseconds } catch {} }
Start-Sleep -Seconds 2
$proc.Refresh()
$hot = foreach ($t in $proc.Threads) { try { [PSCustomObject]@{ Id = $t.Id; Ms = ($t.TotalProcessorTime.TotalMilliseconds - $t0[$t.Id]) / 2 } } catch {} }
$hot = $hot | Sort-Object Ms -Descending | Select-Object -First $Threads
$exeDir = Split-Path -Parent $proc.Path
$symPath = "$exeDir"
Write-Host "[diag-stack] titulo em 0x$($titleBase.ToString('x')) (+0x$($titleSize.ToString('x'))); amostrando $($hot.Count) threads por $Seconds s..." -ForegroundColor Cyan

$report = [StackSampler]::Run($proc.Id, [int[]]($hot | ForEach-Object Id), $Seconds, $titleBase, [uint64]$titleSize, $symPath)
$head = "Amostras de pilha - $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss') | PID $($proc.Id) | exe $($proc.Path)`r`n" +
        "Threads (ms de CPU por segundo na janela de 2 s): " + (($hot | ForEach-Object { "$($_.Id)=$([int]$_.Ms)" }) -join ', ') + "`r`n"
Set-Content -LiteralPath $outFile -Value ($head + $report) -Encoding UTF8
Write-Host "[diag-stack] salvo em $outFile" -ForegroundColor Green
