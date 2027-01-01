# 打包 PodBridge（Rust 版）：主程式 → PodBridge.msi → 安裝畫面 rust\setup（包著 MSI）= dist\PodBridge-Setup-<版本>.exe
# 用法：.\build.ps1（需要 PowerShell 7）
# 需要：Rust（MSVC）、Windows SDK（嵌入圖示用）、wix 5（dotnet tool install -g wix --version 5.0.2）
$ErrorActionPreference = "Stop"
$env:PATH += ";$HOME\.cargo\bin;$HOME\.dotnet\tools"
Set-Location $PSScriptRoot

function Invoke-Step([string]$name, [scriptblock]$cmd) {
    Write-Host "== $name" -ForegroundColor Cyan
    & $cmd
    if ($LASTEXITCODE -ne 0) { throw "$name 失敗（exit $LASTEXITCODE）" }
}

# 版本號寫在 rust\Cargo.toml 和 rust\setup\Cargo.toml，兩個要一樣。MSI 只吃純數字，"-dev" 這類後綴只在 MSI 去掉
function Get-CrateVersion([string]$toml) {
    if ((Get-Content $toml -Raw) -notmatch '(?m)^version\s*=\s*"((\d+\.\d+\.\d+)[^"]*)"') { throw "讀不到 $toml 的版本號" }
    $Matches[1], $Matches[2]
}
$version, $msiVersion = Get-CrateVersion rust\Cargo.toml
if ((Get-CrateVersion rust\setup\Cargo.toml)[0] -ne $version) { throw "rust\Cargo.toml 和 rust\setup\Cargo.toml 的版本號不一樣" }
Write-Host "版本 $version"

# 要在 rust\ 底下跑，才會套用 rust\.cargo\config.toml
Invoke-Step "cargo build --release" { Push-Location rust; try { cargo build --release } finally { Pop-Location } }

$product = "{$([guid]::NewGuid().ToString().ToUpper())}"
$msi = "$PSScriptRoot\rust\target\PodBridge.msi"
Invoke-Step "MSI" {
    wix build installer\Package.wxs -arch x64 -d Version=$msiVersion -d FullVersion=$version -d ProductCode=$product `
        -d Exe=rust\target\release\PodBridge.exe -wx -pdbtype none -o $msi
}
# ICE61：刻意允許同版本重裝。ICE91：刻意只裝給目前的使用者
Invoke-Step "檢查 MSI" { wix msi validate -sice ICE61 -sice ICE91 -wx $msi }

$env:PODBRIDGE_MSI = $msi
$env:PODBRIDGE_PRODUCT = $product
try {
    Invoke-Step "Setup.exe" { Push-Location rust\setup; try { cargo build --release } finally { Pop-Location } }
} finally { Remove-Item Env:PODBRIDGE_MSI, Env:PODBRIDGE_PRODUCT }
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item rust\setup\target\release\podbridge-setup.exe dist\PodBridge-Setup-$version.exe -Force
Write-Host "完成：dist\PodBridge-Setup-$version.exe" -ForegroundColor Green
