param(
    [Parameter(Mandatory)][string]$Tag,
    [string]$Token,
    [Parameter(Mandatory)][string]$Repo,          # e.g. KerkenezTicket
    [Parameter(Mandatory)][string]$PackageName,   # e.g. Ticket  -> KerkenezDev.Ticket
    [string]$AssetPattern = "*.zip",
    [string]$NestedExe = "$Repo.exe",
    [string]$Description = ""
)

$ErrorActionPreference = "Stop"
$version = $Tag.TrimStart('v','V')
$id = "KerkenezDev.$PackageName"
$manifestDir = "manifests/k/KerkenezDev/$PackageName/$version"
New-Item -ItemType Directory -Path $manifestDir -Force | Out-Null

$headers = @{ "User-Agent" = "kerkenez-winget" }
if ($env:GH_TOKEN) { $headers["Authorization"] = "Bearer $env:GH_TOKEN" }
$release = Invoke-RestMethod "https://api.github.com/repos/KerkenezDev/$Repo/releases/tags/$Tag" -Headers $headers
$asset = $release.assets | Where-Object { $_.name -like $AssetPattern } | Select-Object -First 1
if (-not $asset) { throw "No release asset matching '$AssetPattern' in $Repo $Tag" }
$downloadUrl = $asset.browser_download_url
Write-Host "Using asset: $($asset.name)"

$file = Join-Path $env:TEMP $asset.name
Invoke-WebRequest -Uri $downloadUrl -OutFile $file
$sha256 = (Get-FileHash -Path $file -Algorithm SHA256).Hash

if (-not $Description) {
    $repoInfo = Invoke-RestMethod "https://api.github.com/repos/KerkenezDev/$Repo" -Headers $headers
    $Description = $repoInfo.description
}
if (-not $Description) { $Description = "Kerkenez $PackageName - part of the Kerkenez suite of local-first Windows apps." }
$short = if ($Description.Length -gt 200) { $Description.Substring(0,197) + "..." } else { $Description }
$short = $short -replace '"', "'"
$longIndented = "  " + ($Description -replace "`r?`n", "`n  ")

if ($asset.name -like "*.zip") {
    $typeBlock = @"
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
  - RelativeFilePath: $NestedExe
    PortableCommandAlias: $Repo
"@
} else {
    $typeBlock = "InstallerType: portable"
}

$versionYaml = @"
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.version.1.6.0.schema.json
PackageIdentifier: $id
PackageVersion: $version
DefaultLocale: en-US
ManifestType: version
ManifestVersion: 1.6.0
"@

$cmd = if ($asset.name -like "*.zip") { "" } else { "Commands:`n  - $Repo`n" }
$installerYaml = @"
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.installer.1.6.0.schema.json
PackageIdentifier: $id
PackageVersion: $version
$typeBlock
${cmd}ReleaseDate: $(([datetime]$release.published_at).ToString('yyyy-MM-dd'))
Dependencies:
  PackageDependencies:
    - PackageIdentifier: Microsoft.DotNet.DesktopRuntime.10
Installers:
  - Architecture: x64
    InstallerUrl: $downloadUrl
    InstallerSha256: $sha256
ManifestType: installer
ManifestVersion: 1.6.0
"@
if ($asset.name -like "*.zip") { $installerYaml = $installerYaml -replace "(?m)^(    PortableCommandAlias: .*)$", "`$1`nCommands:`n  - $Repo" }

$localeYaml = @"
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.defaultLocale.1.6.0.schema.json
PackageIdentifier: $id
PackageVersion: $version
PackageLocale: en-US
Publisher: KerkenezDev
PublisherUrl: https://github.com/KerkenezDev
PublisherSupportUrl: https://github.com/KerkenezDev/$Repo/issues
PackageName: Kerkenez $PackageName
PackageUrl: https://github.com/KerkenezDev/$Repo
License: MIT
LicenseUrl: https://github.com/KerkenezDev/$Repo/blob/main/LICENSE
Copyright: Copyright (c) 2026 KerkenezDev
ShortDescription: "$short"
Description: |-
$longIndented
Moniker: $($Repo.ToLower())
Tags:
  - kerkenez
  - windows
ReleaseNotesUrl: https://github.com/KerkenezDev/$Repo/releases/tag/$Tag
ManifestType: defaultLocale
ManifestVersion: 1.6.0
"@

Set-Content -Path "$manifestDir/$id.yaml" -Value $versionYaml -Encoding utf8
Set-Content -Path "$manifestDir/$id.installer.yaml" -Value $installerYaml -Encoding utf8
Set-Content -Path "$manifestDir/$id.locale.en-US.yaml" -Value $localeYaml -Encoding utf8

winget validate --manifest $manifestDir
if ($LASTEXITCODE -ne 0) { throw "winget validate failed" }

if ($Token) {
    wingetcreate submit $manifestDir --token $Token
} else {
    Write-Host "No token provided; manifests validated only."
}
