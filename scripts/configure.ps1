# Names the game's program in game-dir.txt, in this folder: the .exe given, or the one .exe in the
# folder given. Then puts the D3D12 runtime beside tepes.exe (agility.ps1). Started by configure.cmd.
#
#   configure.cmd                 asks for the game
#   configure.cmd -GameDir D:\Games\Title
#   configure.cmd -GameDir D:\Games\Title\program.exe
#   configure.cmd -NoRuntimes     does not download DLSS and FSR (scripts\get-runtimes.ps1 does, later)
param([string]$GameDir, [switch]$NoRuntimes)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $PSScriptRoot

if (-not $GameDir) { $GameDir = Read-Host "The game's folder, or its program (the .exe)" }
$GameDir = $GameDir.Trim().Trim('"')
if (-not (Test-Path $GameDir)) { throw "no $GameDir" }
$GameDir = (Resolve-Path $GameDir).Path
if (Test-Path $GameDir -PathType Container) {
    # A folder: its one program. With more than one, the program has to be named.
    $programs = @(Get-ChildItem $GameDir -Filter *.exe -File)
    if ($programs.Count -eq 0) { throw "no .exe in $GameDir" }
    if ($programs.Count -gt 1) {
        throw "more than one .exe in ${GameDir}: give the game's own (configure.cmd -GameDir <folder>\<program>.exe)"
    }
    $GameDir = $programs[0].FullName
} elseif ([IO.Path]::GetExtension($GameDir) -ne '.exe') {
    throw "$GameDir is not a program (.exe)"
}

$file = Join-Path $here 'game-dir.txt'
$GameDir | Set-Content -Encoding utf8 $file
Write-Host "game: $GameDir"
# The D3D12 runtime tepes.exe needs, beside it (scripts\agility.ps1).
& (Join-Path $PSScriptRoot 'agility.ps1')
# The upscaler runtimes (DLSS for NVIDIA RTX cards, FSR for any card), downloaded from their
# publishers and checked against pinned hashes (scripts\get-runtimes.ps1). Skip with -NoRuntimes.
if (-not $NoRuntimes) {
    try { & (Join-Path $PSScriptRoot 'get-runtimes.ps1') }
    catch { Write-Warning "the upscaler runtimes were not installed: $($_.Exception.Message) (run scripts\get-runtimes.ps1 again, or start without DLSS and FSR)" }
}
Write-Host 'now start series-x.cmd or series-s.cmd (or tepes-launcher.exe)'
