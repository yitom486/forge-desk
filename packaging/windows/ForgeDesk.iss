; ForgeDesk Windows x64 Per-User Installer (Inno Setup 6)
; Installs to %LOCALAPPDATA%\Programs\ForgeDesk so in-place silent auto-updates
; can atomically replace forge-desk.exe without requiring UAC elevation.

#ifndef AppVersion
  #define AppVersion "0.1.4"
#endif

#ifndef AppExe
  #define AppExe "..\..\target\compact\forge-desk.exe"
#endif

#ifndef OutputDir
  #define OutputDir "..\..\target\installer"
#endif

#ifndef OutputBaseFilename
  #define OutputBaseFilename "ForgeDesk-" + AppVersion + "-windows-x64-setup"
#endif

[Setup]
AppId={{8F5C3C62-6E4F-4E9B-9E8A-5B6A2D1E3C9F}}
AppName=ForgeDesk
AppVersion={#AppVersion}
AppVerName=ForgeDesk {#AppVersion}
AppPublisher=ForgeDesk
AppPublisherURL=https://github.com/yitom486/forge-desk
AppSupportURL=https://github.com/yitom486/forge-desk/issues
AppUpdatesURL=https://github.com/yitom486/forge-desk/releases
DefaultDirName={localappdata}\Programs\ForgeDesk
DefaultGroupName=ForgeDesk
AllowNoIcons=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
DisableDirPage=auto
SetupIconFile=..\..\assets\forge.ico
UninstallDisplayIcon={app}\forge-desk.exe
UninstallDisplayName=ForgeDesk
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes
CloseApplicationsFilter=forge-desk.exe
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#AppExe}"; DestDir: "{app}"; DestName: "forge-desk.exe"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\ForgeDesk"; Filename: "{app}\forge-desk.exe"; IconFilename: "{app}\forge-desk.exe"
Name: "{autodesktop}\ForgeDesk"; Filename: "{app}\forge-desk.exe"; IconFilename: "{app}\forge-desk.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\forge-desk.exe"; Description: "{cm:LaunchProgram,ForgeDesk}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
Type: files; Name: "{app}\forge-desk.previous-*.exe"
