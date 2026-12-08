#include "kinewright_cohere_v2_c.h"
#include "cohere_v2.h"
#include "ggml-backend.h"
#include "ggml.h"

#include <algorithm>
#include <cctype>
#include <cstdarg>
#include <cstdio>
#include <cstring>
#include <limits>
#include <mutex>
#include <new>
#include <string>

#if defined(_WIN32)
#  define WIN32_LEAN_AND_MEAN
#  include <windows.h>
#endif

namespace {

thread_local std::string g_last_error;

void clear_error() {
    g_last_error.clear();
}

void set_error(const char* message) {
    g_last_error = message ? message : "";
}

void append_error_line(const char* text) {
    if (!text || !*text) {
        return;
    }
    std::string cleaned(text);
    while (!cleaned.empty() && (cleaned.back() == '\n' || cleaned.back() == '\r')) {
        cleaned.pop_back();
    }
    if (cleaned.empty()) {
        return;
    }
    if (!g_last_error.empty()) {
        g_last_error.append("; ");
    }
    if (g_last_error.size() + cleaned.size() > 1024) {
        g_last_error.append(cleaned, 0, 1024 - std::min<size_t>(g_last_error.size(), 1024));
    } else {
        g_last_error.append(cleaned);
    }
}

void kinewright_ggml_log_callback(enum ggml_log_level level, const char* text, void* /*user_data*/) {
    if (level == GGML_LOG_LEVEL_ERROR) {
        append_error_line(text);
    }
}

void install_quiet_logging() {
    static std::once_flag once;
    std::call_once(once, []() {
        ggml_log_set(kinewright_ggml_log_callback, nullptr);
    });
}

#if defined(GGML_USE_VULKAN)
bool vulkan_runtime_available() {
#  if defined(_WIN32)
    static const bool present = []() {
        HMODULE module = LoadLibraryW(L"vulkan-1.dll");
        if (!module) {
            return false;
        }
        FARPROC proc = GetProcAddress(module, "vkEnumerateInstanceVersion");
        FreeLibrary(module);
        return proc != nullptr;
    }();
    return present;
#  else
    return true;
#  endif
}
#endif

constexpr uint64_t kMinVramFor2bBytes = 4ULL * 1024ULL * 1024ULL * 1024ULL;

struct SelectedGpu {
    ggml_backend_dev_t dev = nullptr;
    bool available = false;
    bool is_discrete = false;
    uint64_t memory_free_bytes = 0;
    uint64_t memory_total_bytes = 0;
    std::string name;
};

bool is_better_gpu(bool cand_discrete, uint64_t cand_total, bool cur_discrete, uint64_t cur_total) {
    const bool cand_qualifies = cand_total >= kMinVramFor2bBytes;
    const bool cur_qualifies = cur_total >= kMinVramFor2bBytes;
    if (cand_qualifies != cur_qualifies) {
        return cand_qualifies;
    }
    if (cand_discrete != cur_discrete) {
        return cand_discrete;
    }
    return cand_total > cur_total;
}

SelectedGpu select_best_hardware_gpu() {
    SelectedGpu best{};
#if defined(GGML_USE_VULKAN)
    if (!vulkan_runtime_available()) {
        return best;
    }
    try {
        const size_t count = ggml_backend_dev_count();
        for (size_t i = 0; i < count; ++i) {
            ggml_backend_dev_t dev = ggml_backend_dev_get(i);
            if (!dev) {
                continue;
            }
            ggml_backend_dev_props props{};
            ggml_backend_dev_get_props(dev, &props);
            if (props.type != GGML_BACKEND_DEVICE_TYPE_GPU &&
                props.type != GGML_BACKEND_DEVICE_TYPE_IGPU) {
                continue;
            }
            const bool discrete = (props.type == GGML_BACKEND_DEVICE_TYPE_GPU);
            const uint64_t total = static_cast<uint64_t>(props.memory_total);
            if (!best.available ||
                is_better_gpu(discrete, total, best.is_discrete, best.memory_total_bytes)) {
                best.dev = dev;
                best.available = true;
                best.is_discrete = discrete;
                best.memory_free_bytes = static_cast<uint64_t>(props.memory_free);
                best.memory_total_bytes = total;
                const char* label = props.description ? props.description : props.name;
                best.name = label ? label : "";
            }
        }
    } catch (...) {
        best = SelectedGpu{};
    }
#endif
    return best;
}

bool is_oom_message(const std::string& text) {
    if (text.empty()) {
        return false;
    }
    std::string lower;
    lower.reserve(text.size());
    for (unsigned char ch : text) {
        lower.push_back(static_cast<char>(std::tolower(ch)));
    }
    return lower.find("out of memory") != std::string::npos ||
           lower.find("outofdevicememory") != std::string::npos ||
           lower.find("outofhostmemory") != std::string::npos ||
           lower.find("graph alloc failed") != std::string::npos ||
           lower.find("failed to allocate") != std::string::npos ||
           lower.find("allocation failed") != std::string::npos ||
           lower.find("alloc failed") != std::string::npos;
}

}  // namespace

extern "C" void kinewright_cohere_v2_capture_log(const char* fmt, ...) {
    char buffer[512];
    va_list args;
    va_start(args, fmt);
    std::vsnprintf(buffer, sizeof(buffer), fmt, args);
    va_end(args);
    append_error_line(buffer);
}

struct kinewright_cohere_v2_recognizer {
    cohere_v2_context* ctx = nullptr;
    bool using_gpu = false;
};

struct kinewright_cohere_v2_result {
    cohere_v2_result* raw = nullptr;
};

extern "C" {

const char* kinewright_cohere_v2_version(void) {
    return "cohere-v2-ggml 0.8.57";
}

const char* kinewright_cohere_v2_last_error(void) {
    return g_last_error.c_str();
}

size_t kinewright_cohere_v2_config_default(kinewright_cohere_v2_config* out, size_t capacity) {
    const size_t expected = sizeof(kinewright_cohere_v2_config);
    if (out != nullptr && capacity == expected) {
        std::memset(out, 0, expected);
        out->size = expected;
        out->threads = 4;
        out->verbosity = 0;
        out->use_gpu = true;
        out->word_timestamps = true;
        out->beam_size = 1;
    }
    return expected;
}

size_t kinewright_cohere_v2_probe_gpu(kinewright_cohere_v2_gpu_info* out, size_t capacity) {
    const size_t expected = sizeof(kinewright_cohere_v2_gpu_info);
    if (out == nullptr || capacity != expected) {
        return expected;
    }
    install_quiet_logging();
    clear_error();
    std::memset(out, 0, expected);
    out->size = expected;
#if defined(GGML_USE_VULKAN)
    out->compiled_with_vulkan = true;
    const SelectedGpu best = select_best_hardware_gpu();
    if (best.available) {
        out->available = true;
        out->is_discrete = best.is_discrete;
        out->memory_free_bytes = best.memory_free_bytes;
        out->memory_total_bytes = best.memory_total_bytes;
        if (!best.name.empty()) {
            std::snprintf(out->name, sizeof(out->name), "%s", best.name.c_str());
        }
    }
#else
    out->compiled_with_vulkan = false;
#endif
    return expected;
}

kinewright_cohere_v2_status kinewright_cohere_v2_create(
    const char* model_path,
    const kinewright_cohere_v2_config* config,
    kinewright_cohere_v2_recognizer** out) {
    install_quiet_logging();
    clear_error();
    if (!model_path || !*model_path || !config || !out) {
        set_error("invalid argument");
        return KW_COHERE_V2_INVALID_ARGUMENT;
    }
    *out = nullptr;
    if (config->size != sizeof(kinewright_cohere_v2_config)) {
        set_error("config ABI size mismatch");
        return KW_COHERE_V2_INVALID_ARGUMENT;
    }
    if (config->threads <= 0 || config->threads > 64 || config->beam_size <= 0) {
        set_error("invalid thread count or beam size");
        return KW_COHERE_V2_INVALID_ARGUMENT;
    }

    cohere_v2_context_params params = cohere_v2_context_default_params();
    params.n_threads = config->threads;
    params.verbosity = config->verbosity;
    params.word_timestamps = config->word_timestamps;
    params.timestamp_mode = COHERE_V2_TIMESTAMPS_BOUNDARY;
    params.beam_size = config->beam_size;
    ggml_backend_dev_t selected_dev = nullptr;
#if defined(GGML_USE_VULKAN)
    if (config->use_gpu && vulkan_runtime_available()) {
        const SelectedGpu best = select_best_hardware_gpu();
        if (best.available && best.dev != nullptr) {
            selected_dev = best.dev;
            params.use_gpu = true;
        } else {
            params.use_gpu = false;
        }
    } else {
        params.use_gpu = false;
    }
#else
    params.use_gpu = false;
#endif

    try {
        cohere_v2_context* ctx = cohere_v2_init_from_file_on_dev(model_path, params, selected_dev);
        if (!ctx) {
            if (g_last_error.empty()) {
                set_error("failed to load Cohere Transcribe 2 GGUF model");
            }
            return is_oom_message(g_last_error) ? KW_COHERE_V2_OUT_OF_MEMORY : KW_COHERE_V2_RUNTIME;
        }
        auto* holder = new (std::nothrow) kinewright_cohere_v2_recognizer();
        if (!holder) {
            cohere_v2_free(ctx);
            set_error("out of memory");
            return KW_COHERE_V2_OUT_OF_MEMORY;
        }
        holder->ctx = ctx;
        holder->using_gpu = cohere_v2_is_gpu(ctx);
        *out = holder;
        return KW_COHERE_V2_OK;
    } catch (const std::bad_alloc&) {
        set_error("out of memory");
        return KW_COHERE_V2_OUT_OF_MEMORY;
    } catch (const std::exception& e) {
        set_error(e.what());
        return is_oom_message(g_last_error) ? KW_COHERE_V2_OUT_OF_MEMORY : KW_COHERE_V2_RUNTIME;
    } catch (...) {
        set_error("unknown native exception during model creation");
        return KW_COHERE_V2_RUNTIME;
    }
}

void kinewright_cohere_v2_destroy(kinewright_cohere_v2_recognizer* recognizer) {
    if (!recognizer) {
        return;
    }
    if (recognizer->ctx) {
        cohere_v2_free(recognizer->ctx);
        recognizer->ctx = nullptr;
    }
    delete recognizer;
}

bool kinewright_cohere_v2_is_using_gpu(const kinewright_cohere_v2_recognizer* recognizer) {
    return recognizer && recognizer->using_gpu;
}

kinewright_cohere_v2_status kinewright_cohere_v2_recognize_f32(
    kinewright_cohere_v2_recognizer* recognizer,
    const float* samples,
    size_t sample_count,
    const char* language,
    bool verbatim,
    kinewright_cohere_v2_result** out) {
    clear_error();
    if (!recognizer || !recognizer->ctx || !samples || sample_count == 0 || !out) {
        set_error("invalid argument");
        return KW_COHERE_V2_INVALID_ARGUMENT;
    }
    *out = nullptr;
    if (sample_count > static_cast<size_t>(std::numeric_limits<int>::max())) {
        set_error("sample buffer exceeds native limit");
        return KW_COHERE_V2_INVALID_ARGUMENT;
    }
    const char* lang_arg = (language && *language && std::strcmp(language, "auto") != 0)
        ? language
        : "auto";
    if (std::strcmp(lang_arg, "auto") != 0 && !cohere_v2_is_supported_language(recognizer->ctx, lang_arg)) {
        set_error("language is not supported by this model");
        return KW_COHERE_V2_UNSUPPORTED_LANGUAGE;
    }
    const char* mode = verbatim ? "verbatim" : "clean";
    try {
        cohere_v2_result* raw = cohere_v2_transcribe_ex(
            recognizer->ctx,
            samples,
            static_cast<int>(sample_count),
            lang_arg,
            mode);
        if (!raw) {
            if (g_last_error.empty()) {
                set_error("Cohere Transcribe 2 inference failed");
            }
            return is_oom_message(g_last_error) ? KW_COHERE_V2_OUT_OF_MEMORY : KW_COHERE_V2_RUNTIME;
        }
        auto* holder = new (std::nothrow) kinewright_cohere_v2_result();
        if (!holder) {
            cohere_v2_result_free(raw);
            set_error("out of memory");
            return KW_COHERE_V2_OUT_OF_MEMORY;
        }
        holder->raw = raw;
        *out = holder;
        return KW_COHERE_V2_OK;
    } catch (const std::bad_alloc&) {
        set_error("out of memory");
        return KW_COHERE_V2_OUT_OF_MEMORY;
    } catch (const std::exception& e) {
        set_error(e.what());
        return is_oom_message(g_last_error) ? KW_COHERE_V2_OUT_OF_MEMORY : KW_COHERE_V2_RUNTIME;
    } catch (...) {
        set_error("unknown native exception during inference");
        return KW_COHERE_V2_RUNTIME;
    }
}

const char* kinewright_cohere_v2_result_text(const kinewright_cohere_v2_result* result) {
    return (result && result->raw && result->raw->text) ? result->raw->text : "";
}

const char* kinewright_cohere_v2_result_align_error(const kinewright_cohere_v2_result* result) {
    return (result && result->raw) ? result->raw->align_error : nullptr;
}

size_t kinewright_cohere_v2_result_word_count(const kinewright_cohere_v2_result* result) {
    if (!result || !result->raw || result->raw->n_words <= 0) {
        return 0;
    }
    return static_cast<size_t>(result->raw->n_words);
}

const char* kinewright_cohere_v2_result_word_text(
    const kinewright_cohere_v2_result* result,
    size_t index) {
    if (!result || !result->raw || !result->raw->words ||
        index >= static_cast<size_t>(result->raw->n_words)) {
        return nullptr;
    }
    return result->raw->words[index].text;
}

float kinewright_cohere_v2_result_word_start_s(
    const kinewright_cohere_v2_result* result,
    size_t index) {
    if (!result || !result->raw || !result->raw->words ||
        index >= static_cast<size_t>(result->raw->n_words)) {
        return 0.0f;
    }
    return result->raw->words[index].t0;
}

float kinewright_cohere_v2_result_word_end_s(
    const kinewright_cohere_v2_result* result,
    size_t index) {
    if (!result || !result->raw || !result->raw->words ||
        index >= static_cast<size_t>(result->raw->n_words)) {
        return 0.0f;
    }
    return result->raw->words[index].t1;
}

void kinewright_cohere_v2_result_destroy(kinewright_cohere_v2_result* result) {
    if (!result) {
        return;
    }
    if (result->raw) {
        cohere_v2_result_free(result->raw);
        result->raw = nullptr;
    }
    delete result;
}

}  // extern "C"
