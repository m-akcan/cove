// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "CoveApp",
    platforms: [.macOS(.v15)],
    dependencies: [
        // terminal emulator for the in-app container shell (MIT)
        .package(url: "https://github.com/migueldeicaza/SwiftTerm", exact: "1.99.6"),
    ],
    targets: [
        .executableTarget(
            name: "Cove",
            dependencies: [.product(name: "SwiftTerm", package: "SwiftTerm")],
            path: "Sources/Cove",
            swiftSettings: [.unsafeFlags(["-Osize"], .when(configuration: .release))]
        ),
    ],
    swiftLanguageModes: [.v5]
)
