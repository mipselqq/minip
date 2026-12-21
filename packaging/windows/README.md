# Windows x86-64

Run the installer on 64-bit Windows 10 (1809 or later) or Windows 11. It installs the Qt Quick client, Rust backend, Xray, sing-box, Mihomo and `minip-tun` service in `%ProgramFiles%\minip`. Close the client before updating. Reinstalling updates the service without removing user data. Uninstalling removes the service, its authorizations and matching autostart entries for loaded user profiles. It retains `%LOCALAPPDATA%\minip`, which can contain credentials. For other accounts, turn off **Quick Settings → Autostart** before signing out and uninstalling.

The GUI and backend run as the signed-in user. Autostart uses the current user's `Run` key and `--tray`. The backend uses a Windows job to stop owned cores if it exits. TUN uses the installed service's copy of sing-box for capture, not the selected profile core. Windows asks for approval once per account. The service checks the caller's SID against `HKLM\SOFTWARE\minip\TunUsers` and accepts a loopback port and current uplink, not an executable or arbitrary configuration. TUN affects the whole PC; only one account can hold the tunnel. To revoke access, disconnect and remove the corresponding SID value as an administrator.

The service installs temporary IPv4 and IPv6 split-default routes on `miniptun` and checks route selection while connected. Local, on-link networks remain reachable. Conflicting static or VPN routes and uplinks with forwarding or WeakHostSend enabled prevent capture rather than silently bypassing it or changing other adapters' settings. Check other VPNs, Internet Connection Sharing and Mobile Hotspot if that happens.

## Build from source

Use PowerShell 7.4+, stable x64 MSVC Rust, Visual Studio 2022 Desktop development with C++, CMake, Qt 6.9.3 MSVC x64 (base, declarative, SVG and tools) and Inno Setup 6. For tests put Python 3 and OpenSSL on `PATH` too. From the repository root:

```powershell
./install_windows.ps1 -Test -Qt C:\Qt\6.9.3\msvc2022_64 -Iscc "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
```

`./install_windows.ps1` always builds minip from this checkout, then runs setup and installs desktop and Start menu shortcuts. Run it as a normal user and approve setup when prompted. Omit `-Qt` if `QT_ROOT_DIR` points to the MSVC kit and `-Iscc` if `ISCC.exe` is on `PATH`. Omit `-Test` to skip regression tests.

For packaging only, run `./build-windows.ps1` with the same options. The build downloads and verifies the three third-party core archives against their GitHub release digests, builds the backend and client, deploys Qt and writes `dist\minip-windows-x86_64.exe`. GitHub Actions tests the source installer, client activation, backend shutdown, service, cores and uninstallation.

## Isolated VM test

Only on a disposable VM with the package installed and a default network route, run the following from the source directory. This test changes system routing, uses a local SOCKS echo fixture and requires approval on first use. It checks each adapter, setup cancellation and recovery after killing the backend. Check `Get-Service minip-tun` and `Get-NetAdapter` after the test: the service should be running and `miniptun` should be gone or down.

```powershell
$env:MINIP_TEST_CORE_DIR = "$env:ProgramFiles\minip\cores"
cargo test --locked --test backend windows_tun -- --ignored --nocapture
```
