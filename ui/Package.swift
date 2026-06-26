// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "MacEverythingUI",
    platforms: [.macOS(.v26)],
    targets: [
        .target(name: "MacEverythingKit"),
        .executableTarget(
            name: "MacEverythingUI",
            dependencies: ["MacEverythingKit"]
        ),
        .executableTarget(
            name: "MacEverythingChecks",
            dependencies: ["MacEverythingKit"]
        ),
    ]
)
