# Widget Nativo Xbox Game Bar (`zero_crosshair_widget`)

Este directorio contiene el proyecto **C++/WinRT** (sin .NET ni WebView) del widget unificado **`ZeroCrosshair HUD`** para **Xbox Game Bar**, conectado a `GameBarBackend` (`src/overlay_gamebar.rs`) mediante dos canales de memoria compartida AppContainer sin polling:

- Mira centrada: `Local\ZeroCrosshair_GameBar_Surface_v1` + `Local\ZeroCrosshair_GameBar_Update_v1`
- Contador FPS (6 posiciones): `Local\ZeroCrosshair_GameBar_Fps_Surface_v1` + `Local\ZeroCrosshair_GameBar_Fps_Update_v1`

## Empaquetado, firma e instalación automática

Abrí una ventana de **PowerShell como Administrador** en la raíz del repositorio y ejecutá:

1. **(Solo la primera vez)** Verificar requisitos o instalar automáticamente Visual Studio 2022 Build Tools (C++ / UWP), Windows SDK (`makeappx.exe`, `signtool.exe`) y habilitar el Modo de Desarrollador vía `winget`:

```powershell
.\scripts\build_gamebar_msix.ps1 -CheckOnly
.\scripts\build_gamebar_msix.ps1 -InstallPrereqs
```

2. Compilar Rust (`zero_crosshair.exe` + `zero_crosshair_fps_svc.exe`) + widget C++/WinRT, empaquetar `target\msix\ZeroCrosshair_1.0.0.0_x64.msix`, firmar con certificado local SHA-256 (sin guardar `.pfx` ni contraseñas en disco), instalar el paquete MSIX y registrar el servicio bajo demanda `ZeroCrosshairFpsSvc`:

```powershell
.\scripts\build_gamebar_msix.ps1 -Install
```

3. En Windows (una sola vez): abrí **Win + G**, activá el único widget **`ZeroCrosshair HUD`**, tocá **Fijar (📌)** y verificá que el ícono **Mouse (Click-through)** de la barra superior de Game Bar esté encendido. Luego cerrá con `Esc` y dejá `SISTEMA → MOTOR DE OVERLAY → AUTO`.

## Archivos del proyecto

- `AppxManifest.xml`: manifiesto oficial Desktop Bridge (`runFullTrust`) + extensión única `ZeroCrosshair HUD` (`microsoft.gameBarUIExtension`) + protocolo `ms-gamebarwidget`.
- `src/CrosshairWidget.cpp`: aplicación UWP C++/WinRT unificada con expansión por búsqueda binaria en `Foreground`, reutilización de `WriteableBitmap` (0 alocaciones por frame), `PointerCursor(nullptr)` en `PinnedOnly`, guarda automática de minimizado si Click-Through está apagado y espera bloqueada en `WaitForMultipleObjects(..., INFINITE)` (`0,0 %` CPU en reposo).
- `ZeroCrosshairWidget.vcxproj` y `packages.config`: proyecto MSBuild `Release|x64` con `Microsoft.Windows.CppWinRT` y `Microsoft.Gaming.XboxGameBar`.
- `Assets\`: logos tácticos PNG (`44×44`, `50×50`, `150×150`).
