# minip on macOS

macOS and Linux share the [Qt Quick client](../frontend/README.md) and [Rust backend](../docs/backend-protocol.md). The archive includes Qt frameworks, the Cocoa plugin and QML modules. You do not need Qt installed to run it.

## Install

Choose the [Build run](https://github.com/mipselqq/minip/actions/workflows/build.yml) for your commit. Download `minip-macos-arm64-<sha>` on Apple Silicon or `minip-macos-x86_64-<sha>` on Intel. Unpack both the Actions zip and the tar.gz inside it. In the directory containing `minip.app` and the installer, run these commands.

```sh
./install-macos.sh
open ~/Applications/minip.app
```

For system-wide installation with TUN, run these commands instead.

```sh
./install-macos.sh --system
open /Applications/minip.app
```

Quit minip before upgrading. The installer asks for administrator access for system installation and when a local reinstall needs to update previously installed TUN components. Reinstalling keeps the state in `~/Library/Application Support/minip`. The app and its login entry work after removing the checkout or extracted archive.

The archives use ad hoc code signing. They have no Developer ID signature or Apple notarization. macOS may block a downloaded copy. Build from a trusted source checkout if you prefer a local build.

## Build from source

Install stable Rust, Xcode or Command Line Tools with the macOS SDK, CMake 3.21 or later and desktop Qt 6.9.3 or newer with Quick, Quick Controls 2, Quick Dialogs, Widgets and `macdeployqt`. Earlier Qt releases may try to link the obsolete AGL framework. Set `CMAKE_PREFIX_PATH` to the Qt installation and add its `bin` directory to `PATH`. For example, with the same Qt version as CI:

```sh
export CMAKE_PREFIX_PATH="$HOME/Qt/6.10.2/macos"
export PATH="$CMAKE_PREFIX_PATH/bin:$PATH"
./install-macos.sh --archive "$PWD/minip-macos-$(uname -m).tar.gz"
```

Omit `--archive PATH` to install directly. The installer builds the client with CMake, bundles its dependencies with `macdeployqt`, builds the Rust tools and uses Swift for the network observer and icon generation. It verifies core downloads against GitHub release SHA-256 digests and reuses build products and archives under `~/Library/Caches/org.minip.desktop/install`.

The desktop sources target macOS 14 and later. The official sing-box 1.14.9 binaries require macOS 26. The installer reads the minimum OS from the Mach-O binaries when it builds a bundle. For an older Mac you can provide compatible builds of all three cores by setting `MINIP_CORE_DIR` to a directory with executables named `xray`, `sing-box` and `mihomo`. Use the same versions and capabilities, including gVisor in sing-box. Older releases of macOS are outside the automated test matrix.

## Desktop controls

- Enable Proxy, TUN or both before connecting. Proxy provides a local SOCKS5 listener. It leaves macOS proxy preferences alone.
- Use Command-F for column filters, Command-A for selection, Command-V to paste, and Command-Z in the sidebar to undo a group edit. Use Command-comma for advanced settings.
- Closing the window keeps the connection and menu bar item running. Command-Q quits. Use Disconnect to clear reconnect intent. Autostart launches the app in the menu bar at login.
- Use Diagnostics to view connections, operation progress, tests and logs. The routing editor previews cached rulesets on hover. Use Refresh Rulesets to download updates.
- Export and import application state in Advanced Settings. Archives include credentials. Review the preview before replacing local state.

## TUN authorization

TUN changes IPv4 and IPv6 routes for the whole Mac, including other users. Only the active console user can request capture. The first request uses the administrator dialog to authorize automatic reconnection for that account. If dismissed, retry authorization in the app. A local install without system components can use Proxy.

The privileged service uses only the helper and sing-box in `/Library/PrivilegedHelperTools/org.minip.tun`. To revoke your account’s authorization, disconnect TUN and run `sudo rm "/Library/PrivilegedHelperTools/org.minip.tun/authorized-$(id -u)"`.

## Platform boundaries

The Qt client reads defaults, capabilities and routing help from the backend over the versioned standard input and output protocol. The network observer in `macos/backend` is a backend dependency and runs independently of the desktop window.

Add operating system integration under [platform](../src/platform.rs) for paths, login, network events, core ownership and controller sockets. Reuse [Unix file and process support](../src/platform/unix.rs) where applicable. The [TUN driver](../src/tun/macos.rs) handles authorization, capture and system routes. Keep connection policy, subscriptions, measurements and core configuration in the shared backend.

## CI builds

[macOS CI](../.github/workflows/macos.yml) builds Intel and Apple Silicon archives in parallel. The Qt client and GUI tests have a separate cache from the Rust backend, privileged helper, network observer and Rust test binaries. A client edit can reuse the backend and a backend edit can reuse the client. A change to shared build inputs invalidates both.

Each commit gets a freshly assembled and signed archive. CI runs Qt protocol and UI checks, hides the build-time Qt SDK and launches the installed client with its bundled backend and Qt libraries, even when both caches hit.

## Development and verification

```sh
cmake -S frontend -B target/qt -DCMAKE_BUILD_TYPE=Release -DMINIP_FRONTEND_TESTS=ON
cmake --build target/qt --parallel
ctest --test-dir target/qt --output-on-failure
MINIP_TEST_CORE_DIR=/Applications/minip.app/Contents/Helpers cargo test --locked
MINIP_BACKEND=/Applications/minip.app/Contents/MacOS/minip-backend target/qt/minip
```

The real-core tests use synthetic local services. Install OpenSSL with support for `req -addext` for the TLS tests. CI also checks the installed clients, login item, core launch, rejection of unauthorized requests by the system service, and reinstall after extracting the archive in a clean home. A privileged utun test uses only reserved documentation prefixes for capture and checks that cancellation releases the interface. Interactive authorization, live host routing, sleep and wake on hardware, appearance changes and frame timing require separate desktop checks.
