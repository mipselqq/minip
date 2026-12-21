# minip

I'm tired of other clients. Here's a desktop client that doesn't suck balls.

![minip showing server groups, speed test results, and connection status](docs/screenshot.png)

## Values

- **Reliable connections.** Recover after sleep, network changes, and temporary outages.
- **A stable app.** A VPN core crash should leave the app open and able to recover.
- **No lies** Coherent state management and connection checks. Connected means a real request made it through the VPN.
- **Native UI.** Share one Qt Quick interface across Linux, Windows and macOS, following the system theme and desktop conventions.
- **Save battery.** Keep background work light and stop redrawing the interface when the window is hidden.
- **A small, maintainable codebase.** Keep the code easy to read and change.
- **Independent components.** Keep the interface, connection logic, and VPN cores separate so each can evolve on its own.

## Features

- **Three VPN cores.** Use Xray, sing-box, or Mihomo. Choose a favorite and let minip pick a compatible core when a server needs one.
- **Fast server ranking.** Run tests across thousands of servers while you stay connected. Site Rank estimates which servers will load pages fastest using response times and download speeds.
- **Shared routing rules.** Decide which sites or IP addresses go through the VPN and which connect directly. Keep the same rules when you switch cores.
- **Two connection modes.** Use a local proxy, a tunnel for your apps (TUN), or both.
- **Subscriptions and groups.** Import individual server links or subscriptions, organize them in groups, and refresh subscriptions in the background.
- **Desktop controls and diagnostics.** Change routing from the tray, start minip at login, and see your exit IP, traffic counters, and logs in the app.
- **Back up and restore.** Move your profiles, settings, routing rules, and test history in one file.

## Install on Linux

From an extracted Linux bundle or the source checkout, run `./install-linux.sh`. For a system-wide install with TUN support, run `./install-linux.sh --system`. See the [installation and build notes](docs/backend-protocol.md#linux-installation-paths).

## Install on Windows

From a source checkout, run `./install_windows.ps1` in PowerShell 7.4+ with the [build prerequisites](packaging/windows/README.md#build-from-source). It always builds the current checkout. The installer needs administrator approval. Open **minip** from the desktop or Start menu as a normal user.

Proxy mode needs no further elevation. **TUN changes routing for the entire PC**, including other signed-in users. The first TUN connection requests administrator approval for your Windows account. See the [Windows build and service notes](packaging/windows/README.md).

## Install on macOS

From a source checkout or an extracted macOS bundle, run `./install-macos.sh` and open `~/Applications/minip.app`. For TUN, run `./install-macos.sh --system` and open `/Applications/minip.app`. The first TUN connection asks for administrator approval. TUN changes routing for the whole Mac.

[GitHub Actions](https://github.com/mipselqq/minip/actions/workflows/build.yml) builds separate archives for Apple Silicon (`arm64`) and Intel (`x86_64`). The current bundled cores require macOS 26 or later. These builds use ad hoc signatures and have no Apple notarization. See the [macOS build and installation notes](macos/README.md) for prerequisites, older systems and diagnostics.
