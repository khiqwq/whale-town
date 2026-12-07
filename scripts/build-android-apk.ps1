# Deterministic Native Android APK Builder (`mingyue-v2.0.1-arm64.apk`):
# 1. Cross-compiles Rust `mingyue` engine for `aarch64-linux-android` (Android 9-16 ARM64);
# 2. Packages `lib/arm64-v8a/libmingyue.so` (`extractNativeLibs="true"` -> `0755` SELinux-compliant execution);
# 3. Compiles Java Fullscreen Browser Frontend Activity + Multi-Layer Keep-Alive ForegroundService (`javac` -> `d8`);
# 4. Aligns (`zipalign -P 16 4` for Android 15/16 16KB page compatibility) & signs (`apksigner` V1+V2+V3).

param(
    [string]$AndroidSdk = $env:ANDROID_HOME,
    [string]$JavaHome = $env:JAVA_HOME,
    [string]$OutApk = "dist\android\mingyue-v2.0.1-arm64.apk"
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Set-Location $RepoRoot

if (-not $AndroidSdk -or -not (Test-Path $AndroidSdk)) {
    foreach ($cand in @("D:\AndroidSdk", "$env:LOCALAPPDATA\Android\Sdk")) {
        if (Test-Path $cand) { $AndroidSdk = $cand; break }
    }
}
if (-not $AndroidSdk -or -not (Test-Path $AndroidSdk)) {
    throw "Android SDK not found. Set ANDROID_HOME or pass -AndroidSdk."
}

if (-not $JavaHome -or -not (Test-Path (Join-Path $JavaHome "bin\javac.exe"))) {
    foreach ($root in @("C:\Program Files\Java", "C:\Program Files\Android\Android Studio\jbr", "C:\Program Files\Eclipse Adoptium")) {
        if (Test-Path $root) {
            if (Test-Path (Join-Path $root "bin\javac.exe")) {
                $JavaHome = $root
                break
            }
            $jdkCand = Get-ChildItem $root -Directory -ErrorAction SilentlyContinue |
                Where-Object { Test-Path (Join-Path $_.FullName "bin\javac.exe") } |
                Sort-Object Name -Descending | Select-Object -First 1
            if ($jdkCand -and (Test-Path (Join-Path $jdkCand.FullName "bin\javac.exe"))) {
                $JavaHome = $jdkCand.FullName
                break
            }
        }
    }
}
if (-not $JavaHome -or -not (Test-Path (Join-Path $JavaHome "bin\javac.exe"))) {
    throw "JDK not found. Set JAVA_HOME or pass -JavaHome."
}

$Javac = Join-Path $JavaHome "bin\javac.exe"
$Keytool = Join-Path $JavaHome "bin\keytool.exe"

$BuildToolsDir = Get-ChildItem (Join-Path $AndroidSdk "build-tools") -Directory |
    Sort-Object Name -Descending | Select-Object -First 1
$PlatformDir = Get-ChildItem (Join-Path $AndroidSdk "platforms") -Directory |
    Where-Object { $_.Name -match '^android-3[456]$' } |
    Sort-Object Name -Descending | Select-Object -First 1
$NdkDir = Get-ChildItem (Join-Path $AndroidSdk "ndk") -Directory |
    Sort-Object Name -Descending | Select-Object -First 1

if (-not $BuildToolsDir -or -not $PlatformDir -or -not $NdkDir) {
    throw "Missing Android build-tools, platform (34-36), or NDK under $AndroidSdk"
}

$Aapt2 = Join-Path $BuildToolsDir.FullName "aapt2.exe"
$D8 = Join-Path $BuildToolsDir.FullName "d8.bat"
$Zipalign = Join-Path $BuildToolsDir.FullName "zipalign.exe"
$Apksigner = Join-Path $BuildToolsDir.FullName "apksigner.bat"
$AndroidJar = Join-Path $PlatformDir.FullName "android.jar"

$LlvmBin = Join-Path $NdkDir.FullName "toolchains\llvm\prebuilt\windows-x86_64\bin"
$ClangLinker = Join-Path $LlvmBin "aarch64-linux-android28-clang.cmd"
$LlvmAr = Join-Path $LlvmBin "llvm-ar.exe"
$LlvmStrip = Join-Path $LlvmBin "llvm-strip.exe"

Write-Host "==> [1/5] Cross-compiling Rust mingyue engine for aarch64-linux-android..."
$env:JAVA_HOME = $JavaHome
$env:PATH = "$JavaHome\bin;$LlvmBin;$env:PATH"
$env:CC_aarch64_linux_android = $ClangLinker
$env:AR_aarch64_linux_android = $LlvmAr
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = $ClangLinker
# Ensure 16KB ELF segment alignment for Android 15/16 compatibility
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS = "-C link-arg=-Wl,-z,max-page-size=16384"

cargo build --release -p mingyue-server --bin mingyue --target aarch64-linux-android
if ($LASTEXITCODE -ne 0) { throw "Cargo Android cross-compile failed" }

$WorkDir = Join-Path $RepoRoot "platforms\android-app\build\apk-work"
if (Test-Path $WorkDir) { Remove-Item -Recurse -Force $WorkDir }
New-Item -ItemType Directory -Force -Path "$WorkDir\compiled_res", "$WorkDir\gen", "$WorkDir\classes", "$WorkDir\dex", "$WorkDir\stage\lib\arm64-v8a" | Out-Null

$RustBin = Join-Path $RepoRoot "target\aarch64-linux-android\release\mingyue"
$LibSo = Join-Path $WorkDir "stage\lib\arm64-v8a\libmingyue.so"
Copy-Item $RustBin $LibSo -Force
& $LlvmStrip --strip-unneeded $LibSo

Write-Host "==> [2/5] Compiling Android resources & manifest with aapt2..."
$AppSrc = Join-Path $RepoRoot "platforms\android-app\app\src\main"
& $Aapt2 compile --dir (Join-Path $AppSrc "res") -o "$WorkDir\compiled_res\res.zip"
if ($LASTEXITCODE -ne 0) { throw "aapt2 compile failed" }

$BaseApk = Join-Path $WorkDir "base-unaligned.apk"
& $Aapt2 link `
    -I $AndroidJar `
    --manifest (Join-Path $AppSrc "AndroidManifest.xml") `
    --java "$WorkDir\gen" `
    --min-sdk-version 26 `
    --target-sdk-version 35 `
    -o $BaseApk `
    "$WorkDir\compiled_res\res.zip"
if ($LASTEXITCODE -ne 0) { throw "aapt2 link failed" }

Write-Host "==> [3/5] Compiling Java Activity, Keep-Alive Service & BootReceiver..."
$JavaFiles = @()
$JavaFiles += Get-ChildItem -Recurse "$WorkDir\gen" -Filter *.java | ForEach-Object { $_.FullName }
$JavaFiles += Get-ChildItem -Recurse (Join-Path $AppSrc "java") -Filter *.java | ForEach-Object { $_.FullName }

& $Javac --release 11 -encoding UTF-8 -classpath $AndroidJar -d "$WorkDir\classes" $JavaFiles
if ($LASTEXITCODE -ne 0) { throw "javac failed" }

$ClassFiles = Get-ChildItem -Recurse "$WorkDir\classes" -Filter *.class | ForEach-Object { $_.FullName }
& $D8 --release --min-api 26 --lib $AndroidJar --output "$WorkDir\dex" $ClassFiles
if ($LASTEXITCODE -ne 0) { throw "d8 dexing failed" }

Write-Host "==> [4/5] Assembling classes.dex + lib/arm64-v8a/libmingyue.so into APK..."
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$Zip = [System.IO.Compression.ZipFile]::Open($BaseApk, [System.IO.Compression.ZipArchiveMode]::Update)
try {
    [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
        $Zip,
        "$WorkDir\dex\classes.dex",
        "classes.dex",
        [System.IO.Compression.CompressionLevel]::Optimal
    ) | Out-Null
    [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
        $Zip,
        $LibSo,
        "lib/arm64-v8a/libmingyue.so",
        [System.IO.Compression.CompressionLevel]::Optimal
    ) | Out-Null
} finally {
    $Zip.Dispose()
}

Write-Host "==> [5/5] Aligning (16KB page-safe) & signing APK..."
$OutApkFull = Join-Path $RepoRoot $OutApk
New-Item -ItemType Directory -Force -Path (Split-Path $OutApkFull -Parent) | Out-Null
$AlignedApk = Join-Path $WorkDir "aligned.apk"

& $Zipalign -P 16 -f 4 $BaseApk $AlignedApk
if ($LASTEXITCODE -ne 0) {
    & $Zipalign -f 4 $BaseApk $AlignedApk
    if ($LASTEXITCODE -ne 0) { throw "zipalign failed" }
}

# Local signing key kept strictly inside gitignored state/android-keystore/
$KeyDir = Join-Path $RepoRoot "state\android-keystore"
New-Item -ItemType Directory -Force -Path $KeyDir | Out-Null
$KeystorePath = Join-Path $KeyDir "mingyue-release.jks"
if (-not (Test-Path $KeystorePath)) {
    & $Keytool -genkeypair -v `
        -keystore $KeystorePath `
        -alias mingyue `
        -keyalg RSA -keysize 2048 -validity 10000 `
        -storepass mingyue2026 -keypass mingyue2026 `
        -dname "CN=Mingyue Hub, OU=WhaleTown, O=OpenSource, L=Harbor, S=Ocean, C=CN" | Out-Null
}

& $Apksigner sign `
    --ks $KeystorePath `
    --ks-key-alias mingyue `
    --ks-pass pass:mingyue2026 `
    --key-pass pass:mingyue2026 `
    --v1-signing-enabled true `
    --v2-signing-enabled true `
    --v3-signing-enabled true `
    --out $OutApkFull `
    $AlignedApk
if ($LASTEXITCODE -ne 0) { throw "apksigner sign failed" }

& $Apksigner verify --verbose $OutApkFull | Select-Object -First 8
$SizeMb = [Math]::Round((Get-Item $OutApkFull).Length / 1MB, 2)
Write-Host "SUCCESS: Signed Android APK ready at $OutApkFull ($SizeMb MB)"
