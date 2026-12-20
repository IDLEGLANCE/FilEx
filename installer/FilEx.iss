; FilEx setup. Built by installer\Build-Installer.ps1, which passes Version and Project.
#ifndef Version
  #error Version is required: pass /DVersion=x.y.z
#endif
#ifndef Project
  #error Project is required: pass /DProject=<project folder>
#endif

[Setup]
AppId={{6B3B7E5E-4A0C-4C6E-9D5A-3F6B1E2C9A47}
AppName=FilEx
AppVersion={#Version}
AppVerName=FilEx {#Version}
AppPublisher=FilEx
DefaultDirName={localappdata}\Programs\FilEx
DisableProgramGroupPage=yes
DisableDirPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile={#Project}\ui\assets\filex.ico
UninstallDisplayIcon={app}\FilEx.exe
UninstallDisplayName=FilEx
OutputDir={#Project}
OutputBaseFilename=FilEx-Setup
Compression=lzma2/ultra64
SolidCompression=yes
; Forced dark appearance with the FilEx background. The logo sits in the top right of the inner
; pages and on a gradient panel on the last page.
WizardStyle=modern dark
WizardBackColor=#151515
WizardImageBackColor=#151515
WizardSmallImageBackColor=#151515
WizardImageFile={#Project}\installer\wizard-side-164.png,{#Project}\installer\wizard-side-192.png,{#Project}\installer\wizard-side-246.png,{#Project}\installer\wizard-side-328.png
WizardSmallImageFile={#Project}\installer\wizard-logo-55.png,{#Project}\installer\wizard-logo-69.png,{#Project}\installer\wizard-logo-83.png,{#Project}\installer\wizard-logo-110.png
CloseApplications=no
VersionInfoVersion={#Version}
VersionInfoDescription=FilEx Setup
VersionInfoProductName=FilEx

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; Flags: unchecked

[Files]
Source: "{#Project}\FilEx.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Project}\tools\*"; DestDir: "{app}\tools"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "{#Project}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Project}\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\FilEx"; Filename: "{app}\FilEx.exe"
Name: "{autodesktop}\FilEx"; Filename: "{app}\FilEx.exe"; Tasks: desktopicon

[UninstallDelete]
Type: filesandordirs; Name: "{app}"

[Run]
Filename: "{app}\FilEx.exe"; Description: "Start FilEx"; Flags: nowait postinstall skipifsilent
; An update started from inside FilEx passes /RESTARTFILEX=1 and gets FilEx back afterwards.
Filename: "{app}\FilEx.exe"; Flags: nowait; Check: RestartAfterUpdate

[Code]
function RestartAfterUpdate: Boolean;
begin
  Result := ExpandConstant('{param:RESTARTFILEX|0}') = '1';
end;

procedure StopFilEx;
var
  Code: Integer;
begin
  // A running copy keeps its files locked; the tray mode would also ignore a close request.
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /IM FilEx.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

// Earlier FilEx versions were installed from an MSI. Remove it so nothing is installed twice.
procedure RemoveOldMsi;
var
  Keys: TArrayOfString;
  I, Code: Integer;
  Base, Name, Command: String;
begin
  Base := 'Software\Microsoft\Windows\CurrentVersion\Uninstall';
  if RegGetSubkeyNames(HKLM, Base, Keys) then
    for I := 0 to GetArrayLength(Keys) - 1 do
      if (Copy(Keys[I], 1, 1) = '{') and (Pos('_is1', Keys[I]) = 0)
        and RegQueryStringValue(HKLM, Base + '\' + Keys[I], 'DisplayName', Name) and (Name = 'FilEx')
        and RegQueryStringValue(HKLM, Base + '\' + Keys[I], 'UninstallString', Command)
        and (Pos('msiexec', LowerCase(Command)) > 0) then
        Exec(ExpandConstant('{sys}\msiexec.exe'), '/x ' + Keys[I] + ' /qn /norestart', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  StopFilEx;
  RemoveOldMsi;
  Result := '';
end;

var
  ModePage: TInputOptionWizardPage;
  UninstallExe: String;
  Finished: Boolean;

// Finds the uninstaller of an existing FilEx installation.
function FindInstalledUninstaller(var Path: String): Boolean;
var
  Key: String;
begin
  Key := 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{6B3B7E5E-4A0C-4C6E-9D5A-3F6B1E2C9A47}_is1';
  Result := RegQueryStringValue(HKCU, Key, 'UninstallString', Path)
    or RegQueryStringValue(HKLM, Key, 'UninstallString', Path);
  if Result then
  begin
    Path := RemoveQuotes(Path);
    Result := FileExists(Path);
  end;
end;

procedure InitializeWizard;
begin
  if FindInstalledUninstaller(UninstallExe) then
  begin
    ModePage := CreateInputOptionPage(wpWelcome, 'FilEx is already installed',
      'What do you want to do?', 'Choose an action, then click Next.', True, False);
    ModePage.Add('Update FilEx to version {#Version}');
    ModePage.Add('Uninstall FilEx and keep my settings and history');
    ModePage.Add('Uninstall FilEx and delete all data (settings and history)');
    ModePage.SelectedValueIndex := 0;
  end;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  Code: Integer;
  Parameters: String;
begin
  Result := True;
  if (ModePage <> nil) and (CurPageID = ModePage.ID) and (ModePage.SelectedValueIndex > 0) then
  begin
    if (ModePage.SelectedValueIndex = 2)
      and (MsgBox('This permanently deletes your FilEx settings and history. Continue?',
        mbConfirmation, MB_YESNO or MB_DEFBUTTON2) <> IDYES) then
    begin
      Result := False;
      Exit;
    end;
    StopFilEx;
    Parameters := '/SILENT';
    if ModePage.SelectedValueIndex = 2 then
      Parameters := Parameters + ' /DELETEDATA=1';
    // The uninstaller copies itself and carries on alone, so do not wait for it.
    Exec(UninstallExe, Parameters, '', SW_SHOWNORMAL, ewNoWait, Code);
    Finished := True;
    Result := False;
    WizardForm.Close;
  end;
end;

procedure CancelButtonClick(CurPageID: Integer; var Cancel, Confirm: Boolean);
begin
  if Finished then
  begin
    Cancel := True;
    Confirm := False;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DeleteData: Boolean;
begin
  if CurUninstallStep = usUninstall then
    StopFilEx;
  if CurUninstallStep = usPostUninstall then
  begin
    // Entries FilEx itself creates from its settings.
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\*\shell\FilEx.Convert');
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'FilEx');
    DeleteData := ExpandConstant('{param:DELETEDATA|0}') = '1';
    if (not DeleteData) and (not UninstallSilent) then
      DeleteData := MsgBox('Also delete your FilEx settings and history?', mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
    if DeleteData then
      DelTree(ExpandConstant('{localappdata}\FilEx'), True, True, True);
  end;
end;
