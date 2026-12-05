// swift-tools-version:5.9
import PackageDescription

// UulanMac: the Mac host and viewer, as a static library for the Rust `uulan` app
// (client/, which links it from build.rs) and for the `uulan-host` command-line tool.
let package = Package(
    name: "UulanHost",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "UulanMac", type: .static, targets: ["UulanMac"]),
        .executable(name: "uulan-host", targets: ["uulan-host"]),
    ],
    targets: [
        .target(
            name: "UulanMac",
            path: "Sources/UulanMac",
            linkerSettings: [
                .linkedFramework("ScreenCaptureKit"),
                .linkedFramework("VideoToolbox"),
                .linkedFramework("CoreMedia"),
                .linkedFramework("CoreVideo"),
                .linkedFramework("AppKit"),
                .linkedFramework("IOKit"),
                .linkedFramework("SystemConfiguration"),
            ]
        ),
        .executableTarget(
            name: "uulan-host",
            dependencies: ["UulanMac"],
            path: "Sources/uulan-host"
        ),
    ]
)
