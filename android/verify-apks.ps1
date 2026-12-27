param([string]$Sdk = (Join-Path $env:LOCALAPPDATA 'Android\Sdk'))

$ErrorActionPreference = 'Stop'
$tools = Join-Path $Sdk 'build-tools\35.0.0'
$llvm = Join-Path $Sdk 'ndk\28.2.13676358\toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-readelf.exe'
$jdkHint = Join-Path $env:LOCALAPPDATA 'MaimaiBuildTools\jdk-home.txt'
if (Test-Path -LiteralPath $jdkHint) {
    $env:JAVA_HOME = (Get-Content -LiteralPath $jdkHint -Raw).Trim()
}
Add-Type -AssemblyName System.IO.Compression.FileSystem
$apkRoot = Join-Path $PSScriptRoot 'app\build\outputs\apk'
$debugDigests = [System.Collections.Generic.List[string]]::new()
$cases = @(
    @{ Path = 'offline\debug\app-offline-debug.apk'; Internet = $false; Signed = $true; Package = 'app.maimai.qr' },
    @{ Path = 'experimental\debug\app-experimental-debug.apk'; Internet = $true; Signed = $true; Package = 'app.maimai.qr.experimental' },
    @{ Path = 'offline\release\app-offline-release-unsigned.apk'; Internet = $false; Signed = $false; Package = 'app.maimai.qr' }
)
foreach ($case in $cases) {
    $apk = (Resolve-Path -LiteralPath (Join-Path $apkRoot $case.Path)).Path
    $manifest = & (Join-Path $tools 'aapt2.exe') dump permissions $apk
    if ($LASTEXITCODE -ne 0 -or ($manifest -notcontains "package: $($case.Package)") -or
        [bool]($manifest -match 'android\.permission\.INTERNET') -ne $case.Internet) {
        throw "Unexpected manifest: $($case.Path)"
    }
    & (Join-Path $tools 'zipalign.exe') -c -P 16 4 $apk
    if ($LASTEXITCODE -ne 0) { throw "APK 16 KiB ZIP alignment failed: $($case.Path)" }
    $lib = Join-Path ([IO.Path]::GetTempPath()) ("maimai-" + [guid]::NewGuid() + '.so')
    try {
        $archive = [IO.Compression.ZipFile]::OpenRead($apk)
        try {
            $entries = @($archive.Entries | Where-Object { $_.FullName -like 'lib/*' })
            if ($entries.Count -ne 1 -or $entries[0].FullName -ne 'lib/arm64-v8a/libmaimai_bridge.so') {
                throw "Unexpected native libraries: $($case.Path)"
            }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entries[0], $lib)
        } finally { $archive.Dispose() }
        $headers = & $llvm -h -W -l $lib
        if ($LASTEXITCODE -ne 0 -or -not ($headers -match 'Machine:\s+AArch64')) {
            throw "ELF is not AArch64: $($case.Path)"
        }
        $segments = @($headers -match '^\s*LOAD\s')
        if ($segments.Count -eq 0) { throw "No ELF LOAD segment: $($case.Path)" }
        foreach ($segment in $segments) {
            $cells = $segment.Trim() -split '\s+'
            $offset = [Convert]::ToUInt64($cells[1].Substring(2), 16)
            $address = [Convert]::ToUInt64($cells[2].Substring(2), 16)
            $align = [Convert]::ToUInt64($cells[-1].Substring(2), 16)
            if ($align -lt 16384 -or ($offset % 16384) -ne ($address % 16384)) {
                throw "ELF LOAD segment is not 16 KiB aligned: $segment"
            }
        }
    } finally {
        if (Test-Path -LiteralPath $lib) { Remove-Item -LiteralPath $lib }
    }
    $signature = & (Join-Path $tools 'apksigner.bat') verify --verbose --print-certs $apk 2>&1
    $signed = $LASTEXITCODE -eq 0
    if ($signed -ne $case.Signed) { throw "Unexpected APK signing state: $($case.Path)" }
    if ($signed) {
        if (-not ($signature -match '^Verified using v2 .*: true$') -or
            -not ($signature -match 'certificate DN: .*CN=Android Debug')) {
            throw "Debug APK is missing the Android Debug v2 signature: $($case.Path)"
        }
        $digest = $signature | Select-String '^Signer #1 certificate SHA-256 digest: ' | Select-Object -First 1
        if (-not $digest) { throw "Missing debug certificate digest" }
        $debugDigests.Add($digest.Line)
    } elseif (-not ($signature -match 'Missing META-INF/MANIFEST.MF')) {
        throw "Offline release does not look like a normal unsigned APK: $signature"
    }
    Write-Output "$($case.Package) internet=$($case.Internet) debugSigned=$signed ELF_LOAD=$($segments.Count) aligned=16KiB"
}
if ($debugDigests[0] -ne $debugDigests[1]) { throw 'Debug APK certificates differ.' }
$mapping = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot 'app\build\outputs\mapping\offlineRelease\mapping.txt')).Path
foreach ($name in @('NativeBridge', 'NativeHost')) {
    $pattern = "^app\.maimai\.qr\.$name -> app\.maimai\.qr\.$name" + ':$'
    if (-not (Select-String -Quiet -LiteralPath $mapping -Pattern $pattern)) { throw "R8 changed $name" }
}
$analyzer = Join-Path $Sdk 'cmdline-tools\19.0\bin\apkanalyzer.bat'
if (-not (Test-Path -LiteralPath $analyzer)) { $analyzer = Join-Path $Sdk 'cmdline-tools\latest\bin\apkanalyzer.bat' }
$compiled = & $analyzer dex packages --defined-only $apk
if ($LASTEXITCODE -ne 0) { throw 'Could not inspect the minified DEX.' }
$signatureList = @(
    'NativeBridge long nativeCreate(app.maimai.qr.NativeHost,boolean)',
    'NativeBridge int nativeSetForeground(long,boolean)',
    'NativeBridge void nativeClose(long)',
    'NativeBridge int nativeStartLogin(long,boolean)',
    'NativeBridge int nativeRestoreSession(long)',
    'NativeBridge int nativeCancel(long)',
    'NativeBridge int nativeLoadOfficialMenu(long,java.lang.String)',
    'NativeBridge int nativeRequestGameQr(long,int,int,boolean)',
    'NativeBridge int nativeFetchImage(long,java.lang.String)',
    'NativeBridge int nativeShowFixture(long,byte[])',
    'NativeBridge int nativeOfflineDiagnostics(long)',
    'NativeHost void onNativeEvent(java.lang.String,java.lang.String,byte[])',
    'NativeHost byte[] loadNativeData(int)',
    'NativeHost boolean saveNativeData(int,byte[])',
    'NativeHost boolean runNativeStorageDiagnostics()'
)
foreach ($signature in $signatureList) {
    $pattern = [regex]::Escape("app.maimai.qr.$signature") + '$'
    if (-not ($compiled -match $pattern)) { throw "R8 removed or changed $signature" }
}
Write-Output 'R8 JNI mapping and both Debug signing certificates verified.'
