import SwiftUI

@main
struct MacEverythingUIApp: App {
    var body: some Scene {
        WindowGroup {
            SearchView()
        }
        .defaultSize(width: 720, height: 480)
    }
}
