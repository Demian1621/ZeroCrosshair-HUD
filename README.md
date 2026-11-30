# ZeroCrosshair — HUD Óptica Táctica

Overlay nativo de mira personalizada y contador de FPS real por ETW para **Windows 10 / 11** escrito en **Rust** + **C++/WinRT**, diseñado para latencia nula, ~1–2 MB de memoria Working Set y **0,0 % de CPU en reposo**, con un editor visual en español (**5 pestañas**) que se destruye por completo al cerrarse o minimizarse a la bandeja.

---

## Arquitectura híbrida y optimizaciones

`zero_crosshair.exe` (`#![windows_subsystem = "windows"]`) separa estrictamente el daemon en segundo plano del editor visual:

1. **Capa 1 — Daemon Win32 puro (`src/app.rs`, `src/overlay_win32.rs`, `src/overlay_gamebar.rs`, `src/overlay_fps.rs`):**
   - Un único hilo durmiendo en `GetMessageW` (cero polling, cero bucle de renderizado continuo en reposo).
   - **Motor de overlay híbrido (`AUTO | WIN32 | GAME BAR`):**
     - **`AUTO` (por defecto):** usa Win32 nativo (`~1–2 MB` RAM, `0,0 %` CPU) en escritorio y juegos Ventana/Sin bordes, y conmuta automáticamente al widget unificado **`ZeroCrosshair HUD`** de Xbox Game Bar cuando detecta un juego en Pantalla Completa Exclusiva (ej. CS2 4:3) — nunca dibuja doble mira.
     - **`Win32LayeredBackend`:** ventana transparente `WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE` actualizada vía `UpdateLayeredWindow` únicamente al cambiar perfil o parámetros.
     - **`GameBarBackend` + widget unificado `ZeroCrosshair HUD` (`gamebar_widget/`):** publica buffers premultiplicados BGRA en memoria compartida AppContainer (SID derivado vía SHA-256 sin dependencias externas) con `SetEvent` sin polling; reutiliza `WriteableBitmap` en memoria (0 alocaciones por frame) y se expande por búsqueda binaria al máximo viewport real permitido por Game Bar para ubicar la mira en el centro exacto y el contador FPS en las **6 posiciones**.
   - **Contador de FPS ETW real en tiempo real (`zero_crosshair_fps_svc.exe`, `src/fps_etw*.rs`):**
     - Servicio Windows bajo demanda (`DEMAND_START`, `~285 KB` en disco, `~2 MB` Working Set activo, `0 %` CPU / `0 MB` RAM cuando está apagado o en escritorio).
     - Lee eventos de presentación GPU oficiales (`Microsoft-Windows-DXGI` Present `42`, fallback `D3D9 1` / `MPO 55` / `DxgKrnl 184`) con `EVENT_TRACE_CONTROL_FLUSH` cada **`50 ms` (20 Hz)** sin alocaciones y ventana deslizante de **`250 ms`**.
     - Se activa o actualiza en **1 clic** desde la pestaña `FPS` (`--install-self` vía Win32 SCM nativo, sin reiniciar ni cerrar sesión).
   - **Recorte de *Working Set* y carga dinámica de `comdlg32.dll`:** libera páginas inactivas (`SetProcessWorkingSetSize`) y carga el diálogo de PNG únicamente dentro del editor bajo demanda.
   - **DPI físico (`DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`):** enumeración multi-monitor cacheada (`rcMonitor`) y re-centrado automático en `WM_DISPLAYCHANGE` / `WM_DPICHANGED`.

2. **Capa 2 — Editor visual Slint bajo demanda (`src/editor.rs`, `ui/editor.slint`):**
   - Subproceso dedicado (`--editor`, `renderer-software` sin overhead de drivers GPU) con sincronización en vivo por `WM_COPYDATA`.
   - Al cerrar o minimizar (`X`, `-`, `Alt+F4`), guarda `profiles.json` y termina el proceso liberando el 100 % de su RAM.

### Seguridad Anti-Cheat
- **100 % seguro** para Vanguard, VAC, Easy Anti-Cheat y BattlEye: sin inyección de DLLs, sin hooks de DirectX/Vulkan/OpenGL, sin `PROCESS_ALL_ACCESS` ni `PROCESS_VM_READ`.
- Detección de juego activo mediante `SetWinEventHook` (`EVENT_SYSTEM_FOREGROUND` + `WINEVENT_OUTOFCONTEXT`) + `PROCESS_QUERY_LIMITED_INFORMATION` + `SHQueryUserNotificationState`.

---

## Personalización y Códigos de Mira (`XH3-` / `XH2-` / `XH1-`)

- **5 pestañas:** `FORMA`, `ESTILO`, `FAVS`, `FPS` y `SISTEMA`.
- **8 formas tácticas (`FORMA`):** `CRUZ`, `X`, `T`, `CHEVRÓN`, `CÍRC`, `CORCH`, `PUNTO` y `PNG`, con largo H/V independiente, rotación libre (`0°`–`45°`), **escala libre X/Y** continua con botón `1:1`, ajuste fino `X/Y` con botón **`CENTRAR`** y vista previa 1:1 en vivo.
- **Estilo y favoritos (`ESTILO` / `FAVS`):** presets de 1 clic (`CS2`, `VAL`, `HOLO`, `ACOG`, `PUNTO`), punto central, contorno, anillo exterior holográfico y favoritos con vista previa.
- **Contador FPS (`FPS`):** 6 posiciones (`ARR. IZQ` .. `ABJ. DER`), tamaño fluido (`6`–`36 px`), switch opcional para texto `"FPS"` con 4 ubicaciones (`IZQ | DER | ARRIBA | ABAJO`), color/opacidad y fondo opcional.
- **Códigos de mira (`CÓDIGO DE MIRA`):** exporta códigos **`XH3-`** con checksum CRC-8 e importa **`XH3-`**, **`XH2-`** y **`XH1-`**.

---

## Compilación y empaquetado (`--release`)

```powershell
# Compilar binarios Rust (zero_crosshair.exe + zero_crosshair_fps_svc.exe) y correr tests
cargo test
cargo build --release

# Compilar widget C++/WinRT, empaquetar y firmar MSIX (agregar -Install en PowerShell Admin para instalar todo)
.\scripts\build_gamebar_msix.ps1 -SkipRustBuild

# Preparar payload de instalador (y compilar ZeroCrosshair_Setup.exe si Inno Setup 6 está instalado)
.\scripts\build_installer.ps1 -SkipBuild
```

Para detalles del widget compañero **MSIX de Xbox Game Bar**, consultá [gamebar_widget/README_MSIX.md](gamebar_widget/README_MSIX.md).

---

## Uso y atajos

- **`zero_crosshair.exe`:** inicia Capa 1 (overlay + bandeja) y abre el editor visual. Si ya está corriendo, enfoca o reabre el editor.
- **`zero_crosshair.exe --tray`:** inicia únicamente Capa 1 en bandeja (sin Slint en memoria).
- **`profiles.json`:** usa `profiles.json` junto al ejecutable si existe (modo portable) o `%APPDATA%\ZeroCrosshair\profiles.json`.
- **Atajos globales:** `Ctrl+Alt+X` (mostrar/ocultar mira), `Ctrl+Alt+E` (abrir editor), `Ctrl+Alt+Q` (salir).
- **Inicio con Windows:** desactivado por defecto; opcional en `SISTEMA → INICIAR CON WINDOWS (BANDEJA)`.

---

## Estructura del proyecto

```text
src/
├── main.rs            # Punto de entrada, DPI v2 y selector daemon / --editor
├── app.rs             # Capa 1: daemon Win32, loop GetMessageW, AUTO Game Bar/Win32 e IPC
├── backend.rs         # Trait OverlayBackend y buffer premultiplicado BgraSurface
├── overlay_win32.rs   # Backend Win32LayeredBackend (UpdateLayeredWindow)
├── overlay_gamebar.rs # Backend GameBarBackend (AppContainer SHA-256 + memoria compartida)
├── overlay_fps.rs     # Presentador dual Win32/Game Bar para contador FPS (cache de monitor)
├── fps_etw.rs         # Cliente del servicio ZeroCrosshairFpsSvc + activación/update UAC 1 clic
├── fps_etw_core.rs    # Motor ETW (DXGI 42 / D3D9 / MPO / DxgKrnl 184) con flush 50ms cero-alloc
├── fps_svc_proto.rs   # Contrato atómico de 64 bytes entre app y servicio ETW
├── fps_renderer.rs    # Rasterizador fluido de dígitos FPS (6..=36 px) y anclaje en 6 posiciones
├── bin/fps_svc.rs     # Servicio Windows bajo demanda ZeroCrosshairFpsSvc + --install-self SCM
├── monitor.rs         # EnumDisplayMonitors (rcMonitor) y centrado físico
├── renderer.rs        # Rasterizador vectorial con escala X/Y continua, PNG y preview 1:1
├── profiles.rs        # AppConfig, presets, favoritos, FPS config y HashMap O(1)
├── share_code.rs      # Codificador/decodificador XH3- / XH2- / XH1- con CRC-8
├── game_detect.rs     # SetWinEventHook, detección fullscreen, autostart y helper Win+G
├── input.rs           # Hotkeys globales y Raw Input condicional para ADS
├── clipboard.rs       # Portapapeles Unicode Win32 RAII
├── ipc.rs             # WM_COPYDATA y carga dinámica de comdlg32.dll para PNG
├── tray.rs            # Ícono táctico y menú System Tray con soporte TaskbarCreated
├── editor.rs          # Capa 2: controlador Slint bajo demanda
└── win32_raii.rs      # Envolturas RAII Win32
ui/
└── editor.slint       # Interfaz "HUD Óptica Táctica" (5 pestañas: FORMA/ESTILO/FAVS/FPS/SISTEMA)
gamebar_widget/
├── AppxManifest.xml   # Manifiesto Desktop Bridge + widget único "ZeroCrosshair HUD"
├── README_MSIX.md
└── src/CrosshairWidget.cpp # Widget C++/WinRT full-viewport (mira + 6 posiciones FPS, 0 allocs)
installer/
└── ZeroCrosshair.iss  # Instalador Inno Setup 6 (app + servicio ETW + MSIX + VCLibs)
scripts/
├── build_gamebar_msix.ps1
└── build_installer.ps1
```
