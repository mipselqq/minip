#Requires -Version 7.4
param([switch]$Test, [string]$Qt, [string]$Iscc)

$ErrorActionPreference = 'Stop'
if (!$IsWindows) { throw 'Run this script on Windows.' }
if (Get-Process minip, minip-backend -ErrorAction SilentlyContinue) {
    throw 'Exit minip before installing, including the tray icon.'
}

& "$PSScriptRoot\build-windows.ps1" @PSBoundParameters
$installer = "$PSScriptRoot\dist\minip-windows-x86_64.exe"
$setup = Start-Process -FilePath $installer -ArgumentList '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /NOCLOSEAPPLICATIONS' -Wait -PassThru
if ($setup.ExitCode) { throw "minip setup failed with exit code $($setup.ExitCode)." }
(Get-Service minip-tun).WaitForStatus('Running', [TimeSpan]::FromSeconds(15))
Write-Host 'Installed minip. Open it from the desktop or Start menu.'
