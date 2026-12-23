# The Rust engine (ADR 0026), built by cargo through Corrosion. It needs
# cargo on PATH.
include(FetchContent)
FetchContent_Declare(Corrosion
    GIT_REPOSITORY https://github.com/corrosion-rs/corrosion.git
    GIT_TAG v0.6.1)
FetchContent_MakeAvailable(Corrosion)

# How rustc links for `crate`.
function(e3mail_rust_linker crate)
    # MSVC: name its linker. Under Git Bash, Git's own `link` comes first on
    # PATH, and rustc would run it for the crate and its build scripts (same
    # triple as the host, so one variable covers both). corrosion_set_linker
    # is ignored with MSVC.
    if(MSVC AND CMAKE_LINKER)
        string(TOUPPER "${Rust_CARGO_TARGET_CACHED}" triple)
        string(REPLACE "-" "_" triple "${triple}")
        corrosion_set_env_vars(${crate} "CARGO_TARGET_${triple}_LINKER=${CMAKE_LINKER}")
    endif()
    # Android: compile and link through the NDK's clang wrappers for this
    # target and API level, which Corrosion's plain clang lacks. The names
    # with dashes win over the ones Corrosion sets.
    if(ANDROID)
        get_filename_component(ndk_bin ${CMAKE_CXX_COMPILER} DIRECTORY)
        string(REGEX REPLACE "^android-" "" api "${ANDROID_PLATFORM}")
        set(clang ${ndk_bin}/${Rust_CARGO_TARGET}${api}-clang)
        if(NOT EXISTS ${clang})
            message(FATAL_ERROR "No NDK compiler at ${clang}; set Rust_CARGO_TARGET")
        endif()
        corrosion_set_linker(${crate} ${clang})
        corrosion_set_env_vars(${crate}
            "CC_${Rust_CARGO_TARGET}=${clang}"
            "CXX_${Rust_CARGO_TARGET}=${clang}++"
            "AR_${Rust_CARGO_TARGET}=${ndk_bin}/llvm-ar"
            "RANLIB_${Rust_CARGO_TARGET}=${ndk_bin}/llvm-ranlib"
            "ANDROID_NDK_ROOT=${ANDROID_NDK_ROOT}")
    endif()
endfunction()

# What the build says to the engine: its version, and the OAuth client IDs
# (ADR 0019), read with option_env!.
function(e3mail_rust_settings crate)
    corrosion_set_env_vars(${crate} "E3MAIL_VERSION=${PROJECT_VERSION}")
    foreach(name E3MAIL_OAUTH_GOOGLE_ID E3MAIL_OAUTH_GOOGLE_SECRET E3MAIL_OAUTH_MICROSOFT_ID)
        if(${name})
            corrosion_set_env_vars(${crate} "${name}=${${name}}")
        endif()
    endforeach()
    e3mail_rust_linker(${crate})
endfunction()

if(E3MAIL_BUILD_CLI AND NOT ANDROID)
    corrosion_import_crate(
        MANIFEST_PATH ${PROJECT_SOURCE_DIR}/Cargo.toml
        CRATES e3-cli
        CRATE_TYPES bin
        LOCKED)
    e3mail_rust_settings(e3mail-cli)
    install(PROGRAMS $<TARGET_FILE:e3mail-cli> DESTINATION ${CMAKE_INSTALL_BINDIR})
endif()

if(E3MAIL_BUILD_APP)
    # What the QML app sees of the engine: crates/e3qt, a static library of
    # Qt classes, imported as the QML module E3mail.Engine.
    # cxx-qt-cmake has no tag for 0.10 yet; this commit is its 0.10.0.
    FetchContent_Declare(CxxQt
        GIT_REPOSITORY https://github.com/kdab/cxx-qt-cmake.git
        GIT_TAG 64e63f560737b3b7f85ef8267c5918e4b8176d5a)
    FetchContent_MakeAvailable(CxxQt)
    # The app is linked with Qt's release libraries on every platform.
    set(CXX_QT_SUPPRESS_MSVC_RUNTIME_WARNING ON)
    cxx_qt_import_crate(
        MANIFEST_PATH ${PROJECT_SOURCE_DIR}/Cargo.toml
        CRATES e3qt
        CRATE_TYPES staticlib
        LOCKED
        QT_MODULES Qt6::Core Qt6::Gui Qt6::Qml Qt6::Quick)
    cxx_qt_import_qml_module(e3engine URI E3mail.Engine SOURCE_CRATE e3qt)
    # cxx-qt's generated headers do not pass our warnings.
    get_target_property(generated e3qt INTERFACE_INCLUDE_DIRECTORIES)
    set_property(TARGET e3qt APPEND PROPERTY INTERFACE_SYSTEM_INCLUDE_DIRECTORIES ${generated})
    target_include_directories(e3qt INTERFACE ${PROJECT_SOURCE_DIR}/crates/e3qt/cpp)
    e3mail_rust_settings(e3qt)
    # macOS: what iroh's dependencies call in the system (network interfaces
    # and proxies, the keychain's certificate checks). Corrosion adds only
    # what the Rust standard library needs.
    if(APPLE)
        target_link_libraries(e3qt INTERFACE "-framework CoreFoundation" "-framework Security"
            "-framework SystemConfiguration")
    endif()
endif()
