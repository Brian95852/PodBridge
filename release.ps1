# 發版：在這台電腦打包、測試，再把檔案上傳成 GitHub Release。已安裝的 PodBridge 會自動更新到這一版
# 用法：先把 rust\Cargo.toml 和 rust\setup\Cargo.toml 的版本改成正式版號（例如 3.0.0）並 push，再執行 .\release.ps1
# 需要：build.ps1 的工具，以及登入過的 GitHub CLI（gh）
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot
$env:PATH += ";$HOME\.cargo\bin"
# 一定要指定，不然 gh 可能會選到原作者的 upstream
$repo = "Brian95852/PodBridge"

if ((Get-Content rust\Cargo.toml -Raw) -notmatch '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"') { throw "rust\Cargo.toml 不是正式版號（例如 3.0.0，不能有 -dev）" }
$tag = "v$($Matches[1])"
if (git status --porcelain) { throw "還有沒 commit 的改動" }
git fetch -q origin main
if ($LASTEXITCODE -ne 0) { throw "連不到 GitHub" }
$commit = git rev-parse HEAD
if ($commit -ne (git rev-parse origin/main)) { throw "目前的版本和 GitHub 的 main 不一樣，請先 push" }
if (git ls-remote --tags origin "refs/tags/$tag") { throw "$tag 已經發佈過" }

foreach ($folder in "rust", "rust\setup") {
    Push-Location $folder
    try {
        cargo clippy --all-targets --locked -- -D warnings
        if ($LASTEXITCODE -ne 0) { throw "$folder Lint 失敗" }
        cargo test --locked
        if ($LASTEXITCODE -ne 0) { throw "$folder 測試失敗" }
    } finally { Pop-Location }
}
.\build.ps1

# 檔名固定：README 的下載連結找 PodBridge-Setup.exe，自動更新找 PodBridge.exe
$out = "dist\$tag"
New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item "dist\PodBridge-Setup-$($tag.TrimStart('v')).exe" $out\PodBridge-Setup.exe -Force
Copy-Item rust\target\release\PodBridge.exe $out -Force
$extension = (Get-Content BrowserExtension\manifest.json -Raw | ConvertFrom-Json).version
Compress-Archive BrowserExtension\* "$out\PodBridge-BrowserExtension-$extension.zip" -Force

$hash = (Get-FileHash $out\PodBridge-Setup.exe).Hash
gh release create $tag (Get-ChildItem $out -File).FullName -R $repo --target $commit --title "PodBridge $($tag.TrimStart('v'))" --notes "SHA-256 of PodBridge-Setup.exe: ``$hash``"
if ($LASTEXITCODE -ne 0) { throw "發佈失敗" }
Write-Host "完成：$tag 已發佈" -ForegroundColor Green
