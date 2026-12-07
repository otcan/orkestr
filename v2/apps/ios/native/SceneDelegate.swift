// Copied over the generated ios/App/App/SceneDelegate.swift by
// scripts/prepare-ios.mjs. SwiftUI still owns the window; this only handles
// the home screen quick action "Change server" (UIApplicationShortcutItems in
// Info.plist, also added by the script). It needs no JavaScript and works
// whether or not the saved server is reachable.
import UIKit

let changeServerShortcut = "orkestr.change-server"

class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    func scene(_ scene: UIScene, willConnectTo session: UISceneSession,
               options connectionOptions: UIScene.ConnectionOptions) {
        #if DEBUG
        if ProcessInfo.processInfo.arguments.contains(OrkestrCookieSelfTest.argument) {
            DispatchQueue.main.async { OrkestrCookieSelfTest.run() }
            return
        }
        #endif
        if connectionOptions.shortcutItem?.type == changeServerShortcut {
            OrkestrServer.change(to: nil)
        }
    }

    func windowScene(_ windowScene: UIWindowScene, performActionFor shortcutItem: UIApplicationShortcutItem,
                     completionHandler: @escaping (Bool) -> Void) {
        guard shortcutItem.type == changeServerShortcut else {
            completionHandler(false)
            return
        }
        OrkestrServer.change(to: nil)
        completionHandler(true)
    }
}
