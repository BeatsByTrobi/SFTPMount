; Inno Setup 6 script for the DiskMount SFTP installer.
;
; The installer contains the app and the WinFsp MSI. WinFsp is installed silently
; first, unless it is already there, so users only run one setup.
;
; Built by packaging/build-installer.ps1, which passes these defines:
;   AppVersion   e.g. 0.1.2
;   AppExe       path to the release diskmountsftp.exe
;   WinFspMsi    path to the WinFsp .msi
;   RepoDir      repository root (README and notices)
;   OutputDir    where the setup .exe is written

#ifndef AppVersion
  #error AppVersion is not defined
#endif
#define WinFspMsiName ExtractFileName(WinFspMsi)

[Setup]
AppId={{465113FA-234F-42C2-99A5-308F33588D7E}
AppName=DiskMount SFTP
AppVersion={#AppVersion}
AppVerName=DiskMount SFTP {#AppVersion}
AppPublisher=BeatsByTrobi
AppPublisherURL=https://github.com/BeatsByTrobi/SFTPMount
DefaultDirName={autopf}\DiskMount SFTP
DefaultGroupName=DiskMount SFTP
DisableProgramGroupPage=yes
; WinFsp installs a driver, which needs administrator rights.
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutputDir}
OutputBaseFilename=DiskMountSFTP-{#AppVersion}-setup-windows-x64
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\diskmountsftp.exe
UninstallDisplayName=DiskMount SFTP
; Closes a running copy (which unmounts its drives) before files are replaced.
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#AppExe}"; DestDir: "{app}"; DestName: "diskmountsftp.exe"; Flags: ignoreversion
Source: "{#RepoDir}\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#RepoDir}\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "{#RepoDir}\packaging\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
; Extracted and run from PrepareToInstall below, never copied to {app}.
Source: "{#WinFspMsi}"; Flags: dontcopy

[Icons]
Name: "{autoprograms}\DiskMount SFTP"; Filename: "{app}\diskmountsftp.exe"
Name: "{autodesktop}\DiskMount SFTP"; Filename: "{app}\diskmountsftp.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\diskmountsftp.exe"; Description: "{cm:LaunchProgram,DiskMount SFTP}"; Flags: nowait postinstall skipifsilent

[Code]
var
  WinFspNeedsRestart: Boolean;

{ True if a WinFsp installation with the 64-bit DLL is present. The WinFsp
  installer records its folder in the 32-bit registry view. }
function WinFspInstalled(): Boolean;
var
  Dir: String;
begin
  Result := False;
  if RegQueryStringValue(HKLM32, 'SOFTWARE\WinFsp', 'InstallDir', Dir) or
     RegQueryStringValue(HKLM64, 'SOFTWARE\WinFsp', 'InstallDir', Dir) then
    Result := FileExists(AddBackslash(Dir) + 'bin\winfsp-x64.dll');
end;

{ Installs the bundled WinFsp before the app's files. Returning a message
  aborts the setup, so the app is never installed without its driver. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Msi: String;
  Code: Integer;
begin
  Result := '';
  if WinFspInstalled() then
  begin
    Log('WinFsp is already installed; leaving it as is.');
    Exit;
  end;

  ExtractTemporaryFile('{#WinFspMsiName}');
  Msi := ExpandConstant('{tmp}\{#WinFspMsiName}');
  Log('Installing ' + Msi);
  if not Exec(ExpandConstant('{sys}\msiexec.exe'),
              '/i "' + Msi + '" /qn /norestart /l*v "' + ExpandConstant('{tmp}\winfsp-install.log') + '"',
              '', SW_HIDE, ewWaitUntilTerminated, Code) then
  begin
    Result := 'Could not start the WinFsp installer: ' + SysErrorMessage(Code);
    Exit;
  end;

  Log(Format('WinFsp installer exit code: %d', [Code]));
  case Code of
    0: ;
    1641, 3010: WinFspNeedsRestart := True;
  else
    Result := Format('Installing WinFsp failed (msiexec exit code %d). ' +
                     'You can install it yourself from https://winfsp.dev/rel/ and run this setup again.', [Code]);
  end;
end;

function NeedRestart(): Boolean;
begin
  Result := WinFspNeedsRestart;
end;
