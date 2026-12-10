cmake_minimum_required(VERSION 3.16)

project(melon LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)

add_subdirectory(third_party/mcpe-linker)

# third_party/mcpe-linker defines PATH_MAX=256, which overflows Linux realpath() buffers
# (glibc PATH_MAX is 4096 and _FORTIFY_SOURCE aborts in __realpath_chk).
get_target_property(_linker_defs linker COMPILE_DEFINITIONS)
list(TRANSFORM _linker_defs REPLACE "^PATH_MAX=256$" "PATH_MAX=4096")
set_target_properties(linker PROPERTIES COMPILE_DEFINITIONS "${_linker_defs}")

get_target_property(_linker_opts linker COMPILE_OPTIONS)
set_target_properties(linker PROPERTIES COMPILE_OPTIONS
    "$<$<OR:$<AND:$<COMPILE_LANGUAGE:C>,$<C_COMPILER_ID:GNU>>,$<AND:$<COMPILE_LANGUAGE:CXX>,$<CXX_COMPILER_ID:GNU>>>:SHELL:-include ${CMAKE_CURRENT_SOURCE_DIR}/cpp/gcc_compat.hpp>;${_linker_opts}"
)

add_library(melon_bridge STATIC
    cpp/bridge.cpp
)

set_target_properties(melon_bridge PROPERTIES
    CXX_STANDARD 17
    CXX_STANDARD_REQUIRED ON
)

target_include_directories(melon_bridge
    PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}/include"
)

target_link_libraries(melon_bridge
    PUBLIC linker
)

install(
    TARGETS melon_bridge linker
    ARCHIVE DESTINATION lib
)

install(
    DIRECTORY include/
    DESTINATION include
)
