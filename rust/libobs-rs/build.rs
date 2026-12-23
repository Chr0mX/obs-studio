fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(feature = "reference")]
    reference::build();
}

/// Builds the C code that tests need next to the Rust code.
#[cfg(feature = "reference")]
mod reference {
    /// The files this crate replaces
    const REPLACED: [&str; 23] = [
        "callback/calldata.c",
        "callback/decl.c",
        "callback/proc.c",
        "callback/signal.c",
        "obs-av1.c",
        "obs-avc.c",
        "obs-hevc.c",
        "obs-nal.c",
        "util/array-serializer.c",
        "util/bitstream.c",
        "util/bmem.c",
        "util/buffered-file-serializer.c",
        "util/cf-lexer.c",
        "util/cf-parser.c",
        "util/config-file.c",
        "util/crc32.c",
        "util/dstr.c",
        "util/file-serializer.c",
        "util/lexer.c",
        "util/task.c",
        "util/text-lookup.c",
        "util/utf8.c",
        "../rust/libobs-rs/tests/stub/reference.c",
    ];
    /// Files that both versions use, as in libobs
    const SHARED: [&str; 3] = [
        "util/dstr-printf.c",
        "util/platform.c",
        "../rust/libobs-rs/tests/stub/host.c",
    ];

    fn compile(build: &cc::Build, name: &str, sources: &[&str]) {
        let mut build = build.clone();
        for source in sources {
            let path = format!("../../libobs/{source}");
            println!("cargo::rerun-if-changed={path}");
            build.file(path);
        }
        build.compile(name);
    }

    pub fn build() {
        println!("cargo::rerun-if-changed=exports.txt");
        println!("cargo::rerun-if-changed=tests/stub");
        let windows = std::env::var("CARGO_CFG_WINDOWS").is_ok();
        let gnu = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu");
        let mut shared = cc::Build::new();
        shared
            .warnings(false)
            .opt_level(2)
            .include("../../libobs")
            .include("tests/stub");
        if windows {
            shared
                .define("PTW32_STATIC_LIB", None)
                .include("../../deps/w32-pthreads");
            if gnu {
                // Together with mingw.c, this replaces what MinGW lacks.
                shared
                    .define("TIME_UTC", "1")
                    .define("min(a, b)", "((a) < (b) ? (a) : (b))")
                    .define("max(a, b)", "((a) > (b) ? (a) : (b))");
            }
        }

        // The replaced functions are renamed to `c_*`.
        let mut replaced = shared.clone();
        for symbol in include_str!("exports.txt").lines() {
            replaced.define(symbol, Some(format!("c_{symbol}").as_str()));
        }
        // For strings without a size, utf8.c compares with a pointer outside of any object.
        // GCC's optimiser makes use of that and drops characters.
        let (unoptimised, optimised): (Vec<_>, Vec<_>) =
            REPLACED.into_iter().partition(|source| *source == "util/utf8.c");
        compile(&replaced, "libobs_reference", &optimised);
        compile(replaced.opt_level(0), "libobs_reference_unoptimised", &unoptimised);

        let mut sources = SHARED.to_vec();
        if windows {
            sources.push("util/threading-windows.c");
            if gnu {
                sources.push("../rust/libobs-rs/tests/stub/mingw.c");
            }
            compile(
                shared.clone().define("__CLEANUP_C", None).define("PTW32_BUILD", None),
                "pthreads",
                &["../deps/w32-pthreads/pthread.c"],
            );
        } else {
            sources.extend(["util/platform-nix.c", "util/threading-posix.c"]);
            println!("cargo::rustc-link-lib=uuid");
        }
        compile(&shared, "libobs_shared", &sources);
        if windows {
            println!("cargo::rustc-link-lib=ws2_32");
        }
    }
}
