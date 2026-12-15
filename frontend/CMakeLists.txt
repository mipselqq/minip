cmake_minimum_required(VERSION 3.21)
project(minip_frontend LANGUAGES CXX)

find_package(Qt6 6.4 REQUIRED COMPONENTS Network Quick QuickControls2 Widgets)
if(APPLE AND TARGET WrapOpenGL::WrapOpenGL AND NOT WrapOpenGL_AGL)
    get_target_property(qt_opengl_libs WrapOpenGL::WrapOpenGL INTERFACE_LINK_LIBRARIES)
    if("-framework AGL" IN_LIST qt_opengl_libs)
        list(REMOVE_ITEM qt_opengl_libs "-framework AGL")
        set_property(TARGET WrapOpenGL::WrapOpenGL PROPERTY INTERFACE_LINK_LIBRARIES "${qt_opengl_libs}")
    endif()
endif()

set(CMAKE_AUTOMOC ON)
set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_executable(minip main.cpp Backend.cpp Backend.h Desktop.cpp Desktop.h MinipApplication.cpp MinipApplication.h StatusIcon.cpp StatusIcon.h ProfileTable.cpp ProfileTable.h LogModel.cpp LogModel.h)
target_link_libraries(minip PRIVATE Qt6::Network Qt6::Quick Qt6::QuickControls2 Qt6::Widgets)
qt_add_resources(minip "ui" PREFIX "/" FILES Main.qml ProfileView.qml Operations.qml RoutingEditor.qml SubscriptionSources.qml AdvancedSettings.qml ConfirmDialog.qml ConfirmShortcut.qml DialogWindow.qml MeasurementColors.js ConnectionDrawer.qml LogView.qml PixelListView.qml PressTapHandler.qml SpeedtestPage.qml)
install(TARGETS minip RUNTIME DESTINATION bin)

option(MINIP_FRONTEND_TESTS "Build the Qt frontend regression checks" OFF)
if(MINIP_FRONTEND_TESTS)
    enable_testing()
    find_package(Qt6 6.4 REQUIRED COMPONENTS Test)
    add_executable(minip_frontend_test tests/GuiTest.cpp Backend.cpp Desktop.cpp MinipApplication.cpp
                   ProfileTable.cpp StatusIcon.cpp LogModel.cpp)
    target_include_directories(minip_frontend_test PRIVATE .)
    target_compile_definitions(minip_frontend_test PRIVATE APP_DIR="${CMAKE_CURRENT_SOURCE_DIR}")
    target_link_libraries(minip_frontend_test PRIVATE
                          Qt6::Quick Qt6::QuickControls2 Qt6::Widgets Qt6::Test)
    add_test(NAME minip_frontend COMMAND minip_frontend_test)
    set_tests_properties(minip_frontend PROPERTIES ENVIRONMENT
        "QT_QPA_PLATFORM=offscreen;MINIP_BACKEND=${CMAKE_CURRENT_SOURCE_DIR}/tests/mock_backend.py")
endif()
