$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Add-Type -Name Window -Namespace Minip -MemberDefinition @'
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    public static extern bool ShowWindow(System.IntPtr window, int command);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    public static extern bool IsIconic(System.IntPtr window);
'@
$shortcut = Join-Path ([Environment]::GetFolderPath('CommonDesktopDirectory')) 'minip.lnk'
$app = "$env:ProgramFiles\minip"
$env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
Remove-Item Env:QT_PLUGIN_PATH, Env:QML2_IMPORT_PATH, Env:QML_IMPORT_PATH, Env:MINIP_BACKEND -ErrorAction SilentlyContinue
$env:QT_QUICK_BACKEND = 'software'
$env:LOCALAPPDATA = Join-Path $env:TEMP "minip-check-$([guid]::NewGuid())"
try {
    if (!(Test-Path -LiteralPath $shortcut -PathType Leaf)) { throw 'Missing desktop shortcut' }
    & "$app\cores\xray.exe" version
    & "$app\cores\sing-box.exe" version
    & "$app\cores\mihomo.exe" -v
    $client = Start-Process "$app\minip.exe" -WorkingDirectory $env:TEMP -PassThru
    try {
        $deadline = (Get-Date).AddSeconds(30)
        do {
            if ($client.HasExited -or (Get-Date) -gt $deadline) { throw 'Installed GUI or backend failed to start' }
            Start-Sleep -Milliseconds 250
            $client.Refresh()
            $child = Get-CimInstance Win32_Process -Filter "Name='minip-backend.exe' AND ParentProcessId=$($client.Id)"
        } until ($client.MainWindowHandle -and $client.MainWindowTitle -and $child -and (Test-Path "$env:LOCALAPPDATA\minip\state.json"))
        $window = $client.MainWindowHandle
        [Minip.Window]::ShowWindow($window, 6) | Out-Null
        if (![Minip.Window]::IsIconic($window)) { throw 'Could not minimize the first window' }
        $second = Start-Process "$app\minip.exe" -PassThru
        if (!$second.WaitForExit(10000) -or $second.ExitCode -or $client.HasExited) { throw 'Activation failed' }
        $deadline = (Get-Date).AddSeconds(5)
        while ([Minip.Window]::IsIconic($window)) {
            if ((Get-Date) -gt $deadline) { throw 'Activation did not restore the first window' }
            Start-Sleep -Milliseconds 100
        }
        $client.Refresh()
        if (!$client.MainWindowHandle -or !$client.Responding) { throw 'Installed GUI stopped responding' }
    } finally {
        if (!$client.HasExited) { $client.Kill(); $client.WaitForExit() }
    }
    if ($child -and (Get-Process -Id $child.ProcessId -ErrorAction SilentlyContinue)) {
        Wait-Process -Id $child.ProcessId -Timeout 10 -ErrorAction SilentlyContinue
        if (Get-Process -Id $child.ProcessId -ErrorAction SilentlyContinue) { throw 'Orphan backend' }
    }
} finally {
    $uninstall = Start-Process "$app\unins000.exe" '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' -PassThru -Wait
    if ($uninstall.ExitCode -or (Get-Service minip-tun -ErrorAction SilentlyContinue)) { throw 'Uninstall failed' }
    if (Test-Path -LiteralPath $shortcut) { throw 'Uninstall left the desktop shortcut behind' }
}
