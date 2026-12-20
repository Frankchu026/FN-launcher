# Compila el launcher y genera el instalador: dist\FN-Launcher-Setup-<versión>.exe
# También copia el exe suelto versionado: dist\FN-Launcher-<versión>.exe
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

if (-not (Test-Path "assets\bg.jpg") -and -not (Test-Path "assets\bg.png") -and -not (Test-Path "assets\bg.webp")) {
    Write-Warning "No hay assets\bg.(jpg|png|webp): el launcher saldrá con el fondo degradado por defecto."
}

cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build falló" }

# La versión siempre sale de Cargo.toml.
$m = Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
if (-not $m) { throw "No se encontró la versión en Cargo.toml" }
$version = $m.Matches[0].Groups[1].Value

New-Item -ItemType Directory -Force -Path "dist" | Out-Null
Copy-Item "target\release\fn-launcher.exe" "dist\FN-Launcher-$version.exe" -Force
Write-Host "Exe suelto: dist\FN-Launcher-$version.exe"

function Find-Iscc {
    @("$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
      "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
      "$env:ProgramFiles\Inno Setup 6\ISCC.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
}

$iscc = Find-Iscc
if (-not $iscc) {
    Write-Host "Instalando Inno Setup con winget..."
    winget install --id JRSoftware.InnoSetup -e --silent --accept-package-agreements --accept-source-agreements
    $iscc = Find-Iscc
}
if (-not $iscc) { throw "No se encontró Inno Setup (ISCC.exe). Instálalo desde https://jrsoftware.org/isdl.php" }

# La versión del instalador siempre es la de Cargo.toml (override: /DAppVersion=x).
& $iscc "/DAppVersion=$version" "installer\fn-launcher.iss"
if ($LASTEXITCODE -ne 0) { throw "Inno Setup falló" }
Write-Host "Listo: dist\FN-Launcher-Setup-$version.exe"
