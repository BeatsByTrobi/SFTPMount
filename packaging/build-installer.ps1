# Builds the DiskMount SFTP setup (app + bundled WinFsp) with Inno Setup 6.
#
#   pwsh packaging/build-installer.ps1 -Version 0.1.2 -Exe target/release/diskmountsftp.exe -OutDir dist
#
# Downloads the pinned WinFsp MSI and checks its SHA256 before bundling it.
# Prints the path of the setup .exe it wrote.

param(
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $OutDir
)
$ErrorActionPreference = 'Stop'

# The bundled WinFsp release. To update: change all three, taking the hash from
# the "BUILD HASHES (SHA256)" section of https://github.com/winfsp/winfsp/releases.
$WinFspTag = 'v2.2'
$WinFspMsiName = 'winfsp-2.2.26323.msi'
$WinFspSha256 = '36CE01F9EEDBBE6842B7FB4BEDC79D7D4F71983E8ACEB6877B46A07B331C7E19'

$repo = (Resolve-Path "$PSScriptRoot/..").Path
$Exe = (Resolve-Path $Exe).Path
New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path

$cache = Join-Path ([IO.Path]::GetTempPath()) 'diskmountsftp-installer'
New-Item -ItemType Directory -Force $cache | Out-Null
$msi = Join-Path $cache $WinFspMsiName
if (-not (Test-Path $msi)) {
    $url = "https://github.com/winfsp/winfsp/releases/download/$WinFspTag/$WinFspMsiName"
    Write-Host "Downloading $url"
    Invoke-WebRequest -Uri $url -OutFile "$msi.part"
    Move-Item -Force "$msi.part" $msi
}
$hash = (Get-FileHash $msi -Algorithm SHA256).Hash
if ($hash -ne $WinFspSha256) {
    Remove-Item -Force $msi
    throw "WinFsp MSI checksum mismatch: expected $WinFspSha256, got $hash"
}
Write-Host "WinFsp MSI verified: $WinFspMsiName ($hash)"

# Inno Setup 6: use an installed copy, or install it with Chocolatey (on GitHub runners).
$iscc = @(
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) {
    Write-Host 'Inno Setup not found; installing it with Chocolatey'
    choco install innosetup -y --no-progress | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "choco install innosetup failed ($LASTEXITCODE)" }
    $iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
}

& $iscc /Qp `
    "/DAppVersion=$Version" `
    "/DAppExe=$Exe" `
    "/DWinFspMsi=$msi" `
    "/DRepoDir=$repo" `
    "/DOutputDir=$OutDir" `
    (Join-Path $repo 'packaging/installer.iss') | Out-Host
if ($LASTEXITCODE -ne 0) { throw "ISCC failed ($LASTEXITCODE)" }

$setup = Join-Path $OutDir "DiskMountSFTP-$Version-setup-windows-x64.exe"
if (-not (Test-Path $setup)) { throw "Setup not found at $setup" }
Write-Output $setup
