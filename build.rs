fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    for framework in [
        "AppKit",
        "AudioToolbox",
        "AVFoundation",
        "CoreFoundation",
        "CoreGraphics",
        "CoreMedia",
        "CoreML",
        "CoreVideo",
        "Foundation",
        "IOSurface",
        "Metal",
        "QuartzCore",
        "Vision",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    println!("cargo:rustc-link-lib=objc");
}
