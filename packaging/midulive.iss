; Midulive installer for Windows (Inno Setup).
; Build the portable package first (scripts\build-windows.ps1 stages
; target\package\Midulive\), then compile this script with ISCC.exe.
; The produced installer is unsigned until an Authenticode certificate
; signs Midulive.exe and this setup output.

#define MyAppName "Midulive"
#define MyAppExeName "Midulive.exe"
#define MyAppVersion "0.4.0"
#define MyStageDir "..\target\package\Midulive"

[Setup]
AppId={{F768B3D3-FE3C-4D25-AFB5-3FF03C28C19C}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher=midudev
AppPublisherURL=https://midu.live
DefaultDirName={autopf}\Midulive
DisableProgramGroupPage=yes
LicenseFile=..\LICENSE
OutputDir=..\target\package
OutputBaseFilename=Midulive-{#MyAppVersion}-windows-setup
Compression=lzma
SolidCompression=yes
WizardStyle=modern
; The app installs per-machine; the exe itself is portable (no admin
; needed to run it from the staged folder).
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#MyStageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent
