// Orkestr iPhone app: opens the owner's own Orkestr server.
//
// NOT COMPILED IN THIS REPOSITORY'S CI. These files are copied into the
// Xcode project generated on a Mac (see ../README.md) and must be built and
// checked there before any release.
//
// Until an address is saved, the app shows the bundled start page (www/).
// Once saved, the server's origin becomes the app's origin and the only host
// the web view may navigate to; any other link opens in Safari (Capacitor's
// navigation rule for hosts outside allowedNavigationHostnames).
import Capacitor
import SwiftUI
import UIKit

/// The app's root view: use `OrkestrRoot()` in place of `CapacitorView()` in
/// the generated App.swift. A restart gives it a new identity, so SwiftUI
/// builds a new bridge that reads the saved address again.
struct OrkestrRoot: View {
    @ObservedObject private var restarts = OrkestrRestarts.shared

    var body: some View {
        OrkestrCapacitorView().id(restarts.count)
    }
}

struct OrkestrCapacitorView: UIViewControllerRepresentable {
    func makeUIViewController(context: Context) -> CAPBridgeViewController {
        OrkestrViewController()
    }

    func updateUIViewController(_ controller: CAPBridgeViewController, context: Context) {}
}

final class OrkestrRestarts: ObservableObject {
    static let shared = OrkestrRestarts()
    @Published private(set) var count = 0

    func restart() {
        count += 1
    }
}

class OrkestrViewController: CAPBridgeViewController {
    override func instanceDescriptor() -> InstanceDescriptor {
        let descriptor = super.instanceDescriptor()
        if let origin = OrkestrServer.storedOrigin(), let host = URL(string: origin)?.host {
            descriptor.serverURL = origin
            descriptor.allowedNavigationHostnames = [host]
        }
        return descriptor
    }

    override func capacitorDidLoad() {
        bridge?.registerPluginInstance(OrkestrServerPlugin())
    }
}

enum OrkestrServer {
    static let key = "orkestr.serverOrigin"

    static func storedOrigin() -> String? {
        UserDefaults.standard.string(forKey: key).flatMap(canonical)
    }

    /// https://<host>[:<port>] only: no user, path, query or fragment; the
    /// same rule as the start page (www/start.mjs) and the server.
    static func canonical(_ value: String) -> String? {
        var text = value.trimmingCharacters(in: .whitespaces)
        if text.hasSuffix("/") { text.removeLast() }
        guard let parts = URLComponents(string: text.lowercased()),
              parts.scheme == "https",
              let host = parts.host, !host.isEmpty, host != "0.0.0.0",
              parts.user == nil, parts.password == nil,
              parts.path.isEmpty, parts.query == nil, parts.fragment == nil
        else { return nil }
        if let port = parts.port, port != 443 {
            guard (1...65535).contains(port) else { return nil }
            return "https://\(host):\(port)"
        }
        return "https://\(host)"
    }

    /// Start again on the saved server (or the start page): a new bridge
    /// reads the new instance descriptor. The app process keeps running.
    static func restart() {
        OrkestrRestarts.shared.restart()
    }
}
