; LRGEX Restore - Inno Setup installer
; Dual-mode install (per-user via /CURRENTUSER for WinGet, machine-wide via /ALLUSERS for Chocolatey).
; Creates Desktop + Start Menu shortcuts and adds install dir to PATH immediately at install time.
; Never touches the user's cloud backup folder (LRGEX-saves) on uninstall.
;
; TO COMPILE: ISCC.exe /DMyAppVersion=1.8.0 installer\lrgex-restore.iss

#ifndef MyAppVersion
  #define MyAppVersion "1.8.0"
#endif
#define MyAppName      "LRGEX Restore"
#define MyAppPublisher "LRGEX"
#define MyAppURL       "https://github.com/LRGEX/Restore"
#define MyAppExeName   "LRGEXRestore.exe"

[Setup]
AppId={#MyAppName}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}
VersionInfoVersion={#MyAppVersion}.0
DefaultDirName={autopf}\{#MyAppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
Compression=lzma2
SolidCompression=yes
OutputBaseFilename=LRGEXRestore-Setup
OutputDir=..\target\installer
CloseApplications=force
RestartApplications=no
ChangesEnvironment=yes
SetupIconFile=..\assets\app-icon.ico

[Files]
Source: "..\target\release\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
; The lr command: a small text file that starts the app next to it
Source: "..\assets\lr.cmd"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
; Created unconditionally (including /VERYSILENT for WinGet and Chocolatey)
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; WorkingDir: "{app}"

[Code]
const
  WM_SETTINGCHANGE = $001A;

procedure SendMessageTimeoutA(hwnd: Longint; msg: Longint; wParam: Longint; lParam: AnsiString; fuFlags: Longint; uTimeout: Longint; var lpdwResult: Longint);
external 'SendMessageTimeoutA@user32.dll stdcall';

procedure BroadcastEnvironmentChange();
var
  Res: Longint;
begin
  SendMessageTimeoutA(HWND_BROADCAST, WM_SETTINGCHANGE, 0, 'Environment', 0, 5000, Res);
end;

procedure AddAppToPath();
var
  CurrentPath: string;
  AppDir: string;
  PathRoot: LongInt;
  PathKey: string;
begin
  AppDir := ExpandConstant('{app}');
  if IsAdminInstallMode() then begin
    PathRoot := HKEY_LOCAL_MACHINE;
    PathKey := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  end else begin
    PathRoot := HKEY_CURRENT_USER;
    PathKey := 'Environment';
  end;

  if not RegQueryStringValue(PathRoot, PathKey, 'Path', CurrentPath) then begin
    RegWriteExpandStringValue(PathRoot, PathKey, 'Path', AppDir);
    exit;
  end;
  if Pos(';' + UpperCase(AppDir) + ';', ';' + UpperCase(CurrentPath) + ';') > 0 then
    exit;
  if (CurrentPath <> '') and (CurrentPath[Length(CurrentPath)] <> ';') then
    CurrentPath := CurrentPath + ';';
  RegWriteExpandStringValue(PathRoot, PathKey, 'Path', CurrentPath + AppDir);
end;

procedure RemoveAppFromPath();
var
  CurrentPath: string;
  AppDir: string;
  NewPath: string;
  Found: Boolean;
  PathRoot: LongInt;
  PathKey: string;
begin
  AppDir := ExpandConstant('{app}');
  if IsAdminInstallMode() then begin
    PathRoot := HKEY_LOCAL_MACHINE;
    PathKey := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';
  end else begin
    PathRoot := HKEY_CURRENT_USER;
    PathKey := 'Environment';
  end;

  if not RegQueryStringValue(PathRoot, PathKey, 'Path', CurrentPath) then
    exit;
  NewPath := '';
  Found := False;
  CurrentPath := CurrentPath + ';';
  while Pos(';', CurrentPath) > 0 do begin
    if UpperCase(Copy(CurrentPath, 1, Pos(';', CurrentPath) - 1)) = UpperCase(AppDir) then
      Found := True
    else if Copy(CurrentPath, 1, Pos(';', CurrentPath) - 1) <> '' then begin
      if NewPath <> '' then
        NewPath := NewPath + ';';
      NewPath := NewPath + Copy(CurrentPath, 1, Pos(';', CurrentPath) - 1);
    end;
    Delete(CurrentPath, 1, Pos(';', CurrentPath));
  end;
  if not Found then exit;
  if NewPath = '' then
    RegDeleteValue(PathRoot, PathKey, 'Path')
  else
    RegWriteExpandStringValue(PathRoot, PathKey, 'Path', NewPath);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then begin
    AddAppToPath();
    BroadcastEnvironmentChange();
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then begin
    RemoveAppFromPath();
    RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'Software\Classes\AppUserModelId\LRGEX.Restore');
    RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'Software\Classes\lrgex-restore');
    BroadcastEnvironmentChange();
  end;
end;

[UninstallDelete]
Type: filesandordirs; Name: "{app}"
; The list of games that the app downloaded, notification icon, and per-PC health/sync state
Type: files; Name: "{localappdata}\LRGEX\Restore\games-list.zst"
Type: files; Name: "{localappdata}\LRGEX\Restore\app-icon.png"
Type: files; Name: "{localappdata}\LRGEX\Restore\problem-state-*.json"
Type: files; Name: "{localappdata}\LRGEX\Restore\last-sync-*"
Type: files; Name: "{localappdata}\LRGEX\Restore\old-backups-*.json"
Type: files; Name: "{localappdata}\LRGEX\Restore\connected-home-id"
Type: dirifempty; Name: "{localappdata}\LRGEX\Restore"
Type: dirifempty; Name: "{localappdata}\LRGEX"
