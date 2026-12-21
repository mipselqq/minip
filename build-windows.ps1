param([switch]$Test, [string]$Qt = $env:QT_ROOT_DIR, [string]$Iscc = 'ISCC.exe')
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$PSNativeCommandUseErrorActionPreference = $true
if (!$IsWindows -or $PSVersionTable.PSVersion -lt [version]'7.4') { throw 'Use PowerShell 7.4+ on Windows.' }
if (!$Qt) { throw 'Set QT_ROOT_DIR to the Qt MSVC x64 kit.' }

function Install-Core([string]$Name, [string]$Repository, [string]$Pattern) {
    $headers = @{}
    if ($env:GH_TOKEN) { $headers.Authorization = "Bearer $env:GH_TOKEN" }
    $release = Invoke-RestMethod "https://api.github.com/repos/$Repository/releases/latest" -Headers $headers
    $assets = @($release.assets | Where-Object name -Match $Pattern)
    if ($assets.Count -ne 1 -or $assets[0].digest -notmatch '^sha256:([a-f0-9]{64})$') {
        throw "Missing or ambiguous verified Windows release for $Name"
    }
    $digest = $Matches[1]
    $archive = "$cache\$Name.zip"
    if (!(Test-Path $archive) -or (Get-FileHash $archive).Hash -ne $digest) {
        Invoke-WebRequest $assets[0].browser_download_url -OutFile "$archive.part" -MaximumRetryCount 2
        if ((Get-FileHash "$archive.part").Hash -ne $digest) { throw "Checksum mismatch for $Name" }
        Move-Item "$archive.part" $archive -Force
    }
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $files = @($zip.Entries | Where-Object Name -Like "$Name*.exe")
        if ($files.Count -ne 1) { throw "Invalid executable layout for $Name" }
        [IO.Compression.ZipFileExtensions]::ExtractToFile($files[0], "$cores\$Name.exe")
        if ($Name -eq 'sing-box') {
            foreach ($dll in $zip.Entries | Where-Object Name -EQ 'libcronet.dll') {
                [IO.Compression.ZipFileExtensions]::ExtractToFile($dll, "$cores\libcronet.dll")
            }
        }
        Write-Host "$Name $($release.tag_name) $digest"
    } finally { $zip.Dispose() }
}

Push-Location $PSScriptRoot
$previousCores = $env:MINIP_TEST_CORE_DIR
$previousBackend = $env:MINIP_BACKEND
$previousPlatform = $env:QT_QPA_PLATFORM
$previousRenderer = $env:QT_QUICK_BACKEND
$previousPath = $env:PATH
try {
    $env:PATH = "$Qt\bin;$env:PATH"
    $stage = "$PSScriptRoot\target\windows"
    $bin = "$stage\bin"
    $cores = "$bin\cores"
    $cache = "$PSScriptRoot\target\core-archives"
    if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
    New-Item -ItemType Directory -Force $cores, $cache | Out-Null
    Install-Core xray XTLS/Xray-core '^Xray-windows-64\.zip$'
    Install-Core sing-box SagerNet/sing-box '^sing-box-[\d.]+-windows-amd64\.zip$'
    Install-Core mihomo MetaCubeX/mihomo '^mihomo-windows-amd64-v1-v[\d.]+\.zip$'

    $env:MINIP_TEST_CORE_DIR = $cores
    $target = 'x86_64-pc-windows-msvc'
    $cargo = @('--locked','--release','--target',$target,'--target-dir',"$PSScriptRoot\target")
    cargo build --bins @cargo
    $release = "$PSScriptRoot\target\$target\release"
    Copy-Item "$release\minip-backend.exe", "$release\minip-tun-helper.exe" $bin
    $tests = if ($Test) { 'ON' } else { 'OFF' }
    cmake -S frontend -B target/windows-qt -G 'Visual Studio 17 2022' -A x64 `
        "-DCMAKE_PREFIX_PATH=$Qt" "-DMINIP_FRONTEND_TESTS=$tests"
    cmake --build target/windows-qt --config Release --parallel
    cmake --install target/windows-qt --config Release --prefix $stage
    & "$Qt\bin\windeployqt.exe" --release --no-translations --no-compiler-runtime --qmldir "$PSScriptRoot\frontend" "$bin\minip.exe"
    if (!(Test-Path "$bin\qml\QtQuick\Controls\Fusion\qmldir")) { throw 'Missing Fusion style' }
    if ($Test) {
        $speed = 'speedtest_confirms_on_slow_and_fast_links_and_keeps_results_on_cancel'
        cargo test @cargo -- --skip $speed
        cargo test @cargo --test backend -- --exact $speed
        $env:QT_QPA_PLATFORM = 'offscreen'
        $env:QT_QUICK_BACKEND = 'software'
        $env:MINIP_BACKEND = "$PSScriptRoot\frontend\tests\mock_backend.py"
        & target/windows-qt/Release/minip_frontend_test.exe incompatibleBackend stdoutClosure connectionTests columnFilters `
            startupWindow backgroundWindow connectionModes mousePressActivation dialogConfirmation
    }
    & $Iscc packaging/windows/minip.iss
} finally {
    $env:MINIP_TEST_CORE_DIR = $previousCores
    $env:MINIP_BACKEND = $previousBackend
    $env:QT_QPA_PLATFORM = $previousPlatform
    $env:QT_QUICK_BACKEND = $previousRenderer
    $env:PATH = $previousPath
    Pop-Location
}
