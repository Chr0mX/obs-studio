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
| 2a | `libobs/util` and `callback`: allocator, strings, settings files, lexer and preprocessor, translations, serializers, task queue, procedures, signals | 7,493 | **ported** |
| 2b | Rest of `libobs/util`: threads, processes, platform functions, profiler, logging | 11,100 | |
| 3 | `libobs/media-io` (video and audio output threads, conversion, resampling) | 3,600 | |
| 4 | `libobs/graphics` (math, effect and shader parsers, textures) | 17,000 | |
| 5 | `libobs-d3d11` and `libobs-winrt` | 8,100 | |
| 6 | `libobs` core (sources, scenes, encoders, outputs, settings, hotkeys, audio) | 50,000 | |
| 7 | Windows plugins: capture, WASAPI, DirectShow, NVENC, QSV, FFmpeg, filters, streaming outputs | 119,000 | display capture written as a separate source |
| 8 | `frontend` and `shared` (Qt user interface) | 112,000 | |
| 9 | Linux and macOS: `libobs-opengl`, `libobs-metal`, their plugins | about 40,000 | |

The remaining plugin lines belong to vendor SDK headers and hardware-specific plugins
(DeckLink, AJA), which are bound rather than rewritten. The same holds for libraries OBS
uses, such as FFmpeg, x264 and Qt.

Steps 1 and 2a are 2.2 % of the lines. `util/dstr-printf.c` stays in C for now: stable Rust
cannot define functions with variable arguments.

## Differences from C

- **AV1 packets with wrong sizes.** `obs_av1_keyframe` and `obs_extract_av1_headers`
  trusted the size in each OBU header and read past the packet if it was too large. The
  Rust version stops at the end of the packet.
- **Strings without a size.** With `-O2`, GCC compiled `utf8_to_wchar` so that it dropped
  characters when called without a size, because of an out-of-range pointer comparison.
  libobs always passes a size, so OBS itself was not affected.
- **H.264 headers that end early.** C shifted an `int` by 32, with a result that depended
  on the compiler. Rust always returns the value unoptimised x86 code gave.

Memory:

- **Alignment after `brealloc`.** When the system moved a block, C could return an address
  that was not aligned to 32 bytes, although code using SIMD relies on that.
- **`dstr_insert_ch`** wrote one byte past the end of the block when there was no room left.
- **Positions outside of a string** in `dstr_mid`, `dstr_left`, `dstr_remove` and others are
  limited to its length.

Effect and shader files (`cf-lexer.c`, `cf-parser.c`, `lexer.c`):

- **Errors in included files** referred to a variable that no longer existed. C printed a
  wrong line or crashed; now the file and line are right.
- **Macros and files that contain themselves** ended in a stack overflow. Now they are an
  error after 200 levels.
- **`_D3D11` or `_OPENGL` outside of `#ifdef`** crashed.
- **Text that ends in the middle** of a comment, escape sequence or macro call was read past
  its end, as were numbers with a sign in `valid_int_str` and `valid_float_str`.
- **"Could not open file"** contained the rest of the source file after the name.

Settings files (`config-file.c`):

- **Repeated keys.** The last one always counts. In C it depended on how many keys there
  were.
- **`config_save_safe` without a file name** wrote a file called `.tmp` into the current
  directory.

Procedures and signals (`callback`):

- **Global callbacks** were compared including unused bytes of the structure. Connecting
  could add the same callback twice, and disconnecting could leave it connected, to be
  called with data that may be gone.
- **Signals inside a callback for the same signal** could skip callbacks, or make
  `signal_handler_remove_current` remove the wrong one or none. `disconnect_global` had no
  effect in a global callback.
- **Declarations without a name** crashed. Now they are reported.

Files:

- **Write errors in the buffered writer**, such as a full disk, could make it wait forever,
  as could blocks larger than the buffer. Now writing fails.
- **`file_output_serializer_init_safe`** keeps the old file if the new one could not be
  written completely.
- After a seek that fails, the position stays where it was.

## Adding a component

1. Write it in `libobs-rs/src` and list its functions in `libobs-rs/exports.txt`.
2. Add the C file to `libobs-rs/build.rs` and a comparison to `libobs-rs/tests`.
3. In `libobs/CMakeLists.txt`, compile the C file only without `ENABLE_RUST`.
4. Run `cargo test --release -p libobs-rs --features reference`, which needs `uthash.h`
   (and on Linux `uuid.h`) where the C compiler finds it, then
   `obs-rust-capture/tests/libobs/run.sh <build directory>` against the new libobs.
