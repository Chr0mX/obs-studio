fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(feature = "reference")]
    reference();
}

/// Builds the C files this crate replaces, with every function renamed to `c_*`.
#[cfg(feature = "reference")]
fn reference() {
    const SOURCES: [&str; 8] = [
        "util/array-serializer.c",
        "util/bitstream.c",
        "util/crc32.c",
        "util/utf8.c",
        "obs-av1.c",
        "obs-avc.c",
        "obs-hevc.c",
        "obs-nal.c",
    ];
    let mut build = cc::Build::new();
    build
        .warnings(false)
        .include("../../libobs")
        .include("../../deps/w32-pthreads")
        .include("tests/stub");
    for symbol in include_str!("exports.txt").lines() {
        build.define(symbol, Some(format!("c_{symbol}").as_str()));
    }
    println!("cargo::rerun-if-changed=exports.txt");
    println!("cargo::rerun-if-changed=tests/stub");

    // For strings without a size, utf8.c compares with a pointer outside of any object.
    // GCC's optimiser makes use of that and drops characters.
    let (unoptimised, optimised): (Vec<_>, Vec<_>) = SOURCES.into_iter().partition(|source| *source == "util/utf8.c");
    for (level, sources) in [(0, unoptimised), (2, optimised)] {
        let mut build = build.clone();
        build.opt_level(level);
        for source in sources {
            let path = format!("../../libobs/{source}");
            println!("cargo::rerun-if-changed={path}");
            build.file(path);
        }
        build.compile(&format!("libobs_reference_{level}"));
    }
}
