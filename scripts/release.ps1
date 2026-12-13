# Build and publish a release straight from this machine (no CI round-trip).
#
#   pwsh scripts/release.ps1            # release the version in Cargo.toml
#   pwsh scripts/release.ps1 -Bump      # bump the patch version first, commit it, then release
#
# Produces the asset contract the installer/updater rely on:
#   MCAP.exe, MCAP.exe.sha256 (hex only), MCAP-Setup.exe, install.ps1
param([switch]$Bump)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$toml = Get-Content Cargo.toml -Raw
$m = [regex]::Match($toml, '(?m)^version = "(\d+)\.(\d+)\.(\d+)"')
if (-not $m.Success) { throw "no [workspace.package] version in Cargo.toml" }
$ver = "$($m.Groups[1].Value).$($m.Groups[2].Value).$($m.Groups[3].Value)"
if ($Bump) {
    $ver = "$($m.Groups[1].Value).$($m.Groups[2].Value).$([int]$m.Groups[3].Value + 1)"
    $toml = $toml.Remove($m.Index, $m.Length).Insert($m.Index, "version = `"$ver`"")
    [IO.File]::WriteAllText("$root\Cargo.toml", $toml)
}
$tag = "v$ver"
Write-Host "Releasing $tag"

cargo build --release -p mcap -p mcap-setup
if ($LASTEXITCODE -ne 0) { throw "build failed" }

if ($Bump -or (git status --porcelain Cargo.toml Cargo.lock)) {
    git add Cargo.toml Cargo.lock
    git commit -q -m "Release $tag"
}
git push -q origin HEAD
git tag -f $tag | Out-Null
git push -q -f origin $tag

$dist = Join-Path $root "target\dist"
Remove-Item -Recurse -Force $dist -ErrorAction SilentlyContinue
New-Item -ItemType Directory $dist | Out-Null
Copy-Item target\release\mcap.exe "$dist\MCAP.exe"
Copy-Item target\release\mcap-setup.exe "$dist\MCAP-Setup.exe"
Copy-Item scripts\install.ps1 "$dist\install.ps1"
$hash = (Get-FileHash "$dist\MCAP.exe" -Algorithm SHA256).Hash.ToLower()
[IO.File]::WriteAllText("$dist\MCAP.exe.sha256", $hash, [Text.Encoding]::ASCII)

gh release delete $tag --yes 2>$null | Out-Null
gh release create $tag "$dist\MCAP.exe" "$dist\MCAP.exe.sha256" "$dist\MCAP-Setup.exe" "$dist\install.ps1" --title "MCAP $ver" --generate-notes --latest
if ($LASTEXITCODE -ne 0) { throw "gh release create failed" }
Write-Host "Published $tag  (sha256 $hash)"
