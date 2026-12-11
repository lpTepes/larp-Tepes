<#
.SYNOPSIS
Builds larp-Tepes and packages the portable Windows x64 release (dist\larp-tepes-win64.zip).
.DESCRIPTION
Builds tepes.exe and tepes-launcher.exe from this checkout, checks the replacement shaders were
compiled from the current sources, and writes a ZIP and SHA256SUMS.txt in dist\. The ZIP holds
only larp-Tepes's own files (and the notices of the code it builds on): no game files, and no
NVIDIA or AMD runtimes, which scripts\get-runtimes.ps1 fetches from their publishers and checks.
Nothing is published: attaching the ZIP to a GitHub release (with the source of the same commit,
as the GPL asks) is a separate, deliberate step.

The release's options.ini is the committed one, never the working copy (which holds your paths).
Layout of the ZIP:
  tepes-launcher.exe  configure.cmd  series-x.cmd  series-s.cmd  options.ini  README.md  LICENSE
  scripts\   launch.ps1  configure.ps1  agility.ps1  get-runtimes.ps1  tepes.exe  shader-replace\
  licenses\  the notices of the third-party code built in
.PARAMETER SkipBuild
Packages the builds already in target\release (they must be from this commit).
.PARAMETER AllowDirty
Packages a checkout with uncommitted changes to tracked files other than options.ini (test builds).
.EXAMPLE
.\tools\build-release.ps1
#>
[CmdletBinding()]
param([switch]$SkipBuild, [switch]$AllowDirty, [switch]$Help)

$ErrorActionPreference = 'Stop'
if ($Help) { Get-Help $PSCommandPath -Detailed; return }

$repo = (Get-Item -LiteralPath (Join-Path (Split-Path -Parent $PSCommandPath) '..')).FullName
$commit = (& git -C $repo rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0 -or $commit -notmatch '^[0-9a-f]{40}$') { throw 'Could not read the checkout commit.' }
$dirty = @(& git -C $repo status --porcelain --untracked-files=no | Where-Object { $_ -notmatch '^\s*M\s+options\.ini$' })
if ($dirty -and -not $AllowDirty) {
    throw "The checkout has uncommitted changes:`n$($dirty -join "`n")`nCommit them or pass -AllowDirty."
}
$version = ([regex]::Match((Get-Content -Raw (Join-Path $repo 'Cargo.toml')), '(?m)^version\s*=\s*"([^"]+)"')).Groups[1].Value
if (-not $version) { throw 'No version in Cargo.toml.' }

$release = Join-Path $repo 'target\release'
$exe = Join-Path $release 'tepes.exe'
$launcher = Join-Path $release 'tepes-launcher.exe'
$started = Get-Date

if (-not $SkipBuild) {
    Push-Location -LiteralPath $repo
    try {
        $ErrorActionPreference = 'Continue'   # cargo reports progress on stderr
        & cargo build --release --locked -p larp --features mimalloc
        if ($LASTEXITCODE -ne 0) { throw "cargo build (tepes.exe) failed: $LASTEXITCODE" }
        & cargo build --release --locked -p tepes-launcher
        if ($LASTEXITCODE -ne 0) { throw "cargo build (tepes-launcher.exe) failed: $LASTEXITCODE" }
        $ErrorActionPreference = 'Stop'
    } finally { Pop-Location }
    # cargo may find nothing to rebuild; what matters is that no source is newer than the programs.
    $newest = (@(& git -C $repo ls-files '*.rs' '*.toml' 'Cargo.lock' '*.cpp' '*.h') | ForEach-Object { (Get-Item -LiteralPath (Join-Path $repo $_)).LastWriteTime } | Sort-Object -Descending | Select-Object -First 1)
    foreach ($p in $exe, $launcher) {
        if ((Get-Item -LiteralPath $p).LastWriteTime -lt $newest) {
            throw "$p is older than the newest source ($newest). Refusing to package a stale build."
        }
    }
}
foreach ($p in $exe, $launcher) { if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { throw "Missing $p. Run without -SkipBuild." } }

# The replacement shaders the build compiled into target\shader-replace.
$shaderSource = Join-Path $repo 'shaders\replace'
$shaderOutput = Join-Path $repo 'target\shader-replace'
$latestInclude = Get-ChildItem -LiteralPath $shaderSource -File -Filter *.hlsli | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
$shaderFiles = foreach ($source in (Get-ChildItem -LiteralPath $shaderSource -File | Where-Object Extension -In '.hlsl', '.views', '.interface')) {
    $name = if ($source.Extension -eq '.hlsl') { [IO.Path]::ChangeExtension($source.Name, '.dxil') } else { $source.Name }
    $path = Join-Path $shaderOutput $name
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing shader output '$path'. Rebuild." }
    $output = Get-Item -LiteralPath $path
    if ($source.Extension -eq '.hlsl' -and ($output.Length -lt 32 -or $output.LastWriteTimeUtc -lt $source.LastWriteTimeUtc -or
            ($latestInclude -and $output.LastWriteTimeUtc -lt $latestInclude.LastWriteTimeUtc))) {
        throw "Shader output '$path' is incomplete or older than its source. Rebuild."
    }
    $output
}
if (-not $shaderFiles) { throw 'No replacement shaders found.' }

# The committed options.ini, not the working copy.
$stage = Join-Path ([IO.Path]::GetTempPath()) ('tepes-release-' + [guid]::NewGuid().ToString('N'))
$package = 'larp-tepes-win64'
$payload = Join-Path $stage $package
try {
    New-Item -ItemType Directory -Path (Join-Path $payload 'scripts\shader-replace'), (Join-Path $payload 'licenses') -Force | Out-Null
    $optionsText = (& git -C $repo show 'HEAD:options.ini') -join "`r`n"
    if ($LASTEXITCODE -ne 0 -or -not $optionsText) { throw 'Could not read the committed options.ini.' }
    if ($optionsText -match '(?i)[A-Z]:\\Users\\') { throw 'The committed options.ini holds a personal path.' }
    [IO.File]::WriteAllText((Join-Path $payload 'options.ini'), $optionsText + "`r`n", (New-Object Text.UTF8Encoding($false)))

    $copies = [ordered]@{
        'tepes-launcher.exe'                = $launcher
        'configure.cmd'                     = 'configure.cmd'
        'series-x.cmd'                      = 'series-x.cmd'
        'series-s.cmd'                      = 'series-s.cmd'
        'README.md'                         = 'README.md'
        'LICENSE'                           = 'LICENSE'
        'scripts\tepes.exe'                 = $exe
        'scripts\launch.ps1'                = 'scripts\launch.ps1'
        'scripts\configure.ps1'             = 'scripts\configure.ps1'
        'scripts\agility.ps1'               = 'scripts\agility.ps1'
        'scripts\get-runtimes.ps1'          = 'scripts\get-runtimes.ps1'
        'licenses\D3D12MA-LICENSE.txt'      = 'crates\larp-gpu\d3d12ma\LICENSE.txt'
        'licenses\D3D12MA-NOTICES.txt'      = 'crates\larp-gpu\d3d12ma\NOTICES.txt'
        'licenses\imgui-LICENSE.txt'        = 'third-party\imgui-1.93.1\LICENSE.txt'
        'licenses\inter-LICENSE.txt'        = 'third-party\inter-4.1\LICENSE.txt'
        'licenses\libdeflate-COPYING.txt'   = 'third-party\libdeflate-1.27\COPYING'
        'licenses\opus-COPYING.txt'         = 'third-party\opus-1.5.2\COPYING'
        'licenses\opus-AUTHORS.txt'         = 'third-party\opus-1.5.2\AUTHORS'
    }
    foreach ($name in $copies.Keys) {
        $from = $copies[$name]
        if (-not [IO.Path]::IsPathRooted($from)) { $from = Join-Path $repo $from }
        if (-not (Test-Path -LiteralPath $from -PathType Leaf)) { throw "Missing $from" }
        Copy-Item -LiteralPath $from -Destination (Join-Path $payload $name)
    }
    foreach ($s in $shaderFiles) { Copy-Item -LiteralPath $s.FullName -Destination (Join-Path $payload 'scripts\shader-replace') }
    "larp-Tepes $version`r`ncommit $commit`r`n" | Set-Content -Encoding ascii (Join-Path $payload 'VERSION.txt')

    # Nothing but our own files: no runtimes, no game files, no saves, no personal paths.
    $bad = Get-ChildItem -LiteralPath $payload -Recurse -File | Where-Object { $_.Name -match '^(nvngx_|amd_fidelityfx|sl\.|D3D12Core|d3d12SDKLayers|SDL3)' -or $_.Extension -in '.rpf', '.xvd', '.profraw', '.dmp' }
    if ($bad) { throw "Not allowed in a release: $($bad.Name -join ', ')" }
    $personal = Get-ChildItem -LiteralPath $payload -Recurse -File | Where-Object { $_.Extension -in '.ps1', '.cmd', '.ini', '.md', '.txt' } |
        Select-String -Pattern '(?i)[A-Z]:\\Users\\(?!Public|Default)' -List
    if ($personal) { throw "A personal path is in: $($personal.Path -join ', ')" }

    $dist = Join-Path $repo 'dist'
    New-Item -ItemType Directory -Path $dist -Force | Out-Null
    $zipPath = Join-Path $dist "$package.zip"
    if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force }
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    # Entries by hand, with forward slashes and the package folder as their root, so it extracts into one folder.
    $out = [IO.Compression.ZipFile]::Open($zipPath, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($file in (Get-ChildItem -LiteralPath $payload -Recurse -File)) {
            $rel = $file.FullName.Substring($payload.Length).TrimStart('\') -replace '\\', '/'
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($out, $file.FullName, "$package/$rel", [IO.Compression.CompressionLevel]::Optimal)
        }
    } finally { $out.Dispose() }

    # Check what was zipped.
    $archive = [IO.Compression.ZipFile]::OpenRead($zipPath)
    try {
        $names = @($archive.Entries | ForEach-Object { $_.FullName -replace '\\', '/' })
        foreach ($need in 'tepes-launcher.exe', 'scripts/tepes.exe', 'scripts/launch.ps1', 'scripts/get-runtimes.ps1', 'options.ini', 'LICENSE') {
            if ($names -notcontains "$package/$need") { throw "The zip is missing $need." }
        }
        $n = @($names | Where-Object { $_ -like "$package/scripts/shader-replace/*" }).Count
        if ($n -ne @($shaderFiles).Count) { throw "The zip has $n shader files, expected $(@($shaderFiles).Count)." }
    } finally { $archive.Dispose() }

    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zipPath).Hash.ToLowerInvariant()
    Set-Content -LiteralPath (Join-Path $dist 'SHA256SUMS.txt') -Value "$hash  $package.zip" -Encoding ascii
    Write-Host ("Wrote {0} ({1:N0} MB) and SHA256SUMS.txt: larp-Tepes {2}, commit {3}, {4} shader files." -f $zipPath, ((Get-Item $zipPath).Length / 1MB), $version, $commit.Substring(0, 12), @($shaderFiles).Count)
} finally {
    if (Test-Path -LiteralPath $stage) {
        $resolved = (Resolve-Path -LiteralPath $stage).Path
        if ($resolved.StartsWith([IO.Path]::GetTempPath(), [StringComparison]::OrdinalIgnoreCase) -and (Split-Path -Leaf $resolved) -like 'tepes-release-*') {
            Remove-Item -LiteralPath $resolved -Recurse -Force
        }
    }
}
