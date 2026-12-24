# New-mail notifications: gathering and wording, separate so tests can reach
# it. The platform backends are in the app.
add_library(e3notifier STATIC controllers/Notifier.cpp controllers/Notifier.h)
target_include_directories(e3notifier PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/controllers)
target_link_libraries(e3notifier PUBLIC Qt6::Core)
e3mail_set_warnings(e3notifier)

# Project Nayuki's QR code generator (MIT), as published.
add_library(qrcodegen STATIC third_party/qrcodegen/qrcodegen.cpp third_party/qrcodegen/qrcodegen.hpp)
target_include_directories(qrcodegen PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/third_party/qrcodegen)

# Reading a QR code from an image (zxing-cpp), separate so tests can reach it.
if(E3MAIL_CAMERA)
    add_library(e3qrdecode STATIC controllers/QrDecode.cpp controllers/QrDecode.h)
    target_include_directories(e3qrdecode PUBLIC ${CMAKE_CURRENT_SOURCE_DIR}/controllers)
    target_link_libraries(e3qrdecode PUBLIC Qt6::Gui PRIVATE ZXing::ZXing)
    e3mail_set_warnings(e3qrdecode)
endif()

qt_add_executable(e3mail WIN32 MACOSX_BUNDLE
    main.cpp
    NetworkBarrier.cpp NetworkBarrier.h
    controllers/NotifierBackends.cpp controllers/NotifierBackends.h
    # The words of the Rust side, for lupdate, which does not read Rust.
    translations/engine_strings.cpp
)

file(GLOB E3_QML_FILES RELATIVE ${CMAKE_CURRENT_SOURCE_DIR} CONFIGURE_DEPENDS
    qml/*.qml qml/components/*.qml)
file(GLOB E3_ICONS RELATIVE ${CMAKE_CURRENT_SOURCE_DIR} CONFIGURE_DEPENDS qml/icons/*.svg)
set_source_files_properties(qml/Theme.qml PROPERTIES QT_QML_SINGLETON_TYPE TRUE)
set(E3_CAMERA_SOURCES)
if(E3MAIL_CAMERA)
    set(E3_CAMERA_SOURCES controllers/QrScanner.cpp controllers/QrScanner.h)
else()
    list(REMOVE_ITEM E3_QML_FILES qml/ScanView.qml) # it imports QtMultimedia
endif()

qt_add_qml_module(e3mail
    URI E3mail
    VERSION 1.0
    QML_FILES ${E3_QML_FILES}
    RESOURCES ${E3_ICONS}
    SOURCES
        controllers/AndroidSync.cpp controllers/AndroidSync.h
        controllers/Device.cpp controllers/Device.h
        controllers/Languages.cpp controllers/Languages.h
        controllers/QrImageProvider.cpp controllers/QrImageProvider.h
        controllers/SourceHighlighter.cpp controllers/SourceHighlighter.h
        controllers/TextFormatter.cpp controllers/TextFormatter.h
        controllers/UnlockGate.cpp controllers/UnlockGate.h
        ${E3_CAMERA_SOURCES}
)

# Translations: src/app/translations/e3mail_<lang>.ts, one per language in
# I18N_TRANSLATED_LANGUAGES, plus e3mail_en.ts for English plurals. Refresh
# them from the sources with `cmake --build --preset dev --target
# update_translations`, after `scripts/rust-strings.py` if crates/e3qt
# changed. Compiled into the binary under :/i18n.
qt_add_translations(TARGETS e3mail
    SOURCE_TARGETS e3mail e3notifier
    TS_FILE_DIR translations
    PLURALS_TS_FILE translations/e3mail_en.ts
    RESOURCE_PREFIX /i18n
    LUPDATE_OPTIONS -no-obsolete -locations none)

target_include_directories(e3mail PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}
    ${CMAKE_CURRENT_SOURCE_DIR}/controllers)
target_compile_definitions(e3mail PRIVATE E3MAIL_VERSION="${PROJECT_VERSION}")
target_link_libraries(e3mail PRIVATE
    e3engine e3notifier qrcodegen Qt6::Gui Qt6::Network Qt6::Qml Qt6::Quick Qt6::QuickControls2 Qt6::Svg)
if(E3MAIL_CAMERA)
    target_link_libraries(e3mail PRIVATE e3qrdecode Qt6::Multimedia Qt6::Concurrent)
    target_compile_definitions(e3mail PRIVATE E3MAIL_HAVE_CAMERA=1)
endif()
if(CMAKE_SYSTEM_NAME STREQUAL "Linux")
    target_link_libraries(e3mail PRIVATE Qt6::DBus)
elseif(NOT ANDROID)
    target_link_libraries(e3mail PRIVATE Qt6::Widgets)
endif()
e3mail_set_warnings(e3mail)
# Links the QML module of the Rust crate, with a static Qt its plugins too.
qt_import_qml_plugins(e3mail)

set_target_properties(e3mail PROPERTIES
    MACOSX_BUNDLE_GUI_IDENTIFIER org.e3mail.e3mail
    MACOSX_BUNDLE_BUNDLE_NAME e3mail
    MACOSX_BUNDLE_BUNDLE_VERSION ${PROJECT_VERSION}
    MACOSX_BUNDLE_SHORT_VERSION_STRING ${PROJECT_VERSION})

if(ANDROID)
    # Version code: major, minor, patch, two digits each (0.1.1 -> 101).
    # Google Play refuses a code it has seen, so each release needs a higher
    # version than the last one uploaded.
    if(PROJECT_VERSION_MINOR GREATER 99 OR PROJECT_VERSION_PATCH GREATER 99)
        message(FATAL_ERROR "Version ${PROJECT_VERSION}: minor and patch must be below 100 for the Android version code.")
    endif()
    math(EXPR e3_version_code
        "${PROJECT_VERSION_MAJOR} * 10000 + ${PROJECT_VERSION_MINOR} * 100 + ${PROJECT_VERSION_PATCH}")
    if(e3_version_code LESS 1)
        set(e3_version_code 1) # a build without a version (0.0.0); never one for Play
    endif()
    set_target_properties(e3mail PROPERTIES
        QT_ANDROID_PACKAGE_SOURCE_DIR ${PROJECT_SOURCE_DIR}/packaging/android
        QT_ANDROID_PACKAGE_NAME org.e3mail.e3mail
        QT_ANDROID_APP_NAME e3mail
        QT_ANDROID_MIN_SDK_VERSION 28
        QT_ANDROID_TARGET_SDK_VERSION 36
        QT_ANDROID_VERSION_NAME ${PROJECT_VERSION}
        QT_ANDROID_VERSION_CODE ${e3_version_code})
elseif(WIN32)
    target_sources(e3mail PRIVATE ${PROJECT_SOURCE_DIR}/packaging/windows/e3mail.rc)
elseif(APPLE)
    set(E3_ICNS ${PROJECT_SOURCE_DIR}/packaging/macos/e3mail.icns)
    set_source_files_properties(${E3_ICNS} PROPERTIES MACOSX_PACKAGE_LOCATION Resources)
    target_sources(e3mail PRIVATE ${E3_ICNS})
    set_target_properties(e3mail PROPERTIES MACOSX_BUNDLE_ICON_FILE e3mail.icns)
endif()

# On Android the app is a library inside the package androiddeployqt builds.
if(NOT ANDROID)
    install(TARGETS e3mail
        BUNDLE DESTINATION .
        RUNTIME DESTINATION ${CMAKE_INSTALL_BINDIR})
endif()
