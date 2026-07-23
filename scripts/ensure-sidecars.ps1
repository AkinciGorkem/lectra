[CmdletBinding()]
param(
    [switch]$Force,
    [switch]$IncludeWhisper,
    [string]$TargetTriple = 'x86_64-pc-windows-msvc'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

Add-Type -AssemblyName System.IO.Compression.FileSystem

$repoRoot = Split-Path -Parent $PSScriptRoot
$binariesDir = Join-Path $repoRoot 'src-tauri\binaries'
if (-not (Test-Path -LiteralPath $binariesDir)) {
    New-Item -ItemType Directory -Path $binariesDir -Force | Out-Null
}

$script:GitHubHeaders = @{
    'User-Agent' = 'Lectra-Sidecar-Provisioner/1.0'
    'Accept'     = 'application/vnd.github+json'
}
if ($env:GITHUB_TOKEN) {
    $script:GitHubHeaders['Authorization'] = "Bearer $($env:GITHUB_TOKEN)"
}

function Get-FileSha256Lower {
    param([Parameter(Mandatory)][string]$Path)
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Write-Sha256File {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][string]$Hash
    )
    $utf8NoBom = [System.Text.UTF8Encoding]::new($false)
    [System.IO.File]::WriteAllText($Path, "$($Hash.ToLowerInvariant())`n", $utf8NoBom)
}

function Verify-CachedBinary {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$BinaryPath
    )
    if ($Force) {
        return $false
    }
    $shaPath = "$BinaryPath.sha256"
    if (-not (Test-Path -LiteralPath $BinaryPath) -or -not (Test-Path -LiteralPath $shaPath)) {
        return $false
    }

    $expected = (Get-Content -LiteralPath $shaPath -Raw).Trim().ToLowerInvariant()
    if ($expected -notmatch '^[0-9a-f]{64}$') {
        return $false
    }

    $actual = Get-FileSha256Lower -Path $BinaryPath
    if ($actual -eq $expected) {
        Write-Host "[OK] $Name verified (sha256: $actual)"
        return $true
    }

    Write-Warning "$Name cached binary failed SHA-256 verification; re-downloading."
    return $false
}

function Get-ExpectedChecksum {
    param(
        [Parameter(Mandatory)][string]$ChecksumsContent,
        [Parameter(Mandatory)][string]$AssetName
    )
    foreach ($line in ($ChecksumsContent -split '\r?\n')) {
        if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(?:\./)?(.+?)\s*$') {
            if ($Matches[2] -eq $AssetName) {
                return $Matches[1].ToLowerInvariant()
            }
        }
    }
    throw "Could not find SHA-256 checksum entry for '$AssetName'."
}

function Assert-FileSha256 {
    param(
        [Parameter(Mandatory)][string]$FilePath,
        [Parameter(Mandatory)][string]$ExpectedHash,
        [Parameter(Mandatory)][string]$Label
    )
    $actual = Get-FileSha256Lower -Path $FilePath
    if ($actual -ne $ExpectedHash.ToLowerInvariant()) {
        throw "SHA-256 mismatch for ${Label}: expected $ExpectedHash, got $actual"
    }
    return $actual
}

function Invoke-DownloadFile {
    param(
        [Parameter(Mandatory)][string]$Uri,
        [Parameter(Mandatory)][string]$OutFile
    )
    Invoke-WebRequest -Uri $Uri -OutFile $OutFile -Headers @{ 'User-Agent' = 'Lectra-Sidecar-Provisioner/1.0' } -UseBasicParsing
}

function New-TempWorkDir {
    $dir = Join-Path ([System.IO.Path]::GetTempPath()) ("lectra-sidecars-" + [System.Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    return $dir
}

function Install-YtDlp {
    $destPath = Join-Path $binariesDir "yt-dlp-$TargetTriple.exe"
    if (Verify-CachedBinary -Name 'yt-dlp' -BinaryPath $destPath) {
        return
    }

    Write-Host '[..] Fetching latest yt-dlp release metadata...'
    $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest' -Headers $script:GitHubHeaders
    $exeAsset = $release.assets | Where-Object { $_.name -eq 'yt-dlp.exe' } | Select-Object -First 1
    $sumsAsset = $release.assets | Where-Object { $_.name -eq 'SHA2-256SUMS' } | Select-Object -First 1
    if (-not $exeAsset -or -not $sumsAsset) {
        throw 'yt-dlp latest release is missing yt-dlp.exe or SHA2-256SUMS.'
    }

    $tempDir = New-TempWorkDir
    try {
        $sumsPath = Join-Path $tempDir 'SHA2-256SUMS'
        $tempExe = Join-Path $tempDir 'yt-dlp.exe'

        Invoke-DownloadFile -Uri $sumsAsset.browser_download_url -OutFile $sumsPath
        $expectedHash = Get-ExpectedChecksum -ChecksumsContent (Get-Content -LiteralPath $sumsPath -Raw) -AssetName 'yt-dlp.exe'

        Write-Host '[..] Downloading yt-dlp.exe...'
        Invoke-DownloadFile -Uri $exeAsset.browser_download_url -OutFile $tempExe
        $verifiedHash = Assert-FileSha256 -FilePath $tempExe -ExpectedHash $expectedHash -Label 'yt-dlp.exe'

        Move-Item -LiteralPath $tempExe -Destination $destPath -Force
        Write-Sha256File -Path "$destPath.sha256" -Hash $verifiedHash
        Write-Host "[OK] yt-dlp installed (sha256: $verifiedHash)"
    }
    finally {
        Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Install-Ffmpeg {
    $destPath = Join-Path $binariesDir "ffmpeg-$TargetTriple.exe"
    if (Verify-CachedBinary -Name 'ffmpeg' -BinaryPath $destPath) {
        return
    }

    Write-Host '[..] Fetching latest BtbN FFmpeg release metadata...'
    $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/BtbN/FFmpeg-Builds/releases/latest' -Headers $script:GitHubHeaders
    $sumsAsset = $release.assets | Where-Object { $_.name -eq 'checksums.sha256' } | Select-Object -First 1
    $zipAsset = $release.assets | Where-Object { $_.name -eq 'ffmpeg-master-latest-win64-gpl.zip' } | Select-Object -First 1
    if (-not $zipAsset) {
        $zipAsset = $release.assets | Where-Object {
            $_.name -match '^ffmpeg-.*-win64-gpl\.zip$' -and $_.name -notmatch 'shared'
        } | Select-Object -First 1
    }
    if (-not $zipAsset -or -not $sumsAsset) {
        throw 'BtbN FFmpeg latest release is missing win64-gpl.zip or checksums.sha256.'
    }

    $tempDir = New-TempWorkDir
    try {
        $sumsPath = Join-Path $tempDir 'checksums.sha256'
        $tempZip = Join-Path $tempDir $zipAsset.name
        $tempExe = Join-Path $tempDir 'ffmpeg.exe'

        Invoke-DownloadFile -Uri $sumsAsset.browser_download_url -OutFile $sumsPath
        $expectedZipHash = Get-ExpectedChecksum -ChecksumsContent (Get-Content -LiteralPath $sumsPath -Raw) -AssetName $zipAsset.name

        Write-Host "[..] Downloading $($zipAsset.name)..."
        Invoke-DownloadFile -Uri $zipAsset.browser_download_url -OutFile $tempZip
        [void](Assert-FileSha256 -FilePath $tempZip -ExpectedHash $expectedZipHash -Label $zipAsset.name)

        $archive = [System.IO.Compression.ZipFile]::OpenRead($tempZip)
        try {
            $entry = $archive.Entries | Where-Object {
                ($_.FullName -replace '\\', '/') -match '(?i)(?:^|/)bin/ffmpeg\.exe$'
            } | Select-Object -First 1
            if (-not $entry) {
                throw "Archive '$($zipAsset.name)' does not contain bin/ffmpeg.exe."
            }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $tempExe, $true)
        }
        finally {
            $archive.Dispose()
        }

        $exeHash = Get-FileSha256Lower -Path $tempExe
        Move-Item -LiteralPath $tempExe -Destination $destPath -Force
        Write-Sha256File -Path "$destPath.sha256" -Hash $exeHash
        Write-Host "[OK] ffmpeg installed (sha256: $exeHash)"
    }
    finally {
        Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Install-WhisperCli {
    $destPath = Join-Path $binariesDir "whisper-cli-$TargetTriple.exe"
    if (Verify-CachedBinary -Name 'whisper-cli' -BinaryPath $destPath) {
        return
    }

    Write-Host '[..] Fetching latest whisper.cpp release metadata...'
    $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/ggml-org/whisper.cpp/releases/latest' -Headers $script:GitHubHeaders
    $zipAsset = $release.assets | Where-Object { $_.name -eq 'whisper-bin-x64.zip' } | Select-Object -First 1
    if (-not $zipAsset) {
        throw 'whisper.cpp latest release is missing whisper-bin-x64.zip.'
    }

    $tempDir = New-TempWorkDir
    try {
        $tempZip = Join-Path $tempDir $zipAsset.name
        $tempExe = Join-Path $tempDir 'whisper-cli.exe'

        Write-Host "[..] Downloading $($zipAsset.name)..."
        Invoke-DownloadFile -Uri $zipAsset.browser_download_url -OutFile $tempZip

        $digestProp = $zipAsset.PSObject.Properties['digest']
        if ($digestProp -and $digestProp.Value -and ($digestProp.Value -match '^sha256:([0-9a-fA-F]{64})$')) {
            [void](Assert-FileSha256 -FilePath $tempZip -ExpectedHash $Matches[1] -Label $zipAsset.name)
        }

        $archive = [System.IO.Compression.ZipFile]::OpenRead($tempZip)
        try {
            $entry = $archive.Entries | Where-Object {
                ($_.FullName -replace '\\', '/') -match '(?i)(?:^|/)whisper-cli\.exe$'
            } | Select-Object -First 1
            if (-not $entry) {
                $entry = $archive.Entries | Where-Object {
                    ($_.FullName -replace '\\', '/') -match '(?i)(?:^|/)main\.exe$'
                } | Select-Object -First 1
            }
            if (-not $entry) {
                throw "Archive '$($zipAsset.name)' does not contain whisper-cli.exe or main.exe."
            }
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $tempExe, $true)
        }
        finally {
            $archive.Dispose()
        }

        $exeHash = Get-FileSha256Lower -Path $tempExe
        Move-Item -LiteralPath $tempExe -Destination $destPath -Force
        Write-Sha256File -Path "$destPath.sha256" -Hash $exeHash
        Write-Host "[OK] whisper-cli installed (sha256: $exeHash)"
    }
    finally {
        Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Install-YtDlp
Install-Ffmpeg
if ($IncludeWhisper) {
    Install-WhisperCli
}
