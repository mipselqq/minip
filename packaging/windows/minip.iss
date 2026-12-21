[Setup]
AppId=org.minip.desktop
AppName=minip
AppVersion=0.1.0
DefaultDirName={commonpf64}\minip
UsePreviousAppDir=no
DisableDirPage=yes
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
PrivilegesRequired=admin
SetupIconFile=..\..\frontend\minip.ico
UninstallDisplayIcon={app}\minip.exe
OutputDir=..\..\dist
OutputBaseFilename=minip-windows-x86_64
Compression=lzma2/fast
SolidCompression=yes
RestartApplications=no

[Files]
Source: "..\..\target\windows\bin\*"; DestDir: "{app}"; Excludes: "minip-tun-helper.exe"; Flags: ignoreversion recursesubdirs
Source: "..\..\target\windows\bin\minip-tun-helper.exe"; DestDir: "{app}"; Flags: ignoreversion; AfterInstall: InstallService

[Icons]
Name: "{commonprograms}\minip"; Filename: "{app}\minip.exe"
Name: "{commondesktop}\minip"; Filename: "{app}\minip.exe"

[Registry]
Root: HKLM; Subkey: "SOFTWARE\minip\TunUsers"; Flags: uninsdeletekey
Root: HKLM; Subkey: "SOFTWARE\minip\Capture"; Flags: uninsdeletekey

[Run]
Filename: "{app}\minip.exe"; Description: "Open minip"; Check: ServiceReady; Flags: postinstall nowait skipifsilent runasoriginaluser

[Code]
var
  RestoreService, CreatedService, StartedService, Installed: Boolean;

function ServiceReady: Boolean;
begin
  Result := StartedService;
end;

function ServiceExists: Boolean;
begin
  Result := RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\minip-tun');
end;

function ServiceCommand(Arguments: String): Boolean;
var
  Status: Integer;
begin
  Result := Exec(ExpandConstant('{sys}\sc.exe'), Arguments, '', SW_HIDE, ewWaitUntilTerminated, Status) and (Status = 0);
end;

function NetCommand(Action: String): Boolean;
var
  Status: Integer;
begin
  Result := Exec(ExpandConstant('{sys}\net.exe'), Action + ' minip-tun', '', SW_HIDE, ewWaitUntilTerminated, Status) and (Status = 0);
end;

function StopService: Boolean;
var
  Status: Integer;
begin
  Result := NetCommand('stop');
  if Result then
    RestoreService := True
  else
    Result := Exec(ExpandConstant('{sys}\sc.exe'), 'stop minip-tun', '', SW_HIDE, ewWaitUntilTerminated, Status) and (Status = 1062);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if CompareText(ExpandConstant('{app}'), ExpandConstant('{commonpf64}\minip')) <> 0 then
    Result := 'The minip TUN service requires installation under Program Files.'
  else if ServiceExists and not StopService then
    Result := 'Could not stop the existing minip TUN service. Close minip and try again.';
end;

procedure InstallService;
var
  Action: String;
begin
  if ServiceExists then
    Action := 'config'
  else
    Action := 'create';
  if not ServiceCommand(Action + ' minip-tun binPath= "\"' + ExpandConstant('{app}\minip-tun-helper.exe') + '\"" start= auto DisplayName= "minip TUN"') then
    exit;
  CreatedService := Action = 'create';
  StartedService := ServiceCommand('failure minip-tun reset= 86400 actions= restart/1000/restart/5000/restart/30000') and NetCommand('start');
end;

procedure CurStepChanged(Step: TSetupStep);
begin
  if Step = ssPostInstall then begin
    Installed := StartedService;
    if not Installed then
      SuppressibleMsgBox('Could not install or start the minip TUN service. Close minip and run Setup again.', mbError, MB_OK, IDOK);
  end;
end;

procedure CurPageChanged(Page: Integer);
begin
  if (Page = wpFinished) and not Installed then begin
    WizardForm.FinishedHeadingLabel.Caption := 'Installation incomplete';
    WizardForm.FinishedLabel.Caption := 'The minip TUN service could not be installed. Run Setup again to repair it.';
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  if not Installed then Result := 10;
end;

procedure DeinitializeSetup;
begin
  if Installed then exit;
  if CreatedService then begin
    StopService;
    ServiceCommand('delete minip-tun');
  end else if RestoreService then
    NetCommand('start');
end;

procedure RemoveAutostart;
var
  Users: TArrayOfString;
  Index: Integer;
  Key, Command: String;
begin
  if not RegGetSubkeyNames(HKU, '', Users) then exit;
  for Index := 0 to GetArrayLength(Users) - 1 do begin
    Key := Users[Index] + '\Software\Microsoft\Windows\CurrentVersion\Run';
    if RegQueryStringValue(HKU, Key, 'minip', Command) and
       (CompareText(Command, '"' + ExpandConstant('{app}\minip.exe') + '" --tray') = 0) then
      RegDeleteValue(HKU, Key, 'minip');
  end;
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
begin
  if (Step = usUninstall) and ServiceExists then begin
    if not StopService or not ServiceCommand('delete minip-tun') then begin
      if RestoreService then NetCommand('start');
      RaiseException('Could not remove the minip TUN service. Close minip and try again.');
    end;
  end;
  if Step = usPostUninstall then RemoveAutostart;
end;
