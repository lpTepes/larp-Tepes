<#
.SYNOPSIS
Downloads and verifies the upscaler runtimes larp-Tepes can use, from their publishers.
.DESCRIPTION
Puts NVIDIA DLSS (super resolution, ray reconstruction, frame generation) in libs\dlss and AMD
FidelityFX (FSR) in libs\fsr, the folders options.ini names (dlss_dir, fsr_dir). Every file is checked
against a pinned SHA-256 (and the publisher's Authenticode signature) before it is kept; nothing
unverified is written. A file that is already there and verified is left alone.
Adapted from the downloader of the VODKA build (GPL-3.0-or-later).
.PARAMETER Destination
The folder holding options.ini (libs\ goes under it). Defaults to the parent of the scripts folder.
.PARAMETER Components
DLSS, DLSSRR, DLSSFG and FSR by default. DLSS needs an NVIDIA RTX card; FSR works on any card.
.EXAMPLE
.\scripts\get-runtimes.ps1
.EXAMPLE
.\scripts\get-runtimes.ps1 -Components DLSS,DLSSRR -WhatIf
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [string]$Destination,
    [ValidateSet('DLSS', 'DLSSRR', 'DLSSFG', 'FSR')]
    [string[]]$Components = @('DLSS', 'DLSSRR', 'DLSSFG', 'FSR'),
    [switch]$Help
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if ($Help) {
    Get-Help $PSCommandPath -Detailed
    return
}

function New-RuntimeFile {
    param([string]$Name, [string]$Sha256, [string]$Source = $Name)

    @{ Name = $Name; Sha256 = $Sha256; Source = $Source }
}

$dlss = 'https://github.com/NVIDIA/DLSS/raw/9981c6350dc58c0ce21f024fd65e31e851c31689'
$fsr = 'https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/raw/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX'
$runtimes = @{
    DLSS = @{
        Label = 'NVIDIA DLSS 310.9.16'
        Folder = 'libs\dlss'
        Signer = 'NVIDIA Corporation'
        Base = $dlss
        Files = @(
            (New-RuntimeFile 'nvngx_dlss.dll' 'D00B5B0AB29C3CA101B70C3A5ECB3A01B7EF33766A3383A28A18623083E6123E' 'lib/Windows_x86_64/rel/nvngx_dlss.dll')
            (New-RuntimeFile 'LICENSE.txt' 'D4216E39EBEF5F9B50A6712EBB37BEEB5379862A67733A9999C651F21592AAF0')
        )
    }
    DLSSRR = @{
        Label = 'NVIDIA DLSS Ray Reconstruction 310.9.16'
        Folder = 'libs\dlss'
        Signer = 'NVIDIA Corporation'
        Base = "$dlss/lib/Windows_x86_64/rel"
        Files = @(
            (New-RuntimeFile 'nvngx_dlssd.dll' 'b49435ae346f227feafe7bbe937d88277ea0ee7323975ec06488f377fdb46cee')
        )
    }
    DLSSFG = @{
        Label = 'NVIDIA DLSS Frame Generation (from NVIDIA Streamline 2.14.16)'
        Folder = 'libs\dlss'
        Signer = 'NVIDIA Corporation'
        Archive = 'https://github.com/NVIDIA-RTX/Streamline/releases/download/v2.14.16/streamline-sdk-v2.14.16.zip'
        ArchiveSha256 = '32041E51DB0CAB709A271B72A352281B690C2ABBD669A827809401A5DD23956B'
        Files = @(
            (New-RuntimeFile 'nvngx_dlssg.dll' '8D59D49B36410DD6B62FEF2503A5871D347415BD85D943FA0848563A95DD50C7' 'bin/x64/nvngx_dlssg.dll')
        )
    }
    FSR = @{
        Label = 'AMD FidelityFX SDK 2.4.0'
        Folder = 'libs\fsr'
        Signer = 'Advanced Micro Devices'
        Base = $fsr
        Files = @(
            (New-RuntimeFile 'amd_fidelityfx_loader_dx12.dll' 'E2191D3C0828BE45EB8AFFD4E3EC0378F2293ADC345B772A7170EDCF3B021ECB' 'signedbin/amd_fidelityfx_loader_dx12.dll')
            (New-RuntimeFile 'amd_fidelityfx_upscaler_dx12.dll' 'AAD4FCCCCB29084A655F9A4F9F613BD22C8C03FB4A0F8840148CC6543B4CCACE' 'signedbin/amd_fidelityfx_upscaler_dx12.dll')
            (New-RuntimeFile 'amd_fidelityfx_framegeneration_dx12.dll' 'E6843252F58B0341A0D80F6A20BC0D840643EE95BC48C22CAC08745344577BB6' 'signedbin/amd_fidelityfx_framegeneration_dx12.dll')
            (New-RuntimeFile 'LICENSE.md' '32357259B965D6A8001E9E508BA60EDA6034027C5923A7D226FFBAFF813C2BFB' 'docs/license.md')
        )
    }
}

function Get-VerificationError {
    param([string]$Path, [string]$Sha256, [string]$Signer)

    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return 'file is missing' }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash
    if ($actual -ne $Sha256) { return "SHA-256 is $actual, expected $Sha256" }
    if ($Signer -and [IO.Path]::GetExtension($Path) -eq '.dll') {
        $signature = Get-AuthenticodeSignature -LiteralPath $Path
        if ($signature.Status -ne 'Valid' -or
            $signature.SignerCertificate.Subject -notmatch ('^CN=' + [regex]::Escape($Signer) + '(,|$)')) {
            return "expected a valid Authenticode signature from $Signer (status: $($signature.Status))"
        }
    }
}

function Save-UpstreamFile {
    param([string]$Uri, [string]$Path)

    if ($curl) {
        & $curl.Source --location --fail --silent --show-error --retry 2 --proto '=https' --proto-redir '=https' --output $Path $Uri
        if ($LASTEXITCODE -ne 0) { throw "Download failed for '$Uri' (curl exit $LASTEXITCODE)." }
    } else {
        Invoke-WebRequest -Uri $Uri -OutFile $Path -UseBasicParsing
    }
}

if (-not $Destination) { $Destination = Split-Path -Parent (Split-Path -Parent $PSCommandPath) }
$Destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)
# PATH can hold more than one curl.exe (Windows' own and Git's): take the first.
$curl = Get-Command curl.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
$previousTls = [Net.ServicePointManager]::SecurityProtocol
try {
    [Net.ServicePointManager]::SecurityProtocol = $previousTls -bor [Net.SecurityProtocolType]::Tls12
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    foreach ($component in ($Components | Select-Object -Unique)) {
        $runtime = $runtimes[$component]
        $folder = Join-Path $Destination $runtime.Folder
        $missing = @($runtime.Files | Where-Object {
            Get-VerificationError (Join-Path $folder $_.Name) $_.Sha256 $runtime.Signer
        })
        if ($missing.Count -eq 0) {
            Write-Host "$($runtime.Label) is already verified in '$folder'."
            continue
        }
        if (-not $PSCmdlet.ShouldProcess($folder, "Download and verify $($runtime.Label)")) { continue }

        $tempRoot = (Resolve-Path -LiteralPath ([IO.Path]::GetTempPath())).Path
        $stage = Join-Path $tempRoot ('tepes-runtimes-' + [guid]::NewGuid().ToString('N'))
        $zip = $null
        try {
            New-Item -ItemType Directory -Path $stage | Out-Null
            Write-Host "Downloading $($runtime.Label)..."
            if ($runtime.Archive) {
                $archive = Join-Path $stage 'archive.part'
                Save-UpstreamFile $runtime.Archive $archive
                $problem = Get-VerificationError $archive $runtime.ArchiveSha256
                if ($problem) { throw "$($runtime.Label) archive failed verification: $problem." }
                $zip = [IO.Compression.ZipFile]::OpenRead($archive)
            }

            foreach ($file in $missing) {
                $stagedFile = Join-Path $stage $file.Name
                [IO.Directory]::CreateDirectory((Split-Path -Parent $stagedFile)) | Out-Null
                if ($zip) {
                    $entry = $zip.GetEntry($file.Source)
                    if (-not $entry) { throw "The archive does not contain '$($file.Source)'." }
                    [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $stagedFile)
                } else {
                    Save-UpstreamFile "$($runtime.Base)/$($file.Source)" $stagedFile
                }
                $problem = Get-VerificationError $stagedFile $file.Sha256 $runtime.Signer
                if ($problem) { throw "$($file.Name) failed verification: $problem." }
            }

            foreach ($file in $missing) {
                $target = Join-Path $folder $file.Name
                [IO.Directory]::CreateDirectory((Split-Path -Parent $target)) | Out-Null
                $part = "$target.$([guid]::NewGuid().ToString('N')).part"
                try {
                    [IO.File]::Copy((Join-Path $stage $file.Name), $part)
                    if ([IO.File]::Exists($target)) {
                        [IO.File]::Replace($part, $target, [NullString]::Value)
                    } else {
                        [IO.File]::Move($part, $target)
                    }
                } finally {
                    [IO.File]::Delete($part)
                }
            }
            Write-Host "Verified runtime files are in '$folder'."
        } finally {
            if ($zip) { $zip.Dispose() }
            if ([IO.Directory]::Exists($stage)) {
                $resolvedStage = (Resolve-Path -LiteralPath $stage).Path
                $resolvedParent = Split-Path -Parent $resolvedStage
                $separator = [IO.Path]::DirectorySeparatorChar
                if ($resolvedStage -eq $stage -and $resolvedParent.TrimEnd($separator) -eq $tempRoot.TrimEnd($separator)) {
                    Remove-Item -LiteralPath $resolvedStage -Recurse -Force -Confirm:$false
                }
            }
        }
    }
} finally {
    [Net.ServicePointManager]::SecurityProtocol = $previousTls
}
