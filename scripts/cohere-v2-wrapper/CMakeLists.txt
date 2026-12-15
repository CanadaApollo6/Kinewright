cmake_minimum_required(VERSION 3.19)
project(kinewright_cohere_v2_c LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
set(CMAKE_C_VISIBILITY_PRESET hidden)
set(CMAKE_CXX_VISIBILITY_PRESET hidden)
set(CMAKE_VISIBILITY_INLINES_HIDDEN ON)

if (MSVC)
    set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreadedDLL" CACHE STRING "" FORCE)
endif()

if (NOT DEFINED CRISPASR_SRC_DIR OR NOT EXISTS "${CRISPASR_SRC_DIR}/src/cohere_v2.cpp")
    message(FATAL_ERROR "CRISPASR_SRC_DIR must point to the pinned CrispASR checkout")
endif()
if (NOT DEFINED GGML_SRC_DIR OR NOT EXISTS "${GGML_SRC_DIR}/CMakeLists.txt")
    message(FATAL_ERROR "GGML_SRC_DIR must point to the pinned ggml checkout")
endif()

# Static ggml inside our isolated shared library so symbols never collide with NeMo's ggml.
# Keep GGML_STATIC OFF: ggml enables `-static` and `.a`-first lookup under GGML_STATIC,
# which resolves OpenMP to non-PIC `libgomp.a` on GCC/Ubuntu and breaks linking the `.so`.
set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
set(GGML_STATIC OFF CACHE BOOL "" FORCE)
set(GGML_BACKEND_DL OFF CACHE BOOL "" FORCE)
set(GGML_NATIVE OFF CACHE BOOL "" FORCE)
set(GGML_CPU_ALL_VARIANTS OFF CACHE BOOL "" FORCE)
set(GGML_AVX ON CACHE BOOL "" FORCE)
set(GGML_AVX2 ON CACHE BOOL "" FORCE)
set(GGML_FMA ON CACHE BOOL "" FORCE)
set(GGML_F16C ON CACHE BOOL "" FORCE)
set(GGML_BMI2 ON CACHE BOOL "" FORCE)
set(GGML_AVX512 OFF CACHE BOOL "" FORCE)
set(GGML_OPENMP ON CACHE BOOL "" FORCE)
set(GGML_LLAMAFILE ON CACHE BOOL "" FORCE)
set(GGML_CUDA OFF CACHE BOOL "" FORCE)
set(GGML_METAL OFF CACHE BOOL "" FORCE)
set(GGML_BLAS OFF CACHE BOOL "" FORCE)
set(GGML_RPC OFF CACHE BOOL "" FORCE)
set(GGML_BUILD_TESTS OFF CACHE BOOL "" FORCE)
set(GGML_BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
set(BUILD_TESTING OFF CACHE BOOL "" FORCE)

add_subdirectory("${GGML_SRC_DIR}" ggml EXCLUDE_FROM_ALL)

find_package(Threads REQUIRED)

add_library(cohere_v2_c SHARED
    "${CMAKE_CURRENT_SOURCE_DIR}/kinewright_cohere_v2_c.cpp"
    "${CRISPASR_SRC_DIR}/src/cohere_v2.cpp"
    "${CRISPASR_SRC_DIR}/src/align.cpp"
    "${CRISPASR_SRC_DIR}/src/core/mel.cpp"
    "${CRISPASR_SRC_DIR}/src/core/gguf_loader.cpp"
)

target_compile_definitions(cohere_v2_c PRIVATE KINEWRIGHT_COHERE_V2_BUILDING)
if (WIN32)
    target_compile_definitions(cohere_v2_c PRIVATE _CRT_SECURE_NO_WARNINGS _USE_MATH_DEFINES NOMINMAX)
endif()
if (GGML_VULKAN)
    target_compile_definitions(cohere_v2_c PRIVATE GGML_USE_VULKAN)
endif()

target_include_directories(cohere_v2_c PRIVATE
    "${CMAKE_CURRENT_SOURCE_DIR}"
    "${CRISPASR_SRC_DIR}/src"
    "${CRISPASR_SRC_DIR}/include"
    "${GGML_SRC_DIR}/include"
    "${GGML_SRC_DIR}/src"
)

target_link_libraries(cohere_v2_c PRIVATE ggml ggml-base ggml-cpu Threads::Threads)
if (GGML_VULKAN)
    target_link_libraries(cohere_v2_c PRIVATE ggml-vulkan)
endif()

if (NOT MSVC)
    target_compile_options(cohere_v2_c PRIVATE -O3)
    target_link_options(cohere_v2_c PRIVATE
        "-Wl,-Bsymbolic"
        "-Wl,--exclude-libs,ALL"
        "-Wl,--version-script=${CMAKE_CURRENT_SOURCE_DIR}/exports.map"
    )
else()
    target_compile_options(cohere_v2_c PRIVATE /O2 /EHsc)
    if (GGML_VULKAN)
        target_link_libraries(cohere_v2_c PRIVATE delayimp)
        target_link_options(cohere_v2_c PRIVATE "/DELAYLOAD:vulkan-1.dll")
    endif()
endif()

install(TARGETS cohere_v2_c
    RUNTIME DESTINATION bin
    LIBRARY DESTINATION lib
    ARCHIVE DESTINATION lib
)
install(FILES "${CMAKE_CURRENT_SOURCE_DIR}/kinewright_cohere_v2_c.h"
    DESTINATION include/kinewright_cohere_v2
)
