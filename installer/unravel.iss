; Installer for unravel.
;
; Build it with:
;   cargo build --release
;   "%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe" installer\unravel.iss
;
; The result lands in installer\output\.

#define AppName "unravel"
#define AppVersion "0.1.0"
#define AppPublisher "unravel"
#define AppUrl "https://github.com/04r/unravel"
#define AppExe "unravel.exe"

[Setup]
; A fixed identity, so upgrades replace the previous install rather than
; sitting alongside it. Never change this once it has shipped.
AppId={{7C4C9A2E-9C1B-4F5D-9C2A-3E5B2F1D8A44}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}/issues
AppUpdatesURL={#AppUrl}/releases

; Per-user by default, which needs no administrator prompt. A screen recorder
; has no business asking for elevation.
PrivilegesRequired=lowest
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}

; NVENC is 64-bit only, and so is everything this builds against.
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 10 2004, the first build with per-process audio capture.
MinVersion=10.0.19041

OutputDir=output
OutputBaseFilename=unravel-{#AppVersion}-setup
SetupIconFile=..\assets\unravel.ico
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
LicenseFile=..\LICENSE

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked
; The natural way to run this: it sits in the notification area holding the
; last N seconds, so it wants to be there before anything worth keeping happens.
Name: "startup"; Description: "Start unravel when I sign in"; GroupDescription: "Startup:"

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion isreadme

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; \
    ValueType: string; ValueName: "{#AppName}"; ValueData: """{app}\{#AppExe}"""; \
    Flags: uninsdeletevalue; Tasks: startup

[Run]
Filename: "{app}\{#AppExe}"; Description: "Start {#AppName} now"; \
    Flags: nowait postinstall skipifsilent

[UninstallDelete]
; Only what the installer is responsible for. Clips live in Videos and are the
; user's own files, so they are never touched.
Type: files; Name: "{app}\{#AppExe}"

[Code]
{ Refuses to install where it could not possibly work, rather than leaving
  someone to discover it at the first hotkey press. The check is deliberately
  narrow: the driver library is loaded at runtime, so its absence is the one
  thing that makes this software useless. }
function InitializeSetup(): Boolean;
var
  Gap: String;
begin
  Result := True;
  { Built with Chr rather than the usual character literals, which the
    preprocessor would read as its own directives. }
  Gap := Chr(13) + Chr(10) + Chr(13) + Chr(10);
  if not FileExists(ExpandConstant('{sys}\nvEncodeAPI64.dll')) then
  begin
    Result := MsgBox(
      'No NVIDIA encoder was found on this machine.' + Gap +
      'unravel records through NVENC, which needs an NVIDIA graphics card and ' +
      'its driver. Without one it will start and then tell you it cannot capture.' +
      Gap + 'Install anyway?',
      mbConfirmation, MB_YESNO) = IDYES;
  end;
end;

{ A running copy holds its own executable open, so an upgrade would fail
  halfway through. Closing it first is the difference between an upgrade that
  works and one that leaves a broken install. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM {#AppExe} /F',
       '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := '';
end;
