#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#if defined(_WIN32)
#  if defined(KINEWRIGHT_COHERE_V2_BUILDING)
#    define KW_COHERE_V2_API __declspec(dllexport)
#  else
#    define KW_COHERE_V2_API __declspec(dllimport)
#  endif
#else
#  define KW_COHERE_V2_API __attribute__((visibility("default")))
#endif

#ifdef __cplusplus
extern "C" {
#endif

typedef enum kinewright_cohere_v2_status {
    KW_COHERE_V2_OK = 0,
    KW_COHERE_V2_INVALID_ARGUMENT = 1,
    KW_COHERE_V2_OUT_OF_MEMORY = 2,
    KW_COHERE_V2_RUNTIME = 3,
    KW_COHERE_V2_UNSUPPORTED_LANGUAGE = 4,
    KW_COHERE_V2_ALIGNMENT_FAILED = 5,
} kinewright_cohere_v2_status;

typedef struct kinewright_cohere_v2_config {
    size_t size;
    int32_t threads;
    int32_t verbosity;
    bool use_gpu;
    bool word_timestamps;
    int32_t beam_size;
} kinewright_cohere_v2_config;

typedef struct kinewright_cohere_v2_gpu_info {
    size_t size;
    bool compiled_with_vulkan;
    bool available;
    bool is_discrete;
    uint64_t memory_free_bytes;
    uint64_t memory_total_bytes;
    char name[128];
} kinewright_cohere_v2_gpu_info;

typedef struct kinewright_cohere_v2_recognizer kinewright_cohere_v2_recognizer;
typedef struct kinewright_cohere_v2_result kinewright_cohere_v2_result;

KW_COHERE_V2_API const char* kinewright_cohere_v2_version(void);
KW_COHERE_V2_API const char* kinewright_cohere_v2_last_error(void);

/* Returns sizeof(config); writes defaults only when capacity matches exactly. */
KW_COHERE_V2_API size_t kinewright_cohere_v2_config_default(
    kinewright_cohere_v2_config* out,
    size_t capacity);

/* Returns sizeof(info); writes probe results only when capacity matches exactly. */
KW_COHERE_V2_API size_t kinewright_cohere_v2_probe_gpu(
    kinewright_cohere_v2_gpu_info* out,
    size_t capacity);

KW_COHERE_V2_API kinewright_cohere_v2_status kinewright_cohere_v2_create(
    const char* model_path,
    const kinewright_cohere_v2_config* config,
    kinewright_cohere_v2_recognizer** out);

KW_COHERE_V2_API void kinewright_cohere_v2_destroy(
    kinewright_cohere_v2_recognizer* recognizer);

KW_COHERE_V2_API bool kinewright_cohere_v2_is_using_gpu(
    const kinewright_cohere_v2_recognizer* recognizer);

KW_COHERE_V2_API kinewright_cohere_v2_status kinewright_cohere_v2_recognize_f32(
    kinewright_cohere_v2_recognizer* recognizer,
    const float* samples,
    size_t sample_count,
    const char* language,
    bool verbatim,
    kinewright_cohere_v2_result** out);

KW_COHERE_V2_API const char* kinewright_cohere_v2_result_text(
    const kinewright_cohere_v2_result* result);
KW_COHERE_V2_API const char* kinewright_cohere_v2_result_align_error(
    const kinewright_cohere_v2_result* result);
KW_COHERE_V2_API size_t kinewright_cohere_v2_result_word_count(
    const kinewright_cohere_v2_result* result);
KW_COHERE_V2_API const char* kinewright_cohere_v2_result_word_text(
    const kinewright_cohere_v2_result* result,
    size_t index);
KW_COHERE_V2_API float kinewright_cohere_v2_result_word_start_s(
    const kinewright_cohere_v2_result* result,
    size_t index);
KW_COHERE_V2_API float kinewright_cohere_v2_result_word_end_s(
    const kinewright_cohere_v2_result* result,
    size_t index);
KW_COHERE_V2_API void kinewright_cohere_v2_result_destroy(
    kinewright_cohere_v2_result* result);

#ifdef __cplusplus
}
#endif
