; Habi Code installer (Inno Setup 6). Build it with installer\build.ps1, which
; builds the release program first and then runs ISCC on this file.
;
; What it does:
; - installs for the current user only (no admin prompt) into
;   %LOCALAPPDATA%\Programs\Habi: Habi.exe (the shortcut target, no console
;   window), opencode-rust.exe (the app itself, also the terminal tool),
;   the bundled skills and the licences;
; - installs Microsoft's WebView2 Runtime when it is missing (Habi's window
;   needs it; Windows 11 already has it), downloaded from Microsoft while
;   installing;
; - offers Git for Windows when Git is missing (Habi runs commands in Git
;   Bash), through winget, only if the box is ticked;
; - can add opencode-rust to PATH for terminal use (off by default);
; - the uninstaller removes the program and keeps the user's chats and
;   settings (%USERPROFILE%\.config\opencode-rust, %APPDATA%\opencode-rust).

#define AppName "Habi Code"
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#define AppPublisher "Habi Code"
#define AppURL "https://habicode.dev"
#ifndef BuildDir
  #define BuildDir "..\target\x86_64-pc-windows-msvc\release"
#endif

[Setup]
; Never change AppId: it is how an update finds the installed copy.
AppId={{6E0B7C2A-5F0D-4B8E-9C51-2A7F4E1D9B63}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\dist
OutputBaseFilename=HabiCode-Setup-{#AppVersion}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
CloseApplications=force
RestartApplications=no
UninstallDisplayName={#AppName}
SetupIconFile=..\assets\habi.ico
UninstallDisplayIcon={app}\habi.ico
ChangesEnvironment=yes
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
VersionInfoCompany={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}
VersionInfoDescription={#AppName} Setup

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"
Name: "installgit"; Description: "Install Git for Windows (recommended: Habi Code runs commands in Git Bash and uses Git for undo). Free, about 60 MB, installed by winget; by ticking this you accept Git's licence (GPL v2)."; GroupDescription: "Git was not found on this PC:"; Check: GitMissing
Name: "addtopath"; Description: "Add the opencode-rust terminal command to PATH"; GroupDescription: "For terminal use:"; Flags: unchecked

[Files]
Source: "{#BuildDir}\Habi.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BuildDir}\opencode-rust.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\skills\*"; DestDir: "{app}\skills"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\NOTICE"; DestDir: "{app}"; DestName: "NOTICE.txt"; Flags: ignoreversion
Source: "..\third_party\*"; DestDir: "{app}\third_party"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\config.example.toml"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\habi.ico"; DestDir: "{app}"; Flags: ignoreversion

[InstallDelete]
; Skills removed in a newer version must not linger from the old one.
Type: filesandordirs; Name: "{app}\skills"

[UninstallDelete]
; WebView2 keeps the window's browser data (cookies, sign-ins from the
; browser panel, page storage) next to the program; it goes with it.
Type: filesandordirs; Name: "{app}\opencode-rust.exe.WebView2"

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\Habi.exe"; WorkingDir: "{userdocs}"; IconFilename: "{app}\habi.ico"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\Habi.exe"; WorkingDir: "{userdocs}"; IconFilename: "{app}\habi.ico"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NotInPath(ExpandConstant('{app}'))

[Run]
Filename: "{app}\Habi.exe"; Description: "Open Habi Code now"; Flags: postinstall nowait skipifsilent

[Code]
const
  WebView2Guid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  WebView2Url = 'https://go.microsoft.com/fwlink/p/?LinkId=2124703';
  GitPage = 'https://git-scm.com/download/win';

var
  DownloadPage: TDownloadWizardPage;

{ The runtime counts as installed when EdgeUpdate lists a real version. }
function WebView2Version(Root: Integer; Key: String): String;
begin
  if not RegQueryStringValue(Root, Key, 'pv', Result) then
    Result := '';
end;

function WebView2Installed: Boolean;
var
  V: String;
begin
  V := WebView2Version(HKLM, 'SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\' + WebView2Guid);
  if (V = '') or (V = '0.0.0.0') then
    V := WebView2Version(HKLM, 'SOFTWARE\Microsoft\EdgeUpdate\Clients\' + WebView2Guid);
  if (V = '') or (V = '0.0.0.0') then
    V := WebView2Version(HKCU, 'Software\Microsoft\EdgeUpdate\Clients\' + WebView2Guid);
  Result := (V <> '') and (V <> '0.0.0.0');
end;

{ The same places src/tools/shell.rs looks for Git Bash. }
function GitMissing: Boolean;
begin
  Result := not (FileExists(ExpandConstant('{commonpf64}\Git\bin\bash.exe'))
    or FileExists(ExpandConstant('{commonpf32}\Git\bin\bash.exe'))
    or FileExists(ExpandConstant('{localappdata}\Programs\Git\bin\bash.exe'))
    or (FileSearch('git.exe', GetEnv('PATH')) <> ''));
end;

function WingetPath: String;
begin
  Result := FileSearch('winget.exe', GetEnv('PATH'));
  if (Result = '') and FileExists(ExpandConstant('{localappdata}\Microsoft\WindowsApps\winget.exe')) then
    Result := ExpandConstant('{localappdata}\Microsoft\WindowsApps\winget.exe');
end;

function NotInPath(Dir: String): Boolean;
var
  Old: String;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Old) then
    Old := '';
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Old) + ';') = 0;
end;

procedure InitializeWizard;
begin
  DownloadPage := CreateDownloadPage('Getting the WebView2 Runtime',
    'Habi Code''s window needs Microsoft''s WebView2 Runtime, which this PC does not have yet.', nil);
end;

{ Before installing: fetch and run the WebView2 bootstrapper when needed. }
function NextButtonClick(CurPageID: Integer): Boolean;
var
  Rc: Integer;
begin
  Result := True;
  if (CurPageID <> wpReady) or WebView2Installed then
    exit;
  DownloadPage.Clear;
  DownloadPage.Add(WebView2Url, 'MicrosoftEdgeWebview2Setup.exe', '');
  DownloadPage.Show;
  try
    try
      DownloadPage.Download;
      DownloadPage.SetText('Installing the WebView2 Runtime...', '');
      if not Exec(ExpandConstant('{tmp}\MicrosoftEdgeWebview2Setup.exe'), '/silent /install', '',
        SW_HIDE, ewWaitUntilTerminated, Rc) or not WebView2Installed then
        SuppressibleMsgBox('The WebView2 Runtime could not be installed (code ' + IntToStr(Rc) + '). ' +
          'Habi Code will install anyway; get the runtime from ' +
          'https://developer.microsoft.com/microsoft-edge/webview2/ before opening it.',
          mbError, MB_OK, IDOK);
    except
      SuppressibleMsgBox('The WebView2 Runtime could not be downloaded: ' + GetExceptionMessage + #13#10#13#10 +
        'Habi Code will install anyway; get the runtime from ' +
        'https://developer.microsoft.com/microsoft-edge/webview2/ before opening it.',
        mbError, MB_OK, IDOK);
    end;
  finally
    DownloadPage.Hide;
  end;
end;

{ After the files are in place: Git, when the box was ticked. }
procedure CurStepChanged(CurStep: TSetupStep);
var
  Winget: String;
  Rc, Err: Integer;
begin
  if (CurStep <> ssPostInstall) or not WizardIsTaskSelected('installgit') then
    exit;
  Winget := WingetPath;
  if Winget = '' then
  begin
    if SuppressibleMsgBox('This PC has no winget, so Git cannot be installed from here. ' +
      'Open the Git for Windows download page now?', mbConfirmation, MB_YESNO, IDNO) = IDYES then
      ShellExec('open', GitPage, '', '', SW_SHOWNORMAL, ewNoWait, Err);
    exit;
  end;
  WizardForm.StatusLabel.Caption := 'Installing Git for Windows (a window shows its progress)...';
  if not Exec(Winget, 'install --id Git.Git -e --source winget --accept-package-agreements ' +
    '--accept-source-agreements', '', SW_SHOW, ewWaitUntilTerminated, Rc) or (Rc <> 0) then
  begin
    if SuppressibleMsgBox('Git was not installed (winget answered ' + IntToStr(Rc) + '). ' +
      'Habi Code works without it, with fewer features. Open the Git for Windows download page?',
      mbConfirmation, MB_YESNO, IDNO) = IDYES then
      ShellExec('open', GitPage, '', '', SW_SHOWNORMAL, ewNoWait, Err);
  end;
end;

{ Uninstall: remove the window's browser data (WebView2 helper processes
  keep its files open for a few seconds after the app closes, so the plain
  UninstallDelete entry can miss it), then take the folder back out of
  PATH if setup put it there. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Old, Dir, Padded, Data: String;
  P, Attempt: Integer;
begin
  if CurUninstallStep <> usPostUninstall then
    exit;
  Data := ExpandConstant('{app}\opencode-rust.exe.WebView2');
  for Attempt := 1 to 15 do
  begin
    if not DirExists(Data) then
      break;
    DelTree(Data, True, True, True);
    if DirExists(Data) then
      Sleep(1000);
  end;
  RemoveDir(ExpandConstant('{app}'));
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Old) then
    exit;
  Dir := ExpandConstant('{app}');
  Padded := ';' + Old + ';';
  P := Pos(';' + Uppercase(Dir) + ';', Uppercase(Padded));
  if P = 0 then
    exit;
  Delete(Padded, P, Length(Dir) + 1);
  Old := Copy(Padded, 2, Length(Padded) - 2);
  RegWriteExpandStringValue(HKCU, 'Environment', 'Path', Old);
end;
