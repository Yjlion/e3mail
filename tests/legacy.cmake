# The C++ engine's tests, until the cutover.

# Shared test helpers: the in-process fake mail system, and an in-process
# network between devices.
add_library(e3testsupport STATIC FakeMailServer.cpp FakeMailServer.h FakeOAuthServer.cpp FakeOAuthServer.h
    FakeCloud.cpp FakeCloud.h
    LoopbackTransport.cpp LoopbackTransport.h DeviceClone.cpp DeviceClone.h)
target_link_libraries(e3testsupport PUBLIC e3core Qt6::Network Qt6::Test)
target_include_directories(e3testsupport PUBLIC ${CMAKE_CURRENT_SOURCE_DIR})
set_target_properties(e3testsupport PROPERTIES AUTOMOC ON)

file(GLOB E3_TEST_SOURCES CONFIGURE_DEPENDS ${CMAKE_CURRENT_SOURCE_DIR}/tst_*.cpp)
if(NOT E3MAIL_P2P)
    list(FILTER E3_TEST_SOURCES EXCLUDE REGEX "tst_p2p")
endif()
list(FILTER E3_TEST_SOURCES EXCLUDE REGEX "tst_(formatting|notifier|qrscan|richtext|timegrid)")
foreach(src ${E3_TEST_SOURCES})
    get_filename_component(stem ${src} NAME_WE)
    string(REPLACE "tst_" "" name ${stem})
    if(EXISTS ${CMAKE_CURRENT_SOURCE_DIR}/${name}_support.cpp)
        e3_add_test(${name} ${name}_support.cpp)
    else()
        e3_add_test(${name})
    endif()
    target_link_libraries(tst_${name} PRIVATE e3core e3testsupport)
endforeach()

# iCalendar again where the clock is not UTC's: what an event's times mean
# must not depend on where it is read (CI's machines are all in UTC).
# Windows does not take its zone from TZ.
if(NOT WIN32)
    add_test(NAME ical_west COMMAND tst_ical)
    set_tests_properties(ical_west PROPERTIES
        ENVIRONMENT "QT_QPA_PLATFORM=offscreen;QT_LOGGING_RULES=e3.*.info=false;TZ=America/Los_Angeles")
endif()

# Signing in in a browser (src/oauthflow), against FakeOAuthServer.
target_link_libraries(tst_oauth PRIVATE e3oauthflow)
target_compile_definitions(tst_oauth PRIVATE E3MAIL_TEST_BUILT_GOOGLE_ID="${E3MAIL_OAUTH_GOOGLE_ID}")

# Not a test: builds the demonstration mailbox used for screenshots.
add_executable(e3mail-fixtures make_fixtures.cpp)
target_link_libraries(e3mail-fixtures PRIVATE e3core e3testsupport)
e3mail_set_warnings(e3mail-fixtures)
