; The Windows installer (Inno Setup 6):
;
;   iscc /DAppVersion=0.2.0 /DSourceDir=..\..\dist\windows /DOutputDir=..\..\dist packaging\windows\njq.iss
;
; SourceDir holds njq.exe. njq is installed for the current user by default (no
; administrator rights needed), or for all users, and is put on the PATH (an
; option, chosen by default) so it runs from any console.

#ifndef AppVersion
  #define AppVersion "0.2.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\dist\windows"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist"
#endif

[Setup]
AppId={{3B8F2C61-7D4E-4A95-B1C3-9E5F0A7D2C84}
AppName=njq
AppVersion={#AppVersion}
AppVerName=njq {#AppVersion}
AppPublisher=NeuroJSON project
AppPublisherURL=https://neurojson.org
AppSupportURL=https://github.com/NeuroJSON/njq/issues
AppUpdatesURL=https://github.com/NeuroJSON/njq/releases
DefaultDirName={autopf}\njq
DefaultGroupName=njq
DisableProgramGroupPage=yes
LicenseFile=..\..\LICENSE_BSD.txt
OutputDir={#OutputDir}
OutputBaseFilename=njq-{#AppVersion}-windows-x86_64-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ChangesEnvironment=yes
UninstallDisplayIcon={app}\njq.exe
UsedUserAreasWarning=no

[Tasks]
Name: "addtopath"; Description: "Add njq to the PATH"

[Files]
Source: "{#SourceDir}\njq.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\doc\njq.1"; DestDir: "{app}\doc"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion isreadme
Source: "..\..\LICENSE_BSD.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE_GPLv3.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\njq\njq README"; Filename: "{app}\README.md"
Name: "{autoprograms}\njq\Uninstall njq"; Filename: "{uninstallexe}"

[Code]
const
  UserEnv = 'Environment';
  SystemEnv = 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment';

function EnvRoot: Integer;
begin
  if IsAdminInstallMode then Result := HKEY_LOCAL_MACHINE else Result := HKEY_CURRENT_USER;
end;

function EnvKey: String;
begin
  if IsAdminInstallMode then Result := SystemEnv else Result := UserEnv;
end;

{ the PATH with one directory added or taken out (compared without case, trailing \ ignored) }
function PathWith(Path, Dir: String; Add: Boolean): String;
var
  Rest, Item: String;
  P: Integer;
begin
  Result := '';
  Rest := Path + ';';
  while Rest <> '' do
  begin
    P := Pos(';', Rest);
    Item := Copy(Rest, 1, P - 1);
    Delete(Rest, 1, P);
    if (Item <> '') and (CompareText(RemoveBackslashUnlessRoot(Item), RemoveBackslashUnlessRoot(Dir)) <> 0) then
    begin
      if Result <> '' then Result := Result + ';';
      Result := Result + Item;
    end;
  end;
  if Add then
  begin
    if Result <> '' then Result := Result + ';';
    Result := Result + Dir;
  end;
end;

procedure SetPath(Add: Boolean);
var
  Path: String;
begin
  if not RegQueryStringValue(EnvRoot, EnvKey, 'Path', Path) then Path := '';
  RegWriteExpandStringValue(EnvRoot, EnvKey, 'Path', PathWith(Path, ExpandConstant('{app}'), Add));
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then SetPath(True);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then SetPath(False);
end;
