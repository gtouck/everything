// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "MacEverythingUI",
    platforms: [.macOS(.v14)],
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
