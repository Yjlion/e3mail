# The Rust crate in src/p2p (Iroh), built by cargo through Corrosion
# (ADR 0010). It needs cargo on PATH; E3MAIL_P2P=OFF builds without sync.
corrosion_import_crate(MANIFEST_PATH ${PROJECT_SOURCE_DIR}/src/p2p/Cargo.toml
    CRATES e3p2p
    CRATE_TYPES staticlib
    LOCKED)
target_include_directories(e3p2p INTERFACE ${PROJECT_SOURCE_DIR}/src/p2p)

# macOS: what iroh's dependencies call in the system (network interfaces and
# proxies, the keychain's certificate checks). Corrosion adds only what the
# Rust standard library needs.
if(APPLE)
    target_link_libraries(e3p2p INTERFACE "-framework CoreFoundation" "-framework Security"
        "-framework SystemConfiguration")
endif()

e3mail_rust_linker(e3p2p)

# The crate's own tests: framing, the accept list, two endpoints on this
# machine without a relay.
if(E3MAIL_BUILD_TESTS AND NOT ANDROID AND NOT CMAKE_CROSSCOMPILING)
    find_program(E3MAIL_CARGO cargo HINTS $ENV{HOME}/.cargo/bin)
    if(E3MAIL_CARGO)
        add_test(NAME p2p_cargo
            COMMAND ${E3MAIL_CARGO} test --locked --manifest-path ${PROJECT_SOURCE_DIR}/src/p2p/Cargo.toml
                --target-dir ${CMAKE_BINARY_DIR}/p2p-test)
        if(e3_msvc_linker)
            set_tests_properties(p2p_cargo PROPERTIES ENVIRONMENT "${e3_msvc_linker}")
        endif()
    endif()
endif()
