; ZeroCrosshair — Instalador rápido y liviano (Inno Setup 6)
; - Instala zero_crosshair.exe + servicio ETW bajo demanda ZeroCrosshairFpsSvc (FPS reales al instante, sin reiniciar sesión)
; - Incluye Microsoft.VCLibs.x64.14.00.appx (solo se instala si falta) + paquete MSIX de Xbox Game Bar
; - Habilita Win+G en Windows optimizados/LTSC SIN activar grabaciones en segundo plano
; - Mantiene "Iniciar con Windows" DESACTIVADO por defecto (el usuario lo elige en la app)

#define MyAppName "ZeroCrosshair"
#define MyAppVersion "1.0.0"
#define MyAppPublisher "ZeroCrosshair"
#define MyAppExeName "zero_crosshair.exe"
#define PayloadDir "..\target\installer\payload"

[Setup]
AppId={{8D72F46C-4C84-4E53-9F7A-9B0C76B45101}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
OutputDir=..\target\installer
OutputBaseFilename=ZeroCrosshair_Setup
UninstallDisplayIcon={app}\{#MyAppExeName}

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "desktopicon"; Description: "Crear acceso directo en el Escritorio"; GroupDescription: "Accesos directos:"
Name: "gamebar"; Description: "Instalar widget de Xbox Game Bar (necesario para juegos en Pantalla completa exclusiva)"; GroupDescription: "Opciones:"

[Files]
Source: "{#PayloadDir}\zero_crosshair.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\zero_crosshair_fps_svc.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\ZeroCrosshair_1.0.0.0_x64.msix"; DestDir: "{app}\gamebar"; Flags: ignoreversion; Tasks: gamebar
Source: "{#PayloadDir}\ZeroCrosshairDev.cer"; DestDir: "{app}\gamebar"; Flags: ignoreversion; Tasks: gamebar
Source: "{#PayloadDir}\Microsoft.VCLibs.x64.14.00.appx"; DestDir: "{app}\gamebar"; Flags: ignoreversion; Tasks: gamebar
Source: "{#PayloadDir}\install_gamebar_post.ps1"; DestDir: "{app}\gamebar"; Flags: ignoreversion; Tasks: gamebar

[Icons]
Name: "{group}\ZeroCrosshair"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\ZeroCrosshair"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; Habilitar Win+G en Windows optimizados/LTSC manteniendo apagadas TODAS las grabaciones en segundo plano.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\GameDVR"; ValueType: dword; ValueName: "AppCaptureEnabled"; ValueData: "1"; Tasks: gamebar
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\GameDVR"; ValueType: dword; ValueName: "HistoricalCaptureEnabled"; ValueData: "0"; Tasks: gamebar
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\GameDVR"; ValueType: dword; ValueName: "AudioCaptureEnabled"; ValueData: "0"; Tasks: gamebar
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\GameDVR"; ValueType: dword; ValueName: "MicrophoneCaptureEnabled"; ValueData: "0"; Tasks: gamebar
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\GameDVR"; ValueType: dword; ValueName: "CursorCaptureEnabled"; ValueData: "0"; Tasks: gamebar
Root: HKCU; Subkey: "System\GameConfigStore"; ValueType: dword; ValueName: "GameDVR_Enabled"; ValueData: "1"; Tasks: gamebar

[Run]
; Registrar servicio ETW bajo demanda usando el auto-instalador nativo Win32 SCM
; (copia a %ProgramData%\ZeroCrosshair\zero_crosshair_fps_svc.exe, 0% CPU apagado, sin cerrar sesión)
Filename: "{app}\zero_crosshair_fps_svc.exe"; Parameters: "--install-self"; Flags: runhidden waituntilterminated
; Instalar paquete MSIX de Game Bar + VCLibs (solo si falta VCLibs)
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -File ""{app}\gamebar\install_gamebar_post.ps1"" -GameBarDir ""{app}\gamebar"""; Flags: runhidden waituntilterminated; Tasks: gamebar
; Lanzar ZeroCrosshair al finalizar (opcional, sin activar inicio con Windows)
Filename: "{app}\{#MyAppExeName}"; Description: "Abrir ZeroCrosshair ahora"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM zero_crosshair.exe"; Flags: runhidden waituntilterminated; RunOnceId: "KillMain"
Filename: "{sys}\sc.exe"; Parameters: "stop ZeroCrosshairFpsSvc"; Flags: runhidden waituntilterminated; RunOnceId: "StopFpsSvc"
Filename: "{sys}\sc.exe"; Parameters: "delete ZeroCrosshairFpsSvc"; Flags: runhidden waituntilterminated; RunOnceId: "DeleteFpsSvc"
Filename: "powershell.exe"; Parameters: "-NoProfile -ExecutionPolicy Bypass -Command ""Get-AppxPackage ZeroCrosshair.TacticalOptics | Remove-AppxPackage -ErrorAction SilentlyContinue"""; Flags: runhidden waituntilterminated; RunOnceId: "RemoveMsix"

[UninstallDelete]
Type: filesandordirs; Name: "{app}\gamebar"
Type: filesandordirs; Name: "{commonappdata}\ZeroCrosshair"
