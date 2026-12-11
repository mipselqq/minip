# Linux Qt Quick frontend

Build with Qt 6.4 or newer and the Quick, Quick Controls 2, Widgets, and Quick Dialogs runtime modules.

```sh
cmake -S frontend -B build/frontend -DCMAKE_BUILD_TYPE=Release
cmake --build build/frontend
cmake --install build/frontend --prefix /path/to/install
```

The installed `bin/minip` launches `minip-backend` from the same directory. Set `MINIP_BACKEND` to an executable path for development. The client uses KDE’s desktop Qt Quick style when present and Fusion otherwise. It uses Qt Wayland in a Wayland session and Qt xcb in an X11 session. Install the corresponding Qt platform module. `QT_QPA_PLATFORM` and Qt’s `-platform` option override session detection.

Select **Proxy**, **TUN**, or both before connecting. The checkboxes save the chosen entry points and apply eligible changes to the current connection. The toolbar offers **Disconnect** as soon as a connection is requested, including while it starts or recovers. Use an operation's **Cancel** to keep the previous connection during a pending change.

## Profile table

Press `/` or use **Filters** to show the per-column fields and focus the Name filter. Escape clears the group selection and closes the fields while keeping filters applied. The toolbar shows the active filter count and provides a clear action while the fields are open.

Measurement colors use fixed display thresholds. Lower connection times and higher measured download rates are greener. Missing measurements stay blank. The active profile's full row shows the last verification outcome. Selection changes the fill strength. A short mark at the left of the row indicates keyboard focus.

Ctrl+V imports into the selected manual group. Without a selected group it opens the same import flow as **Add → Import from Clipboard**. Application lists scroll by pixels and stop when input stops. Profile table input uses three times the usual distance.

## Diagnostics

Use **Diagnostics** in the main toolbar to open Connections, Core, or Application. Connections shows status, local proxy address, and operation progress and cancellation. **Verify now** is next to Diagnostics. Core logs are replayed from the last cursor and are shown only while subscribed. The Application tab records state changes and actions without request arguments. Each log tab opens with **Error** selected, including fatal errors. Select **All** at the left of the level selector to see every retained entry. Each history has 512 slots, including its combined loss notice. Hidden views retain bounded history without applying row updates.

Connections uses optional `session_traffic` backend telemetry. A backend without that capability can still provide the verified proxy exit IP. The remaining fields show their unavailable state until the backend provides their actual values.

## Verification

The optional QtTest target uses a scripted backend and synthetic profiles. It covers numeric sorting, sidebar drag reordering, selection and filtered Ctrl+A, import rejections, typed verification and recovery without dropping unrelated errors, filter keyboard behavior and modal isolation, the flat header's sort cycle, the actual active adapter, scan cancellation and stale events, a run-level infrastructure error, settings, routing validation, archive replacement, graceful exit and stdout EOF before process exit.

```sh
cmake -S frontend -B build/frontend -DCMAKE_BUILD_TYPE=Release -DMINIP_FRONTEND_TESTS=ON
cmake --build build/frontend
ctest --test-dir build/frontend --output-on-failure
QT_QUICK_CONTROLS_STYLE=org.kde.desktop ctest --test-dir build/frontend --output-on-failure
```

A Qt 6.12 build installed successfully and launched the sibling Rust backend with an isolated state directory. On KDE with both display variables set, the frontend loaded Wayland for the Wayland session. With X11 session selection it loaded xcb against the available XWayland server. The environment and command-line overrides each loaded the offscreen plugin.

On a Ryzen 7 8845HS with Radeon 780M Graphics, the 119.89 Hz panel was tested under Breeze Dark via XWayland and OpenGL. The 3.4-second scripted run scrolled, resized and sorted live measurements. The table shows swap intervals and missed periods estimated from those intervals.

| Profiles | Median | 95th percentile | Maximum | Estimated missed periods | Peak profile delegates |
|---:|---:|---:|---:|---:|---:|
| 2,500 | 8.35 ms | 8.76 ms | 14.34 ms | 1 | 31 |
| 25,000 | 8.34 ms | 8.76 ms | 11.27 ms | 0 | 31 |

The benchmark is reproducible with the regression executable on a real desktop.

```sh
TEST_PERFORMANCE=1 TEST_PROFILE_COUNT=2500 \
MINIP_BACKEND="$PWD/frontend/tests/mock_backend.py" \
QT_QPA_PLATFORM=xcb QT_QUICK_CONTROLS_STYLE=org.kde.desktop \
build/frontend/minip_frontend_test benchmark
```

Full desktop PolicyKit authorization and live theme-change inspection remain to be verified on an installed build. The protocol provides the running core ID and the next-start adapter explanation. The UI presents both when they differ.

### Interactive resizing on KDE Wayland

On KWin 6.8.4 with Qt 6.12.1, the main window could swap at 144 Hz while showing a new size only every third refresh. Qt Wayland sent an immediate expose for the resize, Qt Quick rendered a queued update at the same size, and the next configure could trigger another synchronous render. The frontend now delivers the latest resize expose on the next window update. Initial exposure, hiding and same-size synchronization still run immediately.

The measurements below used a Ryzen 7 8845HS with Radeon 780M Graphics, a 3440 × 1440 display at 144 Hz and a 2560 × 1600 panel at 120 Hz with 150% scaling. Three-second corner drags used 400 Hz pointer input through KWin and a release build with the real backend, 964 saved profiles, grouped rows and the filter fields open. Reconnect and automatic refresh were disabled in the isolated copy.

| Drag | New sizes/s | Median interval | 95th percentile | Refreshes without a new size |
|---|---:|---:|---:|---:|
| 144 Hz, filtered, top left, before | 48.3 | 20.83 ms | 20.84 ms | 287 |
| 144 Hz, filtered, top left, after | 144.0 | 6.94 ms | 6.95 ms | 0 |
| 144 Hz, filtered, bottom right, after | 143.7 | 6.95 ms | 6.95 ms | 0 |
| 144 Hz, unfiltered, bottom right, after | 143.0 | 6.94 ms | 6.95 ms | 2 |
| 120 Hz, filtered, bottom right, after | 116.0 | 8.33 ms | 8.34 ms | 12 |

For each frame, match the size at Qt Quick synchronization to Wayland `wp_presentation` feedback for that commit. Count only changes from the preceding presented size. Estimate skipped refreshes from the intervals between changes and cross-check against KWin's `frameGeometryChanged` signal during interactive resize. Counting `frameSwapped` alone misses repeated sizes.
