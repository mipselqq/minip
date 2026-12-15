import AppKit
import Network
import SystemConfiguration

// SystemConfiguration identifies the actual uplink even while the default
// path seen by applications is being captured by our own utun interface.
struct PathUpdate: Encodable, Equatable {
    var interface: String?
    var identity: [String] = []
    var routes: [String] = []
    var suspended = false
    var metered = false
}

let store: SCDynamicStore = SCDynamicStoreCreate(nil, "org.minip.network" as CFString, { _, _, _ in
    publish()
}, nil)!
let monitor = NWPathMonitor()
var sleeping = false
var sessionInactive = false
var previous: PathUpdate?

func properties(_ key: String) -> [String: Any] {
    SCDynamicStoreCopyValue(store, key as CFString) as? [String: Any] ?? [:]
}

func publish() {
    var update = PathUpdate(suspended: sleeping || sessionInactive)
    for family in ["IPv4", "IPv6"] {
        let global = properties("State:/Network/Global/\(family)")
        guard let device = global["PrimaryInterface"] as? String,
              device != "lo0", !device.hasPrefix("utun") else { continue }
        let service = global["PrimaryService"] as? String ?? ""
        let config = properties("State:/Network/Service/\(service)/\(family)")
        let addresses = config["Addresses"] as? [String] ?? []
        let gateway = global["Router"] as? String ?? ""
        let signature = config["NetworkSignature"] as? String ?? ""
        update.identity += [family, service, device, gateway, signature] + addresses.sorted()
        update.routes += [family, device, gateway.components(separatedBy: "%")[0]]
        if update.interface == nil { update.interface = device }
    }
    let path = monitor.currentPath
    update.metered = path.isExpensive || path.isConstrained
    guard previous != update else { return }
    previous = update
    do {
        var frame = try JSONEncoder().encode(update)
        frame.append(10)
        try FileHandle.standardOutput.write(contentsOf: frame)
    } catch { exit(1) }
}

let keys = ["State:/Network/Global/IPv4", "State:/Network/Global/IPv6"]
let patterns = ["State:/Network/Service/[^/]+/IPv[46]"]
guard SCDynamicStoreSetNotificationKeys(store, keys as CFArray, patterns as CFArray),
      SCDynamicStoreSetDispatchQueue(store, .main) else { exit(1) }

let notifications = NSWorkspace.shared.notificationCenter
for name in [NSWorkspace.willSleepNotification, NSWorkspace.didWakeNotification,
             NSWorkspace.sessionDidResignActiveNotification, NSWorkspace.sessionDidBecomeActiveNotification] {
    _ = notifications.addObserver(forName: name, object: nil, queue: .main) { _ in
        switch name {
        case NSWorkspace.willSleepNotification: sleeping = true
        case NSWorkspace.didWakeNotification: sleeping = false
        case NSWorkspace.sessionDidResignActiveNotification: sessionInactive = true
        default: sessionInactive = false
        }
        publish()
    }
}
FileHandle.standardInput.readabilityHandler = { pipe in
    if pipe.availableData.isEmpty { exit(0) }
}
monitor.pathUpdateHandler = { _ in publish() }
monitor.start(queue: .main)
RunLoop.main.run()
