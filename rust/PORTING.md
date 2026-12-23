# Rewriting OBS in Rust

The goal is all of OBS Studio in Rust. OBS stays usable throughout: each step replaces
C or C++ files with Rust that exports the same functions, so the rest of OBS and
existing plugins do not notice.

## Rules

- **One interface.** The C headers stay as they are until nothing written in C uses them.
- **Compare, then replace.** Tests feed the same input to the Rust function and to the C
  original. Only differences that fix a bug are allowed, and they are listed below.
- **C stays until proven.** `ENABLE_RUST=OFF` builds the C files instead. They are
  deleted once the Rust version has worked in a real OBS session on Windows.

## Status

Line counts are C, C++ and Objective-C including headers, without `deps/`: 396,141.

| Step | Component | Lines | State |
|---|---|---:|---|
| 1 | Packet parsing: H.264, HEVC, AV1; bit reader, CRC-32, UTF-8 | 1,278 | **ported** |
| 2 | Rest of `libobs/util`, `callback` (strings, config files, lexer, threads, profiler, signals) | 18,600 | |
| 3 | `libobs/media-io` (video and audio output threads, conversion, resampling) | 3,600 | |
| 4 | `libobs/graphics` (math, effect and shader parsers, textures) | 17,000 | |
| 5 | `libobs-d3d11` and `libobs-winrt` | 8,100 | |
| 6 | `libobs` core (sources, scenes, encoders, outputs, settings, hotkeys, audio) | 50,000 | |
| 7 | Windows plugins: capture, WASAPI, DirectShow, NVENC, QSV, FFmpeg, filters, streaming outputs | about 100,000 | display capture written as a separate source |
| 8 | `frontend` and `shared` (Qt user interface) | 112,000 | |
| 9 | Linux and macOS: `libobs-opengl`, `libobs-metal`, their plugins | about 40,000 | |

The remaining plugin lines belong to vendor SDK headers and hardware-specific plugins
(DeckLink, AJA), which are bound rather than rewritten. The same holds for libraries OBS
uses, such as FFmpeg, x264 and Qt.

## Differences from C

- **AV1 packets with wrong sizes.** `obs_av1_keyframe` and `obs_extract_av1_headers`
  trusted the size in each OBU header and read past the packet if it was too large. The
  Rust version stops at the end of the packet.
- **Strings without a size.** With `-O2`, GCC compiled `utf8_to_wchar` so that it dropped
  characters when called without a size, because of an out-of-range pointer comparison.
  libobs always passes a size, so OBS itself was not affected.
- **H.264 headers that end early.** C shifted an `int` by 32, with a result that depended
  on the compiler. Rust always returns the value unoptimised x86 code gave.

## Adding a component

1. Write it in `libobs-rs/src` and list its functions in `libobs-rs/exports.txt`.
2. Add the C file to `libobs-rs/build.rs` and a comparison to `tests/against_c.rs`.
3. In `libobs/CMakeLists.txt`, compile the C file only without `ENABLE_RUST`.
4. Run `cargo test --release -p libobs-rs --features reference`, then
   `obs-rust-capture/tests/libobs/run.sh <build directory>` against the new libobs.
