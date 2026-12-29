; Installeur Windows, compilé par .github/workflows/installeurs.yml :
;   ISCC /DVersion=0.1.1 /DSource=dossier-extrait /O sortie packaging\windows.iss
; Sans droits d'administrateur : tout reste dans le compte de l'utilisateur.

[Setup]
AppId={{6F0B8C52-3D1E-4C57-9B7A-2E4D5A91C0F3}
AppName=Rust-DJ
AppVersion={#Version}
AppPublisher=Rust-DJ
AppPublisherURL=https://github.com/GuillaumeJolyStivers/Rust-DJ
VersionInfoVersion={#Version}
PrivilegesRequired=lowest
DefaultDirName={localappdata}\Programs\Rust-DJ
DisableDirPage=auto
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputBaseFilename=rust-dj-{#Version}-windows-x64-installeur
SetupIconFile=rust-dj.ico
UninstallDisplayIcon={app}\rust-dj.ico
WizardStyle=modern
Compression=lzma2/max
SolidCompression=yes

[Languages]
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[InstallDelete]
; Une mise à jour ne garde pas la documentation d'avant.
Type: filesandordirs; Name: "{app}\docs"
Type: filesandordirs; Name: "{app}\mappings"

[Files]
Source: "{#Source}\*"; DestDir: "{app}"; Flags: recursesubdirs ignoreversion
Source: "rust-dj.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Rust-DJ"; Filename: "{app}\rust-dj.exe"; IconFilename: "{app}\rust-dj.ico"
Name: "{autodesktop}\Rust-DJ"; Filename: "{app}\rust-dj.exe"; IconFilename: "{app}\rust-dj.ico"; Tasks: desktopicon

; Bibliothèque, réglages et cues sont dans %APPDATA%\RustDJ : la désinstallation n'y touche pas.
[Run]
Filename: "{app}\rust-dj.exe"; Description: "{cm:LaunchProgram,Rust-DJ}"; Flags: nowait postinstall skipifsilent
