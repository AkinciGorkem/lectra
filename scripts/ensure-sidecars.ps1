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

$script:WhisperRuntime = @{
    Revision    = 'b5907'
    ArchiveName = 'whisper-bin-x64.zip'
    ArchiveHash = 'ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b'
    ModelPath   = 'models/whisper/ggml-base.bin'
    ModelUri    = 'https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin'
    ModelLength = 147951465
    ModelHash   = '60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe'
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
    param([string]$Parent = [System.IO.Path]::GetTempPath())

    $dir = Join-Path $Parent ("lectra-sidecars-" + [System.Guid]::NewGuid().ToString('N'))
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

function Assert-WhisperCliStarts {
    param([Parameter(Mandatory)][string]$RuntimeDir)

    $cli = Join-Path $RuntimeDir 'whisper-cli.exe'
    $PSNativeCommandUseErrorActionPreference = $false
    & $cli --help *> $null
    if ($LASTEXITCODE -ne 0) {
        throw "whisper-cli.exe --help failed (exit $LASTEXITCODE)."
    }
}

function Assert-WhisperBaseModelLength {
    param([Parameter(Mandatory)][string]$ModelFile)

    $model = Get-Item -LiteralPath $ModelFile
    if ($model.PSIsContainer -or $model.Length -ne $script:WhisperRuntime.ModelLength) {
        throw "ggml-base.bin must be $($script:WhisperRuntime.ModelLength) bytes."
    }
}

function Assert-WhisperRuntime {
    param([Parameter(Mandatory)][string]$RuntimeDir)

    $pin = $script:WhisperRuntime
    $manifest = Get-Content -LiteralPath (Join-Path $RuntimeDir 'manifest.json') -Raw | ConvertFrom-Json -AsHashtable
    if ($manifest -isnot [System.Collections.IDictionary] -or
        $manifest['revision'] -cne $pin.Revision -or $manifest['archiveSha256'] -cne $pin.ArchiveHash) {
        throw "Whisper manifest does not match the pinned $($pin.Revision) archive."
    }
    $files = $manifest['files']
    if ($files -isnot [System.Collections.IDictionary] -or
        -not $files.Contains('whisper-cli.exe') -or $files[$pin.ModelPath] -cne $pin.ModelHash) {
        throw 'Whisper manifest is missing the CLI or pinned Base model.'
    }
    Assert-WhisperBaseModelLength -ModelFile (Join-Path $RuntimeDir $pin.ModelPath)

    $fileCount = 0
    $dllCount = 0
    foreach ($path in [System.IO.Directory]::EnumerateFiles($RuntimeDir, '*', 'AllDirectories')) {
        $name = [System.IO.Path]::GetRelativePath($RuntimeDir, $path).Replace('\', '/')
        if ($name -ceq 'manifest.json') {
            continue
        }
        if ($name -match '^[a-z0-9_.-]+\.dll$') {
            $dllCount++
        }
        elseif ($name -cne 'whisper-cli.exe' -and $name -cne $pin.ModelPath) {
            throw "Unexpected file in Whisper runtime: $name"
        }

        $hash = $files[$name]
        if ($hash -isnot [string] -or $hash -cnotmatch '^[0-9a-f]{64}$') {
            throw "Whisper manifest has no SHA-256 for $name."
        }
        [void](Assert-FileSha256 -FilePath $path -ExpectedHash $hash -Label $name)
        $fileCount++
    }
    if ($fileCount -ne $files.Count -or $dllCount -eq 0) {
        throw 'Whisper runtime files do not match its manifest.'
    }
    Assert-WhisperCliStarts -RuntimeDir $RuntimeDir
}

function Expand-WhisperRuntime {
    param(
        [Parameter(Mandatory)][string]$ArchivePath,
        [Parameter(Mandatory)][string]$StageDir
    )

    $pin = $script:WhisperRuntime
    [void](Assert-FileSha256 -FilePath $ArchivePath -ExpectedHash $pin.ArchiveHash -Label $pin.ArchiveName)

    $archive = [System.IO.Compression.ZipFile]::OpenRead($ArchivePath)
    try {
        $cliEntries = @($archive.Entries | Where-Object { $_.FullName -match '(?:^|[/\\])whisper-cli\.exe$' })
        if ($cliEntries.Count -ne 1 -or ($cliEntries[0].FullName -replace '\\', '/') -ne 'Release/whisper-cli.exe') {
            throw "Archive '$($pin.ArchiveName)' must contain exactly one Release/whisper-cli.exe."
        }
        $dllEntries = @($archive.Entries | Where-Object {
            ($_.FullName -replace '\\', '/') -match '^Release/[a-z0-9_.-]+\.dll$'
        })
        if ($dllEntries.Count -eq 0) {
            throw "Archive '$($pin.ArchiveName)' does not contain runtime DLLs beside whisper-cli.exe."
        }

        $files = @{}
        foreach ($entry in ($cliEntries + $dllEntries)) {
            $name = ($entry.FullName -split '[/\\]')[-1]
            if ($files.ContainsKey($name)) {
                throw "Duplicate Whisper archive filename: $name"
            }
            $path = Join-Path $StageDir $name
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $path, $false)
            $files[$name] = Get-FileSha256Lower -Path $path
        }
        return $files
    }
    finally {
        $archive.Dispose()
    }
}

function Install-WhisperCli {
    $pin = $script:WhisperRuntime
    $destDir = Join-Path $binariesDir 'whisper'
    if (-not $Force -and (Test-Path -LiteralPath $destDir)) {
        try {
            Assert-WhisperRuntime -RuntimeDir $destDir
            Write-Host "[OK] Whisper $($pin.Revision) runtime and Base model verified"
            return
        }
        catch {
            Write-Warning "Cached Whisper runtime failed verification; re-downloading: $_"
        }
    }

    $tempDir = New-TempWorkDir
    $stageDir = $null
    try {
        $zip = Join-Path $tempDir $pin.ArchiveName
        Write-Host "[..] Downloading Whisper $($pin.Revision) $($pin.ArchiveName)..."
        Invoke-DownloadFile `
            -Uri "https://github.com/ggml-org/whisper.cpp/releases/download/$($pin.Revision)/$($pin.ArchiveName)" `
            -OutFile $zip

        $stageDir = New-TempWorkDir -Parent $binariesDir
        $files = Expand-WhisperRuntime -ArchivePath $zip -StageDir $stageDir
        $model = Join-Path $stageDir $pin.ModelPath
        New-Item -ItemType Directory -Path (Split-Path -Parent $model) -Force | Out-Null
        Write-Host '[..] Downloading Whisper Base model (ggml-base.bin)...'
        Invoke-DownloadFile -Uri $pin.ModelUri -OutFile $model
        Assert-WhisperBaseModelLength -ModelFile $model
        $files[$pin.ModelPath] = Assert-FileSha256 -FilePath $model -ExpectedHash $pin.ModelHash -Label 'ggml-base.bin'
        @{
            revision      = $pin.Revision
            archiveSha256 = $pin.ArchiveHash
            files         = $files
        } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $stageDir 'manifest.json') -Encoding utf8
        Assert-WhisperCliStarts -RuntimeDir $stageDir

        # Both renames stay on the same filesystem; leave the old copy intact until promotion succeeds.
        $backupDir = "$stageDir.previous"
        $hadRuntime = Test-Path -LiteralPath $destDir
        if ($hadRuntime) {
            [System.IO.Directory]::Move($destDir, $backupDir)
        }
        try {
            [System.IO.Directory]::Move($stageDir, $destDir)
        }
        catch {
            if ($hadRuntime) {
                [System.IO.Directory]::Move($backupDir, $destDir)
            }
            throw
        }
        if ($hadRuntime) {
            Remove-Item -LiteralPath $backupDir -Recurse -Force -ErrorAction Continue
        }
        Write-Host "[OK] Whisper $($pin.Revision) runtime and Base model installed"
    }
    finally {
        if ($stageDir -and (Test-Path -LiteralPath $stageDir)) {
            Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
        }
        Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($MyInvocation.InvocationName -ne '.') {
    if ($IncludeWhisper -and $TargetTriple -ne 'x86_64-pc-windows-msvc') {
        throw 'Optional Whisper provisioning requires the x86_64-pc-windows-msvc target.'
    }
    New-Item -ItemType Directory -Path $binariesDir -Force | Out-Null
    Install-YtDlp
    Install-Ffmpeg
    if ($IncludeWhisper) {
        Install-WhisperCli
    }
}
