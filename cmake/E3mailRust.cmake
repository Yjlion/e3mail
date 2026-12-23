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
    # Android: link through the NDK's wrapper, too (see below).
    if(ANDROID)
        corrosion_set_linker(${crate} ${e3_clang})
        corrosion_set_env_vars(${crate}
            "RANLIB_${Rust_CARGO_TARGET}=${CMAKE_RANLIB}"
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
    set(e3_qmake)
    if(ANDROID)
        # Corrosion hands crates that build C and C++ the compiler CMake has,
        # a plain clang that knows neither the target nor the API level. The
        # NDK's wrappers do.
        get_filename_component(e3_ndk_bin ${CMAKE_CXX_COMPILER} DIRECTORY)
        string(REGEX REPLACE "^android-" "" e3_api "${ANDROID_PLATFORM}")
        set(e3_clang ${e3_ndk_bin}/${Rust_CARGO_TARGET}${e3_api}-clang)
        if(NOT EXISTS ${e3_clang})
            message(FATAL_ERROR "No NDK compiler at ${e3_clang}; set Rust_CARGO_TARGET")
        endif()
        set(e3_plain_c "${CMAKE_C_COMPILER}")
        set(e3_plain_cxx "${CMAKE_CXX_COMPILER}")
        set(CMAKE_C_COMPILER ${e3_clang})
        set(CMAKE_CXX_COMPILER ${e3_clang}++)
        # The qmake target is the desktop Qt's; this one names Android's
        # headers and libraries, and the desktop's tools.
        set(e3_qmake QMAKE ${QT6_INSTALL_PREFIX}/bin/qmake)
    endif()
    cxx_qt_import_crate(
        MANIFEST_PATH ${PROJECT_SOURCE_DIR}/Cargo.toml
        CRATES e3qt
        CRATE_TYPES staticlib
        LOCKED
        ${e3_qmake}
        QT_MODULES Qt6::Core Qt6::Gui Qt6::Qml Qt6::Quick)
    if(ANDROID)
        set(CMAKE_C_COMPILER "${e3_plain_c}")
        set(CMAKE_CXX_COMPILER "${e3_plain_cxx}")
    endif()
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
