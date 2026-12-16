// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "CoveApp",
    platforms: [.macOS(.v15)],
    targets: [
        .executableTarget(
            name: "Cove",
            path: "Sources/Cove",
            swiftSettings: [.unsafeFlags(["-Osize"], .when(configuration: .release))]
        ),
    ],
    swiftLanguageModes: [.v5]
)
