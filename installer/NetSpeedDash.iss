#define MyAppName "NetSpeedDash"
#ifndef MyAppVersion
  #define MyAppVersion "1.0.1"
#endif
#ifndef StageDir
  #define StageDir "..\target\release"
#endif
#define MyAppPublisher "Jinsu J"
#define MyAppURL "https://github.com/jinsu-2005/NetSpeedDash"
#define MyAppSiteURL "https://jinsu-2005.github.io/NetSpeedDash/"
#define MyAppExeName "netspeeddash.exe"
#define MyWidgetExeName "netspeeddash-widget.exe"

[Setup]
AppId={{B4F7C9E1-32D6-4F18-9E42-9A5E8C142000}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppSiteURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={localappdata}\Programs\NetSpeedDash
DisableProgramGroupPage=yes
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=NetSpeedDash-Setup-{#MyAppVersion}
SetupIconFile=..\assets\netspeed.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
Compression=lzma2/normal
SolidCompression=no
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} Setup
VersionInfoTextVersion={#MyAppVersion}.0
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}.0
VersionInfoCopyright=Copyright (c) 2026 {#MyAppPublisher}
VersionInfoOriginalFileName=NetSpeedDash-Setup-{#MyAppVersion}.exe
WizardStyle=modern
DisableWelcomePage=no
DisableDirPage=no
DisableReadyPage=no
CloseApplications=yes
CloseApplicationsFilter={#MyAppExeName},{#MyWidgetExeName}
RestartApplications=yes
AppMutex=Local\netspeeddash_bar_single_instance_v1,Local\netspeeddash_dashboard_single_instance_v1
#ifdef USE_SIGNTOOL
SignTool=signtool
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Dirs]
Name: "{app}"; Permissions: users-modify
Name: "{app}\data"; Permissions: users-modify

[Tasks]
Name: "startmenuicon"; Description: "Create Start Menu shortcuts"; GroupDescription: "{cm:AdditionalIcons}"
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "startup"; Description: "Launch NetSpeedDash taskbar widget automatically when Windows starts"; GroupDescription: "Windows Startup:"

[Files]
Source: "{#StageDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#StageDir}\{#MyWidgetExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-brand.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\netspeed.ico"; DestDir: "{app}"; DestName: "netspeed.ico"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\NetSpeedDash"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--dashboard"; IconFilename: "{app}\netspeed.ico"; Tasks: startmenuicon
Name: "{autoprograms}\NetSpeedDash Widget"; Filename: "{app}\{#MyWidgetExeName}"; Parameters: "--bar"; IconFilename: "{app}\netspeed.ico"; Tasks: startmenuicon
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Parameters: "--dashboard"; IconFilename: "{app}\netspeed.ico"; Tasks: desktopicon

[InstallDelete]
Type: files; Name: "{autoprograms}\NetSpeedDash\NetSpeedDash Dashboard.lnk"
Type: files; Name: "{autoprograms}\NetSpeedDash\NetSpeedDash Widget.lnk"
Type: files; Name: "{autoprograms}\NetSpeedDash\Uninstall NetSpeedDash.lnk"
Type: dirifempty; Name: "{autoprograms}\NetSpeedDash"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "NetSpeedDash"; ValueData: """{app}\{#MyWidgetExeName}"" --bar"; Flags: uninsdeletevalue; Tasks: startup
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "NetSpeedMonitor"; Flags: deletevalue
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueName: "NetMasterNetPulse"; Flags: deletevalue

[Run]
Filename: "{app}\{#MyAppExeName}"; Parameters: "--launch-widget"; Description: "Launch NetSpeedDash taskbar / floating widget"; Flags: nowait runhidden postinstall skipifsilent
Filename: "{app}\{#MyAppExeName}"; Parameters: "--launch-widget"; Flags: nowait runhidden runasoriginaluser skipifnotsilent

[Code]
function IsElevatedTaskRegistered(): Boolean;
var
  ResultCode: Integer;
begin
  Result := Exec('schtasks.exe', '/Query /TN "NetSpeedDashBar"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) and (ResultCode = 0);
end;

function IsLegacyElevatedTaskRegistered(): Boolean;
var
  ResultCode: Integer;
begin
  Result := Exec('schtasks.exe', '/Query /TN "NetSpeedMonitorBar"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) and (ResultCode = 0);
end;

procedure StopNetSpeedProcesses();
var
  ResultCode: Integer;
  AppExe: String;
begin
  AppExe := ExpandConstant('{app}\{#MyAppExeName}');
  // Cleanly stop even High-IL elevated widgets via cross-integrity Named Pipe IPC (zero UAC)
  if FileExists(AppExe) then
  begin
    Exec(AppExe, '--stop-bar', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
  Exec('taskkill.exe', '/F /IM {#MyWidgetExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /IM {#MyAppExeName}', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /IM netspeed.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('schtasks.exe', '/End /TN "NetSpeedDashBar"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('schtasks.exe', '/End /TN "NetSpeedMonitorBar"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('schtasks.exe', '/Delete /TN "NetSpeedMonitorBar" /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(250);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopNetSpeedProcesses();
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  // If running elevated during upgrade and NetSpeedDashBar exists, refresh task XML to point directly to netspeeddash-widget.exe
  if (CurStep = ssPostInstall) and IsAdminInstallMode() and IsElevatedTaskRegistered() then
  begin
    Exec(ExpandConstant('{app}\{#MyAppExeName}'), '--setup-elevated-task', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  AppDir, AppExe, DataDir, ConfigFile, LegacyConfig, NetDb, AppsDb, WinDb, LiveDb, SpeedDb, LegacyAppDb, LegacyWinDb: String;
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    StopNetSpeedProcesses();
    AppExe := ExpandConstant('{app}\{#MyAppExeName}');
    if IsElevatedTaskRegistered() or IsLegacyElevatedTaskRegistered() then
    begin
      Exec('schtasks.exe', '/End /TN "NetSpeedDashBar"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      Exec('schtasks.exe', '/Delete /TN "NetSpeedDashBar" /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      Exec('schtasks.exe', '/End /TN "NetSpeedMonitorBar"', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      Exec('schtasks.exe', '/Delete /TN "NetSpeedMonitorBar" /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      // HighestAvailable tasks cannot be deleted from Medium-IL; request elevation only if still present
      if (IsElevatedTaskRegistered() or IsLegacyElevatedTaskRegistered()) and FileExists(AppExe) then
      begin
        ShellExec('runas', AppExe, '--remove-elevated-task', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
      end;
    end;
  end
  else if CurUninstallStep = usPostUninstall then
  begin
    AppDir := ExpandConstant('{app}');
    DataDir := AppDir + '\data';
    ConfigFile := DataDir + '\config.toml';
    LegacyConfig := AppDir + '\config.toml';
    NetDb := DataDir + '\network_usage.db';
    AppsDb := DataDir + '\apps_usage.db';
    WinDb := DataDir + '\windows_usage.db';
    LiveDb := DataDir + '\live_history.db';
    SpeedDb := DataDir + '\speedtest_history.db';
    LegacyAppDb := AppDir + '\app_usage.db';
    LegacyWinDb := AppDir + '\windows_usage.db';
    if (not UninstallSilent()) and (FileExists(ConfigFile) or FileExists(NetDb) or FileExists(AppsDb) or FileExists(WinDb) or FileExists(LiveDb) or FileExists(SpeedDb) or FileExists(LegacyConfig) or FileExists(LegacyAppDb) or FileExists(LegacyWinDb)) then
    begin
      if MsgBox('Do you also want to remove saved NetSpeedDash settings and local usage databases in:' + #13#10 + DataDir + '?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
      begin
        DeleteFile(ConfigFile);
        DeleteFile(DataDir + '\bar_status.json');
        DeleteFile(DataDir + '\elevated_setup_status.json');
        DeleteFile(DataDir + '\net_debug.log');
        DeleteFile(DataDir + '\net_debug.old.log');
        DeleteFile(NetDb);
        DeleteFile(DataDir + '\network_usage.db-wal');
        DeleteFile(DataDir + '\network_usage.db-shm');
        DeleteFile(AppsDb);
        DeleteFile(DataDir + '\apps_usage.db-wal');
        DeleteFile(DataDir + '\apps_usage.db-shm');
        DeleteFile(WinDb);
        DeleteFile(DataDir + '\windows_usage.db-wal');
        DeleteFile(DataDir + '\windows_usage.db-shm');
        DeleteFile(LiveDb);
        DeleteFile(DataDir + '\live_history.db-wal');
        DeleteFile(DataDir + '\live_history.db-shm');
        DeleteFile(SpeedDb);
        DeleteFile(DataDir + '\speedtest_history.db-wal');
        DeleteFile(DataDir + '\speedtest_history.db-shm');
        DeleteFile(LegacyConfig);
        DeleteFile(AppDir + '\bar_status.json');
        DeleteFile(AppDir + '\elevated_setup_status.json');
        DeleteFile(LegacyAppDb);
        DeleteFile(AppDir + '\app_usage.db-wal');
        DeleteFile(AppDir + '\app_usage.db-shm');
        DeleteFile(LegacyWinDb);
        DeleteFile(AppDir + '\windows_usage.db-wal');
        DeleteFile(AppDir + '\windows_usage.db-shm');
        RemoveDir(DataDir);
      end;
    end;
  end;
end;
