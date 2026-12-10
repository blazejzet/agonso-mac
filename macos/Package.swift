// swift-tools-version: 6.0
// The Agonso menu bar app: a SwiftUI front end for the local Agonso daemon.

import PackageDescription

let package = Package(
    name: "AgonsoApp",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "Agonso", targets: ["Agonso"]),
    ],
    dependencies: [
        // Terminal emulator used by the embedded session viewer.
        .package(url: "https://github.com/migueldeicaza/SwiftTerm", from: "1.2.0"),
    ],
    targets: [
        .executableTarget(
            name: "Agonso",
            dependencies: [
                .product(name: "SwiftTerm", package: "SwiftTerm"),
            ],
            path: "Sources/Agonso"
        ),
    ]
)
