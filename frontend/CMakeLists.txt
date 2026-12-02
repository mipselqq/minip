cmake_minimum_required(VERSION 3.21)
project(minip_frontend LANGUAGES CXX)

find_package(Qt6 6.4 REQUIRED COMPONENTS Quick QuickControls2 Widgets)
set(CMAKE_AUTOMOC ON)
set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_executable(minip main.cpp Backend.cpp Backend.h Desktop.cpp Desktop.h StatusIcon.cpp StatusIcon.h ProfileTable.cpp ProfileTable.h)
target_link_libraries(minip PRIVATE Qt6::Quick Qt6::QuickControls2 Qt6::Widgets)
qt_add_resources(minip "ui" PREFIX "/" FILES Main.qml ProfileView.qml Operations.qml RoutingEditor.qml AdvancedSettings.qml)
install(TARGETS minip RUNTIME DESTINATION bin)
