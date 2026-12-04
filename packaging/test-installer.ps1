# Installs the setup silently and checks the result (used in CI, which runs as admin):
#   - the setup exits with 0,
#   - the app is installed,
#   - WinFsp is installed,
#   - the installed app can load WinFsp (diskmountsftp.exe --check-winfsp).
#
#   pwsh packaging/test-installer.ps1 -Setup dist/DiskMountSFTP-0.1.2-setup-windows-x64.exe

param([Parameter(Mandatory)] [string] $Setup)
$ErrorActionPreference = 'Stop'

$log = Join-Path ([IO.Path]::GetTempPath()) 'diskmountsftp-setup.log'
$p = Start-Process -FilePath (Resolve-Path $Setup).Path -Wait -PassThru `
    -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$log`""
if (Test-Path $log) { Get-Content $log | Select-String 'WinFsp|Exit code|error' | Out-Host }
if ($p.ExitCode -ne 0) {
    if (Test-Path $log) { Get-Content $log -Tail 40 | Out-Host }
    throw "Setup exited with code $($p.ExitCode)"
}

$app = "$env:ProgramFiles\DiskMount SFTP\diskmountsftp.exe"
if (-not (Test-Path $app)) { throw "App not installed at $app" }

$dir = (Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\WinFsp' -ErrorAction SilentlyContinue).InstallDir
if (-not $dir -or -not (Test-Path (Join-Path $dir 'bin\winfsp-x64.dll'))) {
    throw 'WinFsp is not installed after setup'
}
Write-Host "WinFsp installed in $dir"

$check = Start-Process -FilePath $app -ArgumentList '--check-winfsp' -Wait -PassThru
$appLog = "$env:APPDATA\DiskMountSFTP\diskmountsftp.log"
if (Test-Path $appLog) { Get-Content $appLog -Tail 5 | Out-Host }
if ($check.ExitCode -ne 0) { throw "The installed app could not load WinFsp (exit code $($check.ExitCode))" }
Write-Host 'Installer test passed: the app is installed and loads WinFsp.'
