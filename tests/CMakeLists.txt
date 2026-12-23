# The app's C++, and its QML. The engine's tests are Rust's: cargo test.
#
# Each tst_<name>.cpp is one Qt Test executable registered with CTest.
function(e3_add_test name)
    add_executable(tst_${name} tst_${name}.cpp ${ARGN})
    target_link_libraries(tst_${name} PRIVATE Qt6::Test)
    target_compile_definitions(tst_${name} PRIVATE
        E3_TEST_DATA="${CMAKE_CURRENT_SOURCE_DIR}/data")
    set_target_properties(tst_${name} PROPERTIES AUTOMOC ON)
    e3mail_set_warnings(tst_${name})
    add_test(NAME ${name} COMMAND tst_${name})
    set_tests_properties(${name} PROPERTIES
        ENVIRONMENT "QT_QPA_PLATFORM=offscreen;QT_LOGGING_RULES=e3.*.info=false")
endfunction()

if(E3MAIL_BUILD_LEGACY)
    include(legacy.cmake)
endif()

if(E3MAIL_BUILD_APP)
    # Every translation complete, with its placeholders intact.
    find_package(Python3 COMPONENTS Interpreter)
    if(Python3_FOUND)
        add_test(NAME translations
            COMMAND Python3::Interpreter ${PROJECT_SOURCE_DIR}/scripts/check-translations.py)
        add_test(NAME rust_strings
            COMMAND Python3::Interpreter ${PROJECT_SOURCE_DIR}/scripts/rust-strings.py --check)
    endif()
    e3_add_test(richtext)
    target_link_libraries(tst_richtext PRIVATE e3qt Qt6::Gui)
    e3_add_test(barrier)
    target_sources(tst_barrier PRIVATE ${PROJECT_SOURCE_DIR}/src/app/NetworkBarrier.cpp ${PROJECT_SOURCE_DIR}/src/app/NetworkBarrier.h)
    target_include_directories(tst_barrier PRIVATE ${PROJECT_SOURCE_DIR}/src/app)
    target_link_libraries(tst_barrier PRIVATE Qt6::Network Qt6::Qml Qt6::Quick)
    e3_add_test(notifier)
    target_link_libraries(tst_notifier PRIVATE e3notifier)
    if(E3MAIL_CAMERA)
        e3_add_test(qrscan)
        # Codes drawn as the app draws them, read back as the camera reads them.
        target_sources(tst_qrscan PRIVATE ${PROJECT_SOURCE_DIR}/src/app/controllers/QrImageProvider.cpp)
        target_include_directories(tst_qrscan PRIVATE ${PROJECT_SOURCE_DIR}/src/app/controllers)
        target_link_libraries(tst_qrscan PRIVATE e3qrdecode qrcodegen Qt6::Quick)
    endif()
    # The editor's formatter, driven through a real TextArea.
    e3_add_test(formatting)
    target_sources(tst_formatting PRIVATE ${PROJECT_SOURCE_DIR}/src/app/controllers/TextFormatter.cpp)
    target_include_directories(tst_formatting PRIVATE ${PROJECT_SOURCE_DIR}/src/app/controllers)
    target_link_libraries(tst_formatting PRIVATE e3qt Qt6::Quick Qt6::QuickControls2)
    # The calendar's grid of hours, the real TimeGrid.qml, clicked and
    # dragged offscreen. It needs nothing of the app but the theme, so the
    # two files are copied into an import path of the test's own and read
    # from there when it runs. (A QML module built from files outside this
    # directory puts ".." into the names of its generated files, which
    # Windows refuses.)
    set(E3_TIMEGRID_IMPORT ${CMAKE_CURRENT_BINARY_DIR}/timegrid-import)
    foreach(qml TimeGrid Theme)
        configure_file(${PROJECT_SOURCE_DIR}/src/app/qml/${qml}.qml ${E3_TIMEGRID_IMPORT}/E3mail/${qml}.qml COPYONLY)
    endforeach()
    file(WRITE ${E3_TIMEGRID_IMPORT}/E3mail/qmldir "module E3mail\nsingleton Theme 1.0 Theme.qml\nTimeGrid 1.0 TimeGrid.qml\n")
    e3_add_test(timegrid)
    target_compile_definitions(tst_timegrid PRIVATE E3_TIMEGRID_IMPORT="${E3_TIMEGRID_IMPORT}")
    target_link_libraries(tst_timegrid PRIVATE Qt6::Quick Qt6::QuickControls2)
    # Boots the real QML application offscreen against an empty data
    # directory: every QML file must load and every type must resolve.
    add_test(NAME app_smoke
        COMMAND e3mail --smoke-test --data-dir ${CMAKE_CURRENT_BINARY_DIR}/smoke-data)
    set_tests_properties(app_smoke PROPERTIES
        ENVIRONMENT "QT_QPA_PLATFORM=offscreen;E3MAIL_NO_KEYCHAIN=1"
        FAIL_REGULAR_EXPRESSION "qml: |\\.qml:[0-9]+|ReferenceError|TypeError|Cannot assign|is not a type")
    # The same, laid out right to left.
    add_test(NAME app_smoke_rtl
        COMMAND e3mail --smoke-test --lang ar --data-dir ${CMAKE_CURRENT_BINARY_DIR}/smoke-data-rtl)
    set_tests_properties(app_smoke_rtl PROPERTIES
        ENVIRONMENT "QT_QPA_PLATFORM=offscreen;E3MAIL_NO_KEYCHAIN=1"
        FAIL_REGULAR_EXPRESSION "qml: |\\.qml:[0-9]+|ReferenceError|TypeError|Cannot assign|is not a type")
    # A phone: the narrow layout, one pane at a time, both directions.
    add_test(NAME app_smoke_narrow
        COMMAND e3mail --smoke-test --size 400x820 --data-dir ${CMAKE_CURRENT_BINARY_DIR}/smoke-data-narrow)
    add_test(NAME app_smoke_narrow_rtl
        COMMAND e3mail --smoke-test --size 400x820 --lang ar --data-dir ${CMAKE_CURRENT_BINARY_DIR}/smoke-data-narrow-rtl)
    set_tests_properties(app_smoke_narrow app_smoke_narrow_rtl PROPERTIES
        ENVIRONMENT "QT_QPA_PLATFORM=offscreen;E3MAIL_NO_KEYCHAIN=1"
        FAIL_REGULAR_EXPRESSION "qml: |\\.qml:[0-9]+|ReferenceError|TypeError|Cannot assign|is not a type")
    # A device that last looked at the calendar as a week, or as a day:
    # the view opens that way, with the month never shown. That start once
    # hung the app, so these have a time limit.
    foreach(mode week day)
        file(WRITE ${CMAKE_CURRENT_BINARY_DIR}/smoke-data-${mode}/app.ini "[General]\ncalendarMode=${mode}\n")
    endforeach()
    add_test(NAME app_smoke_week
        COMMAND e3mail --smoke-test --page calendar --data-dir ${CMAKE_CURRENT_BINARY_DIR}/smoke-data-week)
    add_test(NAME app_smoke_day_narrow_rtl
        COMMAND e3mail --smoke-test --page calendar --size 400x820 --lang ar
                --data-dir ${CMAKE_CURRENT_BINARY_DIR}/smoke-data-day)
    set_tests_properties(app_smoke_week app_smoke_day_narrow_rtl PROPERTIES
        TIMEOUT 60
        ENVIRONMENT "QT_QPA_PLATFORM=offscreen;E3MAIL_NO_KEYCHAIN=1"
        FAIL_REGULAR_EXPRESSION "qml: |\\.qml:[0-9]+|ReferenceError|TypeError|Cannot assign|is not a type")
endif()
