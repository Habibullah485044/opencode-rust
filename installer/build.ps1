# Builds dist\HabiCode-Setup-<version>.exe: the release program, then the
# installer around it. Run from anywhere:
#   powershell -ExecutionPolicy Bypass -File installer\build.ps1
# Add -SkipBuild to reuse the last release build.
# Add -Tester for the friends' test version (cargo feature "tester"): the Habi
# Code address and the test key from Desktop\habi-tester.txt are built in and
# cannot be changed in the app. Output: dist\HabiCode-TestVersion-<version>.exe
param([switch]$SkipBuild, [switch]$Tester)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$target = 'x86_64-pc-windows-msvc'

$features = @()
if ($Tester) {
    $t = Get-Content (Join-Path $env:USERPROFILE 'Desktop\habi-tester.txt') -Raw
    function Pick($label) { if ($t -match "(?m)^$label\s*:\s*(\S+)") { return $Matches[1] } else { throw "habi-tester.txt has no '$label' line" } }
    $env:HABI_TESTER_KEY = Pick 'Key'
    $env:HABI_TESTER_BASE_URL = Pick 'Base URL'
    $env:HABI_TESTER_MODEL = Pick 'Model'
    $env:HABI_TESTER_UNTIL = Pick 'Key expires'
    $features = @('--features', 'tester')
    'Building the TEST VERSION (locked to Habi Code until ' + $env:HABI_TESTER_UNTIL + ')'
}

if (-not $SkipBuild) {
    # +crt-static: the Microsoft C runtime goes inside the .exe, so PCs without
    # the Visual C++ Redistributable still run it. --remap-path-prefix keeps
    # this machine's folder names out of the program. --target keeps these
    # flags off build scripts and proc macros. (CARGO_ENCODED_RUSTFLAGS
    # because the folder name has a space.)
    $sep = [char]0x1f
    $flags = @(
        '-Ctarget-feature=+crt-static',
        "--remap-path-prefix=$env:USERPROFILE=~",
        "--remap-path-prefix=$(Split-Path -Parent $root)=build"
    )
    $env:CARGO_ENCODED_RUSTFLAGS = $flags -join $sep
    cargo build --release --target $target --bins @features
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
}

$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 is not installed (winget install JRSoftware.InnoSetup)' }

# Inno Setup always writes HabiCode-Setup-<version>.exe: in -Tester mode,
# keep an existing normal installer aside and put it back afterwards.
$normal = Join-Path $root "dist\HabiCode-Setup-$version.exe"
$kept = "$normal.keep"
if ($Tester -and (Test-Path $normal)) { Move-Item -Force $normal $kept }

& $iscc "/DAppVersion=$version" "installer\habi.iss"
if ($LASTEXITCODE -ne 0) {
    if ($Tester -and (Test-Path $kept)) { Move-Item -Force $kept $normal }
    throw "ISCC failed ($LASTEXITCODE)"
}

$name = "HabiCode-Setup-$version.exe"
$setup = Join-Path $root "dist\$name"
if ($Tester) {
    # The normal installer name stays for real releases.
    $name = "HabiCode-TestVersion-$version.exe"
    Move-Item -Force $setup (Join-Path $root "dist\$name")
    $setup = Join-Path $root "dist\$name"
    if (Test-Path $kept) { Move-Item -Force $kept $normal }
    Remove-Item Env:HABI_TESTER_KEY
}
$hash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
"$hash  $name" | Set-Content -Encoding ascii "$setup.sha256"
"Built $setup ($([math]::Round((Get-Item $setup).Length / 1MB, 1)) MB)"
"SHA-256 $hash"
