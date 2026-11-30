[CmdletBinding()]
param(
    [switch]$CheckOnly,
    [switch]$InstallPrereqs,
    [switch]$Install,
    [switch]$SkipRustBuild,
    [string]$CertSubject = "CN=ZeroCrosshairDev"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$WidgetDir = Join-Path $RepoRoot "gamebar_widget"
$OutRoot = Join-Path $RepoRoot "target\msix"
$StagingDir = Join-Path $OutRoot "staging"
$ToolsDir = Join-Path $OutRoot "tools"
$MsixPath = Join-Path $OutRoot "ZeroCrosshair_1.0.0.0_x64.msix"
$CerPath = Join-Path $OutRoot "ZeroCrosshairDev.cer"

function Test-IsAdministrator {
    $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Find-MSBuildPath {
    $cmd = Get-Command msbuild.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }

    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $found = & $vswhere -latest -products * -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\amd64\MSBuild.exe" 2>$null | Select-Object -First 1
        if (-not $found) {
            $found = & $vswhere -latest -products * -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\MSBuild.exe" 2>$null | Select-Object -First 1
        }
        if ($found -and (Test-Path $found)) { return $found }
    }
    return $null
}

function Find-WinSdkTools {
    $makeappxCmd = Get-Command makeappx.exe -ErrorAction SilentlyContinue
    $signtoolCmd = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($makeappxCmd -and $signtoolCmd) {
        return @{
            MakeAppx = $makeappxCmd.Source
            SignTool = $signtoolCmd.Source
        }
    }

    $kitsRoot = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
    if (Test-Path $kitsRoot) {
        $versions = Get-ChildItem $kitsRoot -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
            Sort-Object { [version]$_.Name } -Descending
        foreach ($v in $versions) {
            $x64 = Join-Path $v.FullName "x64"
            $ma = Join-Path $x64 "makeappx.exe"
            $st = Join-Path $x64 "signtool.exe"
            if ((Test-Path $ma) -and (Test-Path $st)) {
                return @{ MakeAppx = $ma; SignTool = $st }
            }
        }
    }
    return $null
}

function Get-EnvironmentStatus {
    $devKey = Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock" -ErrorAction SilentlyContinue
    $devMode = ($null -ne $devKey) -and ($devKey.AllowDevelopmentWithoutDevLicense -eq 1)
    $sdk = Find-WinSdkTools
    return [pscustomobject]@{
        IsAdmin       = Test-IsAdministrator
        DeveloperMode = $devMode
        Winget        = (Get-Command winget.exe -ErrorAction SilentlyContinue | ForEach-Object { $_.Source })
        Cargo         = (Get-Command cargo.exe -ErrorAction SilentlyContinue | ForEach-Object { $_.Source })
        MSBuild       = Find-MSBuildPath
        MakeAppx      = if ($sdk) { $sdk.MakeAppx } else { $null }
        SignTool      = if ($sdk) { $sdk.SignTool } else { $null }
    }
}

$envStatus = Get-EnvironmentStatus

if ($CheckOnly) {
    Write-Host "=== ZeroCrosshair MSIX — Estado de prerequisitos ===" -ForegroundColor Cyan
    $rows = @(
        @{ Item = "Administrador"; Valor = if ($envStatus.IsAdmin) { "SI" } else { "NO (necesario para -InstallPrereqs / -Install)" } },
        @{ Item = "Modo Desarrollador"; Valor = if ($envStatus.DeveloperMode) { "ACTIVO" } else { "DESACTIVADO" } },
        @{ Item = "winget.exe"; Valor = if ($envStatus.Winget) { $envStatus.Winget } else { "FALTA" } },
        @{ Item = "cargo.exe"; Valor = if ($envStatus.Cargo) { $envStatus.Cargo } else { "FALTA" } },
        @{ Item = "MSBuild (VS Build Tools)"; Valor = if ($envStatus.MSBuild) { $envStatus.MSBuild } else { "FALTA" } },
        @{ Item = "makeappx.exe (Win10/11 SDK)"; Valor = if ($envStatus.MakeAppx) { $envStatus.MakeAppx } else { "FALTA" } },
        @{ Item = "signtool.exe (Win10/11 SDK)"; Valor = if ($envStatus.SignTool) { $envStatus.SignTool } else { "FALTA" } }
    )
    foreach ($r in $rows) {
        Write-Host ("  {0,-28} : {1}" -f $r.Item, $r.Valor)
    }

    if (-not $envStatus.MSBuild -or -not $envStatus.MakeAppx -or -not $envStatus.SignTool) {
        Write-Host "`nSiguiente paso (PowerShell como Administrador):" -ForegroundColor Yellow
        Write-Host "  .\scripts\build_gamebar_msix.ps1 -InstallPrereqs"
    } else {
        Write-Host "`nListo para empaquetar, firmar e instalar:" -ForegroundColor Green
        Write-Host "  .\scripts\build_gamebar_msix.ps1 -Install"
    }
    exit 0
}

if ($InstallPrereqs) {
    if (-not $envStatus.IsAdmin) {
        Write-Error "Ejecutá PowerShell como Administrador para instalar Build Tools, Windows SDK y habilitar Modo de Desarrollador."
        exit 1
    }
    if (-not $envStatus.Winget) {
        Write-Error "No se encontró winget.exe en el sistema."
        exit 1
    }

    Write-Host "[1/3] Habilitando Modo de Desarrollador en Windows..." -ForegroundColor Cyan
    $unlockPath = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock"
    if (-not (Test-Path $unlockPath)) {
        New-Item -Path $unlockPath -Force | Out-Null
    }
    Set-ItemProperty -Path $unlockPath -Name "AllowDevelopmentWithoutDevLicense" -Value 1 -Type DWord

    Write-Host "[2/3] Instalando Visual Studio 2022 Build Tools (C++ & UWP Build Tools)..." -ForegroundColor Cyan
    & $envStatus.Winget install --id Microsoft.VisualStudio.2022.BuildTools --exact --accept-source-agreements --accept-package-agreements --override "--wait --quiet --norestart --add Microsoft.VisualStudio.Workload.VCTools --add Microsoft.VisualStudio.Workload.UniversalBuildTools --includeRecommended"
    if ($LASTEXITCODE -ne 0) {
        throw "winget falló al instalar Visual Studio Build Tools (código $LASTEXITCODE)."
    }

    Write-Host "[3/3] Instalando Windows 11 SDK (10.0.22621)..." -ForegroundColor Cyan
    & $envStatus.Winget install --id Microsoft.WindowsSDK.10.0.22621 --exact --accept-source-agreements --accept-package-agreements
    if ($LASTEXITCODE -ne 0) {
        throw "winget falló al instalar Windows SDK (código $LASTEXITCODE)."
    }

    Write-Host "`nPrerequisitos instalados. Ahora ejecutá:" -ForegroundColor Green
    Write-Host "  .\scripts\build_gamebar_msix.ps1 -Install"
    exit 0
}

if (-not $envStatus.MSBuild -or -not $envStatus.MakeAppx -or -not $envStatus.SignTool) {
    Write-Error "Faltan MSBuild y/o Windows SDK (makeappx.exe, signtool.exe). Ejecutá primero en PowerShell como Administrador: .\scripts\build_gamebar_msix.ps1 -InstallPrereqs"
    exit 1
}

if ($Install -and -not $envStatus.IsAdmin) {
    Write-Error "Para registrar el certificado local en Cert:\LocalMachine\TrustedPeople e instalar el .msix con -Install, abrí PowerShell como Administrador."
    exit 1
}

New-Item -ItemType Directory -Force -Path $OutRoot, $ToolsDir | Out-Null
if (Test-Path $StagingDir) {
    Remove-Item -Recurse -Force $StagingDir
}
New-Item -ItemType Directory -Force -Path $StagingDir, (Join-Path $StagingDir "Assets"), (Join-Path $StagingDir "Public") | Out-Null

# 1. Compilar binario principal Rust
if (-not $SkipRustBuild) {
    Write-Host "[1/6] Compilando zero_crosshair.exe (--release)..." -ForegroundColor Cyan
    Push-Location $RepoRoot
    try {
        & cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release falló." }
    } finally {
        Pop-Location
    }
}

$rustExe = Join-Path $RepoRoot "target\release\zero_crosshair.exe"
$fpsSvcExe = Join-Path $RepoRoot "target\release\zero_crosshair_fps_svc.exe"
if (-not (Test-Path $rustExe)) {
    throw "No se encontró $rustExe. Ejecutá sin -SkipRustBuild."
}

# 2. Restaurar paquetes NuGet del widget C++/WinRT
Write-Host "[2/6] Restaurando paquetes NuGet (CppWinRT + XboxGameBar SDK)..." -ForegroundColor Cyan
$nugetExe = Join-Path $ToolsDir "nuget.exe"
if (-not (Test-Path $nugetExe)) {
    Invoke-WebRequest -Uri "https://dist.nuget.org/win-x86-commandline/latest/nuget.exe" -OutFile $nugetExe
}
$packagesDir = Join-Path $WidgetDir "packages"
& $nugetExe install (Join-Path $WidgetDir "packages.config") -Source "https://api.nuget.org/v3/index.json" -ExcludeVersion -NonInteractive -OutputDirectory $packagesDir
if ($LASTEXITCODE -ne 0) { throw "nuget install falló." }

# 3. Compilar widget nativo C++/WinRT
Write-Host "[3/6] Compilando widget C++/WinRT (Release|x64)..." -ForegroundColor Cyan
$vcxproj = Join-Path $WidgetDir "ZeroCrosshairWidget.vcxproj"
& $envStatus.MSBuild $vcxproj /p:Configuration=Release /p:Platform=x64 /m /nologo
if ($LASTEXITCODE -ne 0) { throw "MSBuild falló al compilar ZeroCrosshairWidget.vcxproj." }

$widgetOut = Join-Path $WidgetDir "x64\Release"
$widgetExe = Join-Path $widgetOut "zero_crosshair_widget.exe"
if (-not (Test-Path $widgetExe)) {
    throw "No se generó $widgetExe tras la compilación de MSBuild."
}

# 4. Preparar carpeta staging para MSIX
Write-Host "[4/6] Preparando staging MSIX..." -ForegroundColor Cyan
Copy-Item $rustExe (Join-Path $StagingDir "zero_crosshair.exe") -Force
if (Test-Path $fpsSvcExe) {
    Copy-Item $fpsSvcExe (Join-Path $StagingDir "zero_crosshair_fps_svc.exe") -Force
}
Copy-Item $widgetExe (Join-Path $StagingDir "zero_crosshair_widget.exe") -Force
$generatedManifest = Join-Path $widgetOut "AppxManifest.xml"
$manifestSource = if (Test-Path $generatedManifest) { $generatedManifest } else { Join-Path $WidgetDir "AppxManifest.xml" }
Copy-Item $manifestSource (Join-Path $StagingDir "AppxManifest.xml") -Force
Copy-Item (Join-Path $WidgetDir "Assets\*.png") (Join-Path $StagingDir "Assets\") -Force
Copy-Item (Join-Path $WidgetDir "Public\*") (Join-Path $StagingDir "Public\") -Force -ErrorAction SilentlyContinue

# Incluir cualquier binario/winmd nativo generado junto al widget (ej. Microsoft.Gaming.XboxGameBar.winmd/dll)
Get-ChildItem $widgetOut -File | Where-Object {
    $_.Extension -in @(".dll", ".winmd", ".pri", ".xbf")
} | ForEach-Object {
    Copy-Item $_.FullName $StagingDir -Force
}
# Incluir Microsoft.Gaming.XboxGameBar.Private.winmd requerido por COM Metadata-Based Marshaling (ProxyStub)
$privateWinmd = Join-Path $WidgetDir "packages\Microsoft.Gaming.XboxGameBar\private\Microsoft.Gaming.XboxGameBar.Private.winmd"
if (Test-Path $privateWinmd) {
    Copy-Item $privateWinmd $StagingDir -Force
}

# 5. Empaquetar MSIX
Write-Host "[5/6] Empaquetando $MsixPath..." -ForegroundColor Cyan
& $envStatus.MakeAppx pack /d $StagingDir /p $MsixPath /o
if ($LASTEXITCODE -ne 0) { throw "makeappx pack falló." }

# 6. Crear/reusar certificado CodeSigning y firmar por huella SHA-256 (sin contraseñas en disco)
Write-Host "[6/6] Firmando paquete MSIX con certificado local..." -ForegroundColor Cyan
$now = Get-Date
$cert = Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert |
    Where-Object { $_.Subject -eq $CertSubject -and $_.NotAfter -gt $now.AddDays(7) } |
    Sort-Object NotAfter -Descending |
    Select-Object -First 1

if (-not $cert) {
    $cert = New-SelfSignedCertificate `
        -Type Custom `
        -Subject $CertSubject `
        -KeyUsage DigitalSignature `
        -FriendlyName "ZeroCrosshair Local MSIX Dev" `
        -CertStoreLocation "Cert:\CurrentUser\My" `
        -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")
}

Export-Certificate -Cert $cert -FilePath $CerPath -Force | Out-Null
& $envStatus.SignTool sign /fd SHA256 /sha1 $cert.Thumbprint $MsixPath
if ($LASTEXITCODE -ne 0) { throw "signtool sign falló." }

Write-Host "`nMSIX compilado y firmado correctamente:" -ForegroundColor Green
Write-Host "  Paquete : $MsixPath"
Write-Host "  Cert    : $CerPath (Thumbprint: $($cert.Thumbprint))"

if ($Install) {
    Write-Host "`nInstalando certificado de confianza e instalando MSIX..." -ForegroundColor Cyan
    Import-Certificate -FilePath $CerPath -CertStoreLocation "Cert:\LocalMachine\TrustedPeople" | Out-Null
    Import-Certificate -FilePath $CerPath -CertStoreLocation "Cert:\LocalMachine\Root" | Out-Null

    Get-Process -Name "zero_crosshair", "zero_crosshair_widget" -ErrorAction SilentlyContinue | Stop-Process -Force

    $existingPkgs = @()
    try {
        $existingPkgs = @(Get-AppxPackage -Name "ZeroCrosshair.TacticalOptics" -AllUsers -ErrorAction Stop)
    } catch {
        $existingPkgs = @(Get-AppxPackage -Name "ZeroCrosshair.TacticalOptics" -ErrorAction SilentlyContinue)
    }
    if ($existingPkgs.Count -eq 0) {
        $existingPkgs = @(Get-AppxPackage -Name "ZeroCrosshair.TacticalOptics" -ErrorAction SilentlyContinue)
    }
    foreach ($pkg in $existingPkgs) {
        if ($null -ne $pkg) {
            Write-Host "  Quitando paquete previo: $($pkg.PackageFullName)" -ForegroundColor DarkGray
            try {
                Remove-AppxPackage -Package $pkg.PackageFullName -AllUsers -ErrorAction Stop
            } catch {
                Remove-AppxPackage -Package $pkg.PackageFullName -ErrorAction SilentlyContinue
            }
        }
    }

    $vcLibsAppx = Join-Path ${env:ProgramFiles(x86)} "Microsoft SDKs\Windows Kits\10\ExtensionSDKs\Microsoft.VCLibs\14.0\AppX\Retail\x64\Microsoft.VCLibs.x64.14.00.appx"
    $addAppxParams = @{
        Path                     = $MsixPath
        ForceApplicationShutdown = $true
    }
    if (Test-Path $vcLibsAppx) {
        $addAppxParams.DependencyPath = @($vcLibsAppx)
        Write-Host "  Dependencia VCLibs detectada: $vcLibsAppx" -ForegroundColor DarkGray
    }
    Add-AppxPackage @addAppxParams

    # Instalar/actualizar el mini-servicio ETW bajo demanda (ZeroCrosshairFpsSvc)
    # usando su auto-instalador Win32 SCM nativo (--install-self) como única fuente de verdad.
    $fpsSvcSrc = Join-Path $RepoRoot "target\release\zero_crosshair_fps_svc.exe"
    if (Test-Path $fpsSvcSrc) {
        Write-Host "  Instalando servicio ETW bajo demanda ZeroCrosshairFpsSvc..." -ForegroundColor DarkGray
        $proc = Start-Process -FilePath $fpsSvcSrc -ArgumentList "--install-self" -Wait -PassThru -WindowStyle Hidden
        if ($proc.ExitCode -eq 0) {
            Write-Host "  ZeroCrosshairFpsSvc registrado (Manual / bajo demanda, 0% CPU cuando FPS esta apagado)." -ForegroundColor Green
        } else {
            Write-Warning "  zero_crosshair_fps_svc.exe --install-self devolvio codigo $($proc.ExitCode)."
        }
    }

    # Habilitar Game Bar en el usuario actual manteniendo TODAS las grabaciones en segundo plano apagadas.
    try {
        $dvrKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\GameDVR"
        $gcsKey = "HKCU:\System\GameConfigStore"
        New-Item -Path $dvrKey -Force | Out-Null
        New-Item -Path $gcsKey -Force | Out-Null
        Set-ItemProperty -Path $dvrKey -Name "AppCaptureEnabled" -Value 1 -Type DWord
        Set-ItemProperty -Path $dvrKey -Name "HistoricalCaptureEnabled" -Value 0 -Type DWord
        Set-ItemProperty -Path $dvrKey -Name "AudioCaptureEnabled" -Value 0 -Type DWord
        Set-ItemProperty -Path $dvrKey -Name "MicrophoneCaptureEnabled" -Value 0 -Type DWord
        Set-ItemProperty -Path $dvrKey -Name "CursorCaptureEnabled" -Value 0 -Type DWord
        Set-ItemProperty -Path $gcsKey -Name "GameDVR_Enabled" -Value 1 -Type DWord
    } catch {}

    Write-Host "Instalacion completada. FPS reales disponibles al instante (sin cerrar sesion). Abri ZeroCrosshair HUD." -ForegroundColor Green
}
