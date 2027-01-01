# Descarga en la carpeta voz/ lo que los bots necesitan para escuchar y hablar.
#
#   powershell -ExecutionPolicy Bypass -File scripts\instalar-voz.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\instalar-voz.ps1 -Modelo base
#
# Solo descarga lo que falte. Para quitarlo todo, borra la carpeta voz.

param(
    [ValidateSet("tiny", "base", "small", "medium", "large")]
    [string]$Modelo = "small"
)

$ErrorActionPreference = "Stop"
# Sin esto las descargas grandes van muy lentas en Windows PowerShell
$ProgressPreference = "SilentlyContinue"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$Voz = Join-Path (Split-Path -Parent $PSScriptRoot) "voz"
$Voces = Join-Path $Voz "voces"
$Whisper = Join-Path $Voz "whisper"
New-Item -ItemType Directory -Force -Path $Voces, $Whisper | Out-Null

function Test-Huella($Archivo, $Sha256) {
    return (-not $Sha256) -or ((Get-FileHash -Algorithm SHA256 $Archivo).Hash -eq $Sha256)
}

function Get-Archivo($Url, $Destino, $Sha256) {
    if ((Test-Path $Destino) -and (Test-Huella $Destino $Sha256)) {
        Write-Host "Ya estaba: $(Split-Path -Leaf $Destino)"
        return
    }
    Write-Host "Descargando $(Split-Path -Leaf $Destino)..."
    # Con otro nombre hasta terminar, para no confundir una descarga cortada con una buena
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile "$Destino.parcial"
    if (-not (Test-Huella "$Destino.parcial" $Sha256)) {
        Remove-Item -Force "$Destino.parcial"
        throw "La descarga de $(Split-Path -Leaf $Destino) no coincide con la esperada. No se ha instalado."
    }
    Move-Item -Force "$Destino.parcial" $Destino
}

function Get-Programa($Url, $Sha256, $Carpeta, $Ejecutable, $Destino) {
    if (Test-Path (Join-Path $Destino $Ejecutable)) {
        Write-Host "Ya estaba: $Ejecutable"
        return
    }
    $Zip = Join-Path $Voz "descarga.zip"
    $Temporal = Join-Path $Voz "descarga"
    Remove-Item -Recurse -Force $Zip, $Temporal -ErrorAction SilentlyContinue
    Get-Archivo $Url $Zip $Sha256
    Expand-Archive -Path $Zip -DestinationPath $Temporal
    New-Item -ItemType Directory -Force -Path $Destino | Out-Null
    Copy-Item -Recurse -Force (Join-Path (Join-Path $Temporal $Carpeta) "*") $Destino
    Remove-Item -Recurse -Force $Zip, $Temporal
    Write-Host "Instalado: $Ejecutable"
}

Get-Programa `
    "https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_windows_amd64.zip" `
    "f3c58906402b24f3a96d92145f58acba6d86c9b5db896d207f78dc80811efcea" `
    "piper" "piper.exe" (Join-Path $Voz "piper")

Get-Programa `
    "https://github.com/ggml-org/whisper.cpp/releases/download/v1.9.2/whisper-bin-x64.zip" `
    "49dcc16de826f20bd53d44f947a1ae49dfa81f86cad67a64d80820cb192d674a" `
    "Release" "whisper-cli.exe" $Whisper

$Voz1 = "es_ES-sharvard-medium"
# v1.0.0 y no main: las voces nuevas no funcionan con este Piper
$Origen = "https://huggingface.co/rhasspy/piper-voices/resolve/v1.0.0/es/es_ES/sharvard/medium"
Get-Archivo "$Origen/$Voz1.onnx.json" (Join-Path $Voces "$Voz1.onnx.json") `
    "7438c9b699c72b0c3388dae1b68d3f364dc66a2150fe554a1c11f03372957b2c"
Get-Archivo "$Origen/$Voz1.onnx" (Join-Path $Voces "$Voz1.onnx") `
    "40febfb1679c69a4505ff311dc136e121e3419a13a290ef264fdf43ddedd0fb1"

$Nombre = switch ($Modelo) {
    "large" { "large-v3-turbo" }
    "small" { "small-q5_1" }
    default { $Modelo }
}
Get-Archivo "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-$Nombre.bin" `
    (Join-Path $Whisper "ggml-$Nombre.bin")

Write-Host ""
Write-Host "Listo. Ya puedes abrir la aplicacion."
if ($Modelo -ne "small") {
    Write-Host "Pon whisper_model = `"$Modelo`" en streammind_config\config\default.toml"
}
