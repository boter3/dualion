# Builds the portable app, packs it into a clean ZIP and signs it, so that
# installed copies accept it as an update. Publishes nothing.
param(
  [string]$Key = (Join-Path $HOME '.dualion-signing\dualion-fork.key')
)
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not (Test-Path -LiteralPath $Key)) {
  throw "The signing key was not found: $Key. Restore it from your backup; installed copies accept no other key."
}

$upstream = (Get-Content -LiteralPath (Join-Path $repoRoot 'package.json') -Raw | ConvertFrom-Json).version
$source = Get-Content -LiteralPath (Join-Path $repoRoot 'src-tauri\src\update.rs') -Raw
if ($source -notmatch 'const FORK_REVISION: u64 = (\d+);') {
  throw 'FORK_REVISION was not found in update.rs.'
}
$version = "$upstream-$($Matches[1])"

& (Join-Path $PSScriptRoot 'build-portable.ps1')

$out = Join-Path $repoRoot 'src-tauri\target\fork-release'
$zip = Join-Path $out "Dualion-fork_${version}_x64_portable.zip"
$temp = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString())
$stage = Join-Path $temp 'Dualion'

Push-Location $repoRoot
try {
  # Never pack the portable folder itself: it holds personal settings and data.
  New-Item -ItemType Directory -Path $stage, $out -Force | Out-Null
  Copy-Item -LiteralPath (Join-Path $repoRoot 'src-tauri\target\release\Dualion.exe') -Destination $stage
  Copy-Item -LiteralPath (Join-Path $repoRoot 'LICENSE') -Destination $stage
  New-Item -ItemType File -Path (Join-Path $stage 'portable.dat') | Out-Null
  Compress-Archive -Path $stage -DestinationPath $zip -Force

  # The key has no password. An empty argument gets lost on the way to npx.
  $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ''
  & npx.cmd tauri signer sign --private-key-path $Key --password= --app-version $version $zip | Out-Null
  if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath "$zip.sig")) {
    throw 'Signing failed.'
  }
}
finally {
  Pop-Location
  Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host "Release files for the tag fork-v${version}:"
Write-Host "  $zip"
Write-Host "  $zip.sig"
