[CmdletBinding()]
param(
    [switch]$SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$PayloadDir = Join-Path $RepoRoot "target\installer\payload"
$IssPath = Join-Path $RepoRoot "installer\ZeroCrosshair.iss"

if (-not $SkipBuild) {
    Write-Host "[1/3] Compilando zero_crosshair.exe, zero_crosshair_fps_svc.exe y MSIX..." -ForegroundColor Cyan
    & (Join-Path $RepoRoot "scripts\build_gamebar_msix.ps1")
    if ($LASTEXITCODE -ne 0) { throw "build_gamebar_msix.ps1 fallo." }
}

Write-Host "[2/3] Preparando payload optimizado en $PayloadDir..." -ForegroundColor Cyan
if (Test-Path $PayloadDir) { Remove-Item -Recurse -Force $PayloadDir }
New-Item -ItemType Directory -Force -Path $PayloadDir | Out-Null

$mainExe = Join-Path $RepoRoot "target\release\zero_crosshair.exe"
$svcExe = Join-Path $RepoRoot "target\release\zero_crosshair_fps_svc.exe"
$msix = Join-Path $RepoRoot "target\msix\ZeroCrosshair_1.0.0.0_x64.msix"
$cer = Join-Path $RepoRoot "target\msix\ZeroCrosshairDev.cer"
$vcLibs = Join-Path ${env:ProgramFiles(x86)} "Microsoft SDKs\Windows Kits\10\ExtensionSDKs\Microsoft.VCLibs\14.0\AppX\Retail\x64\Microsoft.VCLibs.x64.14.00.appx"

foreach ($req in @($mainExe, $svcExe, $msix, $cer, $vcLibs)) {
    if (-not (Test-Path $req)) {
        throw "Falta archivo requerido para el instalador: $req"
    }
}

Copy-Item $mainExe $PayloadDir -Force
Copy-Item $svcExe $PayloadDir -Force
Copy-Item $msix $PayloadDir -Force
Copy-Item $cer $PayloadDir -Force
Copy-Item $vcLibs $PayloadDir -Force

# Script post-instalacion silencioso para el instalador: instala VCLibs solo si falta e instala el MSIX.
$postScript = @'
param([string]$GameBarDir)
$ErrorActionPreference = "SilentlyContinue"
$cer = Join-Path $GameBarDir "ZeroCrosshairDev.cer"
$msix = Join-Path $GameBarDir "ZeroCrosshair_1.0.0.0_x64.msix"
$vcLibs = Join-Path $GameBarDir "Microsoft.VCLibs.x64.14.00.appx"

if (Test-Path $cer) {
    Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\TrustedPeople" | Out-Null
    Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\Root" | Out-Null
}
Get-Process -Name "zero_crosshair","zero_crosshair_widget" | Stop-Process -Force
Get-AppxPackage -Name "ZeroCrosshair.TacticalOptics" | ForEach-Object { Remove-AppxPackage -Package $_.PackageFullName }

$hasVcLibs = $null -ne (Get-AppxPackage -Name "Microsoft.VCLibs.140.00" | Where-Object { $_.Architecture -eq "X64" })
if ((-not $hasVcLibs) -and (Test-Path $vcLibs)) {
    Add-AppxPackage -Path $msix -DependencyPath $vcLibs -ForceApplicationShutdown
} else {
    Add-AppxPackage -Path $msix -ForceApplicationShutdown
}
'@
Set-Content -Path (Join-Path $PayloadDir "install_gamebar_post.ps1") -Value $postScript -Encoding UTF8

Write-Host "[3/3] Buscando Inno Setup 6 (ISCC.exe)..." -ForegroundColor Cyan
$iscc = Get-Command iscc.exe -ErrorAction SilentlyContinue | ForEach-Object { $_.Source }
if (-not $iscc) {
    $candidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    )
    $iscc = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}

if (-not $iscc) {
    Write-Host "Payload listo en: $PayloadDir" -ForegroundColor Yellow
    Write-Host "Para generar target\installer\ZeroCrosshair_Setup.exe, instala Inno Setup 6 (1 vez):" -ForegroundColor Yellow
    Write-Host "  winget install --id JRSoftware.InnoSetup --exact" -ForegroundColor White
    Write-Host "Y luego volve a ejecutar: .\scripts\build_installer.ps1 -SkipBuild" -ForegroundColor White
    exit 0
}

& $iscc $IssPath
if ($LASTEXITCODE -ne 0) { throw "ISCC.exe fallo (codigo $LASTEXITCODE)." }
Write-Host "`nInstalador generado: $(Join-Path $RepoRoot 'target\installer\ZeroCrosshair_Setup.exe')" -ForegroundColor Green
