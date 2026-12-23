# Links the parts of libobs that have been rewritten in Rust (rust/libobs-rs).
#
# With ENABLE_RUST=OFF the C sources they replace are compiled instead.

include_guard(DIRECTORY)

find_program(CARGO_EXECUTABLE cargo HINTS "$ENV{CARGO_HOME}/bin" "$ENV{HOME}/.cargo/bin" "$ENV{USERPROFILE}/.cargo/bin")
mark_as_advanced(CARGO_EXECUTABLE)

if(CARGO_EXECUTABLE)
  set(_have_cargo ON)
else()
  set(_have_cargo OFF)
endif()
option(ENABLE_RUST "Use the Rust implementations of libobs components (requires cargo)" ${_have_cargo})
unset(_have_cargo)

if(NOT ENABLE_RUST)
  message(STATUS "libobs: Rust components disabled, using the C implementations")
  return()
endif()

if(NOT CARGO_EXECUTABLE)
  message(FATAL_ERROR "ENABLE_RUST needs cargo. Install Rust from https://rustup.rs or set ENABLE_RUST=OFF.")
endif()

set(_architecture "${CMAKE_SYSTEM_PROCESSOR}")
if(OS_WINDOWS)
  set(_architecture "${CMAKE_VS_PLATFORM_NAME}")
elseif(OS_MACOS AND CMAKE_OSX_ARCHITECTURES)
  set(_architecture "${CMAKE_OSX_ARCHITECTURES}")
endif()

if(_architecture MATCHES "^(x64|x86_64|AMD64|amd64)$")
  set(_architecture x86_64)
elseif(_architecture MATCHES "^(ARM64|arm64|aarch64)$")
  set(_architecture aarch64)
else()
  message(FATAL_ERROR "libobs: no Rust target for '${_architecture}'. Set ENABLE_RUST=OFF.")
endif()

if(OS_WINDOWS)
  set(_target ${_architecture}-pc-windows-msvc)
  set(_library libobs_rs.lib)
elseif(OS_MACOS)
  set(_target ${_architecture}-apple-darwin)
  set(_library liblibobs_rs.a)
elseif(OS_LINUX)
  set(_target ${_architecture}-unknown-linux-gnu)
  set(_library liblibobs_rs.a)
else()
  message(FATAL_ERROR "libobs: Rust components are not set up for ${CMAKE_SYSTEM_NAME}. Set ENABLE_RUST=OFF.")
endif()

set(_rust_dir "${CMAKE_SOURCE_DIR}/rust")
set(_target_dir "${CMAKE_BINARY_DIR}/rust")
set(_library "${_target_dir}/${_target}/release/${_library}")

# Cargo decides what is out of date, so this always runs.
add_custom_target(
  libobs-rs-build
  COMMAND
    ${CMAKE_COMMAND} -E env "MACOSX_DEPLOYMENT_TARGET=${CMAKE_OSX_DEPLOYMENT_TARGET}" "${CARGO_EXECUTABLE}" rustc --quiet
    --locked --release --package libobs-rs --lib --crate-type staticlib --target ${_target} --target-dir
    "${_target_dir}"
  WORKING_DIRECTORY "${_rust_dir}"
  BYPRODUCTS "${_library}"
  COMMENT "Building the Rust components of libobs"
  VERBATIM
)
add_dependencies(libobs libobs-rs-build)
target_link_libraries(libobs PRIVATE "${_library}")
if(OS_WINDOWS)
  target_link_libraries(libobs PRIVATE dbghelp ntdll synchronization userenv ws2_32)
endif()

# A linker takes only what is referenced from a static library, and plugins use functions
# that libobs itself does not. This keeps and exports every function in the list.
file(STRINGS "${_rust_dir}/libobs-rs/exports.txt" _symbols)
# Internal to libobs
list(REMOVE_ITEM _symbols utf8_to_wchar wchar_to_utf8)
set_property(
  DIRECTORY
  APPEND
  PROPERTY CMAKE_CONFIGURE_DEPENDS "${_rust_dir}/libobs-rs/exports.txt"
)
if(NOT ENABLE_HEVC)
  list(FILTER _symbols EXCLUDE REGEX "hevc")
endif()
foreach(_symbol IN LISTS _symbols)
  if(OS_WINDOWS)
    target_link_options(libobs PRIVATE "LINKER:/EXPORT:${_symbol}")
  elseif(OS_MACOS)
    target_link_options(libobs PRIVATE "LINKER:-u,_${_symbol}")
  else()
    target_link_options(libobs PRIVATE "LINKER:-u,${_symbol}")
  endif()
endforeach()

if(OS_LINUX)
  target_link_options(
    libobs
    PRIVATE "LINKER:--version-script=${CMAKE_CURRENT_SOURCE_DIR}/cmake/linux/rust-symbols.map"
  )
elseif(OS_MACOS)
  target_link_options(libobs PRIVATE "LINKER:-unexported_symbol,__R*" "LINKER:-unexported_symbol,_rust_*"
                      "LINKER:-unexported_symbol,_utf8_to_wchar" "LINKER:-unexported_symbol,_wchar_to_utf8"
  )
endif()

message(STATUS "libobs: Rust components enabled (${_target})")

unset(_architecture)
unset(_library)
unset(_rust_dir)
unset(_symbols)
unset(_target)
unset(_target_dir)
