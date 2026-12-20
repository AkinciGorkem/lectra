[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Tag,
    [Parameter(Mandatory)][string]$Version,
    [switch]$Public,
    [string]$NsisDir,
    [string]$FeedPath,
    [string]$Repository = 'AkinciGorkem/lectra'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$canonical = '\A(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\z'
$config = Get-Content -LiteralPath (Join-Path $PSScriptRoot '../src-tauri/tauri.conf.json') -Raw | ConvertFrom-Json
if ($Version -cnotmatch $canonical -or $Version -cne $config.version -or $Tag -cne "v$Version") {
    throw 'Release tag must be canonical v<major>.<minor>.<patch> and match the Tauri version.'
}
if ($Repository -notmatch '\A[A-Za-z0-9-]+/[A-Za-z0-9_.-]+\z') {
    throw 'Repository must be an owner/name pair.'
}

$hasKey = -not [string]::IsNullOrWhiteSpace($env:TAURI_SIGNING_PRIVATE_KEY)
$hasPassword = -not [string]::IsNullOrWhiteSpace($env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD)
if ($hasKey -ne $hasPassword -or ($Public -and -not $hasKey)) {
    throw 'Signed releases require both TAURI_SIGNING_PRIVATE_KEY and TAURI_SIGNING_PRIVATE_KEY_PASSWORD; only manual drafts may be unsigned.'
}

$installer = $null
$installerUrl = $null
$sigFile = $null
if ($NsisDir) {
    $installerPattern = '\A.+_' + [regex]::Escape($Version) + '_x64(?:-[A-Za-z0-9]+)*-setup\.exe\z'
    $installers = @(Get-ChildItem -LiteralPath $NsisDir -File -Filter '*-setup.exe' |
        Where-Object { $_.Name -cmatch $installerPattern })
    if ($installers.Count -ne 1 -or $installers[0].Length -eq 0) {
        throw "Expected exactly one nonempty version $Version x64 NSIS installer in $NsisDir."
    }
    $installer = $installers[0]
    $installerName = [uri]::EscapeDataString($installer.Name)
    $installerUrl = "https://github.com/$Repository/releases/download/$Tag/$installerName"
    if ($hasKey) {
        $sigFile = Get-Item -LiteralPath "$($installer.FullName).sig"
        if ($sigFile.PSIsContainer -or [string]::IsNullOrWhiteSpace((Get-Content -LiteralPath $sigFile.FullName -Raw))) {
            throw 'Signed release is missing a nonempty NSIS signature.'
        }
    }
}

if ($PSBoundParameters.ContainsKey('FeedPath')) {
    if (-not $hasKey -or -not $installer -or -not $FeedPath) {
        throw 'Feed validation requires signing credentials, an NSIS directory and a feed path.'
    }
    try {
        $feed = Get-Content -LiteralPath $FeedPath -Raw | ConvertFrom-Json -AsHashtable
    }
    catch {
        throw 'Could not read latest.json as JSON.'
    }
    if ($feed -isnot [System.Collections.IDictionary] -or $feed['version'] -isnot [string] -or $feed['version'] -cne $Version) {
        throw 'latest.json version does not match the Tauri version.'
    }
    $platforms = $feed['platforms']
    $windows = if ($platforms -is [System.Collections.IDictionary]) { $platforms['windows-x86_64'] }
    if ($windows -isnot [System.Collections.IDictionary] -or $windows['url'] -isnot [string] -or
        $windows['url'] -cne $installerUrl) {
        throw 'latest.json windows-x86_64 URL does not point to this release installer.'
    }
    if ($windows['signature'] -isnot [string] -or
        $windows['signature'].Trim() -cne (Get-Content -LiteralPath $sigFile.FullName -Raw).Trim()) {
        throw 'latest.json windows-x86_64 signature does not match the NSIS signature file.'
    }
}

[pscustomobject]@{
    Tag = $Tag
    Version = $Version
    Signed = $hasKey
    Installer = $installer
    InstallerUrl = $installerUrl
    Signature = $sigFile
}
