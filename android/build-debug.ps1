param(
    [switch]$RunUnitTests,
    [ValidateSet('Offline', 'Experimental')][string]$Mode = 'Offline',
    [switch]$VerifyRelease
)

$ErrorActionPreference = 'Stop'
$env:Path = (Join-Path $env:USERPROFILE '.cargo\bin') + ';' + $env:Path
if (-not $env:ANDROID_HOME) {
    $env:ANDROID_HOME = Join-Path $env:LOCALAPPDATA 'Android\Sdk'
}
if (-not $env:ANDROID_NDK_HOME) {
    $env:ANDROID_NDK_HOME = Join-Path $env:ANDROID_HOME 'ndk\28.2.13676358'
}
$jdkHint = Join-Path $env:LOCALAPPDATA 'MaimaiBuildTools\jdk-home.txt'
if (Test-Path -LiteralPath $jdkHint) {
    $env:JAVA_HOME = (Get-Content -LiteralPath $jdkHint -Raw).Trim()
}
if (-not $env:JAVA_HOME -or -not (Test-Path -LiteralPath (Join-Path $env:JAVA_HOME 'bin\java.exe'))) {
    throw 'Set JAVA_HOME to JDK 17.'
}
$jvm = & (Join-Path $env:JAVA_HOME 'bin\java.exe') --version
if ($LASTEXITCODE -ne 0 -or $jvm[0] -notmatch '^\S+ 17\.') {
    throw 'Set JAVA_HOME to JDK 17.'
}
foreach ($required in @('platforms\android-35\android.jar', 'build-tools\34.0.0\aapt2.exe')) {
    if (-not (Test-Path -LiteralPath (Join-Path $env:ANDROID_HOME $required))) {
        throw "Android SDK file missing: $required"
    }
}
$ndkProperties = Join-Path $env:ANDROID_NDK_HOME 'source.properties'
if (-not (Test-Path -LiteralPath $ndkProperties) -or
    -not (Select-String -Path $ndkProperties -Pattern '^Pkg\.Revision\s*=\s*28\.2\.13676358\s*$')) {
    throw 'Android NDK r28c is missing. Check ANDROID_NDK_HOME.'
}

# This exact local ZIP has already been downloaded using the Windows network settings.
# Seed the pinned wrapper cache if available; the wrapper checks the same SHA-256.
$zip = Join-Path $env:LOCALAPPDATA 'MaimaiBuildTools\gradle-8.9-bin.zip'
if (Test-Path -LiteralPath $zip) {
    $gradleHome = if ($env:GRADLE_USER_HOME) { $env:GRADLE_USER_HOME } else { Join-Path $env:USERPROFILE '.gradle' }
    $cache = Join-Path $gradleHome 'wrapper\dists\gradle-8.9-bin\49kpq25tlgu1k8rvw6kjj2qu9'
    if (-not (Test-Path -LiteralPath (Join-Path $cache 'gradle-8.9-bin.zip.ok'))) {
        if ((Get-FileHash -LiteralPath $zip).Hash -ne 'D725D707BFABD4DFDC958C624003B3C80ACCC03F7037B5122C4B1D0EF15CECAB') {
            throw 'The local Gradle ZIP does not match the pinned wrapper checksum.'
        }
        New-Item -ItemType Directory -Force -Path $cache | Out-Null
        Copy-Item -LiteralPath $zip -Destination (Join-Path $cache 'gradle-8.9-bin.zip')
    }
}

$project = $PSScriptRoot
$gradleOptions = @('--no-daemon')
$previousTarget = $env:CARGO_TARGET_DIR
$previousBuild = $env:MAIMAI_ANDROID_BUILD_DIR
if ($project -match '[^\x00-\x7f]') {
    $workspace = Split-Path -Parent $project
    $hasher = [System.Security.Cryptography.SHA256]::Create()
    try {
        $digest = $hasher.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($workspace))
    } finally {
        $hasher.Dispose()
    }
    $suffix = ([BitConverter]::ToString($digest)).Replace('-', '').Substring(0, 12)
    $aliasRoot = Join-Path $env:LOCALAPPDATA "MaimaiBuildTools\gradle-$suffix"
    if ($aliasRoot -match '[^\x00-\x7f]') {
        throw 'Use an ASCII-only checkout path or Windows profile for the Gradle test worker.'
    }
    New-Item -ItemType Directory -Force -Path $aliasRoot | Out-Null
    foreach ($name in @('android', 'agent-wechat-main')) {
        $link = Join-Path $aliasRoot $name
        $destination = Join-Path $workspace $name
        if (-not (Test-Path -LiteralPath $link)) {
            New-Item -ItemType Junction -Path $link -Target $destination | Out-Null
        }
        $item = Get-Item -LiteralPath $link
        if ($item.LinkType -ne 'Junction' -or $item.Target -ne $destination) {
            throw "Unexpected build alias: $link"
        }
    }
    $project = Join-Path $aliasRoot 'android'
    $env:CARGO_TARGET_DIR = Join-Path $aliasRoot 'rust-target'
    $env:MAIMAI_ANDROID_BUILD_DIR = Join-Path $aliasRoot 'app-build'
    $gradleOptions += @('-Pkotlin.compiler.execution.strategy=in-process', '-Pkotlin.incremental=false')
}

Push-Location -LiteralPath $project
try {
    $variant = $Mode.ToLowerInvariant()
    $tasks = @("assemble${Mode}Debug")
    if ($RunUnitTests) { $tasks += "test${Mode}DebugUnitTest" }
    if ($VerifyRelease) { $tasks += 'assembleOfflineRelease' }
    & .\gradlew.bat @gradleOptions @tasks
    if ($LASTEXITCODE -ne 0) { throw "Gradle exited with code $LASTEXITCODE" }
    if ($project -ne $PSScriptRoot) {
        $apkRelative = "outputs\apk\$variant\debug\app-$variant-debug.apk"
        $apk = Join-Path $env:MAIMAI_ANDROID_BUILD_DIR $apkRelative
        $destination = Join-Path (Join-Path $PSScriptRoot 'app\build') $apkRelative
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $destination) | Out-Null
        Copy-Item -LiteralPath $apk -Destination $destination -Force
        if ($RunUnitTests) {
            $result = Join-Path $env:MAIMAI_ANDROID_BUILD_DIR "test-results\test${Mode}DebugUnitTest\TEST-app.maimai.qr.QrDecoderTest.xml"
            $dest = Join-Path $PSScriptRoot "app\build\test-results\test${Mode}DebugUnitTest"
            New-Item -ItemType Directory -Force -Path $dest | Out-Null
            Copy-Item -LiteralPath $result -Destination $dest -Force
        }
        if ($VerifyRelease) {
            foreach ($relative in @('outputs\apk\offline\release\app-offline-release-unsigned.apk',
                'outputs\mapping\offlineRelease\mapping.txt')) {
                $source = Join-Path $env:MAIMAI_ANDROID_BUILD_DIR $relative
                $dest = Join-Path (Join-Path $PSScriptRoot 'app\build') $relative
                New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dest) | Out-Null
                Copy-Item -LiteralPath $source -Destination $dest -Force
            }
        }
    }
} finally {
    Pop-Location
    $env:CARGO_TARGET_DIR = $previousTarget
    $env:MAIMAI_ANDROID_BUILD_DIR = $previousBuild
}
