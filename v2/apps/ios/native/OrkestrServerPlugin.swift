// The start page's bridge to the saved server address. See
// OrkestrViewController.swift for the build note.
import Capacitor
import Foundation

@objc(OrkestrServerPlugin)
public class OrkestrServerPlugin: CAPPlugin, CAPBridgedPlugin {
    public let identifier = "OrkestrServerPlugin"
    public let jsName = "OrkestrServer"
    public let pluginMethods: [CAPPluginMethod] = [
        CAPPluginMethod(name: "get", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "check", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "set", returnType: CAPPluginReturnPromise),
        CAPPluginMethod(name: "clear", returnType: CAPPluginReturnPromise),
    ]

    @objc func get(_ call: CAPPluginCall) {
        call.resolve(["origin": OrkestrServer.storedOrigin() ?? ""])
    }

    /// GET <origin>/api/v2/health without cookies, without following
    /// redirects, with a short timeout: ok, not_orkestr or unreachable.
    @objc func check(_ call: CAPPluginCall) {
        guard let origin = call.getString("origin").flatMap(OrkestrServer.canonical),
              let url = URL(string: "\(origin)/api/v2/health")
        else {
            call.resolve(["result": "unreachable"])
            return
        }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = 10
        configuration.httpShouldSetCookies = false
        let session = URLSession(configuration: configuration, delegate: NoRedirects(), delegateQueue: nil)
        session.dataTask(with: url) { data, response, error in
            defer { session.finishTasksAndInvalidate() }
            guard error == nil, let http = response as? HTTPURLResponse else {
                call.resolve(["result": "unreachable"])
                return
            }
            let product = data
                .flatMap { try? JSONSerialization.jsonObject(with: $0) as? [String: Any] }?["product"] as? String
            call.resolve(["result": http.statusCode == 200 && product == "orkestr-v2" ? "ok" : "not_orkestr"])
        }.resume()
    }

    @objc func set(_ call: CAPPluginCall) {
        guard let origin = call.getString("origin").flatMap(OrkestrServer.canonical) else {
            call.reject("invalid_origin")
            return
        }
        UserDefaults.standard.set(origin, forKey: OrkestrServer.key)
        call.resolve()
        DispatchQueue.main.async { OrkestrServer.restart() }
    }

    /// Forget the address and return to the start page.
    @objc func clear(_ call: CAPPluginCall) {
        UserDefaults.standard.removeObject(forKey: OrkestrServer.key)
        call.resolve()
        DispatchQueue.main.async { OrkestrServer.restart() }
    }
}

private final class NoRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest,
                    completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}
