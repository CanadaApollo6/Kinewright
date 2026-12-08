//! Hand-written subset of `kinewright_cohere_v2/kinewright_cohere_v2_c.h`.
use std::{
    ffi::{CStr, CString, c_char},
    mem::{MaybeUninit, size_of},
    path::Path,
    ptr::{self, NonNull},
};

use super::{Error, GpuInfo, NativeError, Status};

#[repr(C)]
struct Config {
    size: usize,
    threads: i32,
    verbosity: i32,
    use_gpu: bool,
    word_timestamps: bool,
    beam_size: i32,
}

#[repr(C)]
struct RawGpuInfo {
    size: usize,
    compiled_with_vulkan: bool,
    available: bool,
    is_discrete: bool,
    memory_free_bytes: u64,
    memory_total_bytes: u64,
    name: [c_char; 128],
}

#[repr(C)]
struct Handle {
    _opaque: [u8; 0],
}

#[repr(C)]
struct ResultHandle {
    _opaque: [u8; 0],
}

// SAFETY: declarations match `scripts/cohere-v2-wrapper/kinewright_cohere_v2_c.h`.
unsafe extern "C" {
    fn kinewright_cohere_v2_version() -> *const c_char;
    fn kinewright_cohere_v2_last_error() -> *const c_char;
    fn kinewright_cohere_v2_config_default(out: *mut Config, capacity: usize) -> usize;
    fn kinewright_cohere_v2_probe_gpu(out: *mut RawGpuInfo, capacity: usize) -> usize;
    fn kinewright_cohere_v2_create(
        model_path: *const c_char,
        config: *const Config,
        out: *mut *mut Handle,
    ) -> i32;
    fn kinewright_cohere_v2_destroy(recognizer: *mut Handle);
    fn kinewright_cohere_v2_is_using_gpu(recognizer: *const Handle) -> bool;
    fn kinewright_cohere_v2_recognize_f32(
        recognizer: *mut Handle,
        samples: *const f32,
        sample_count: usize,
        language: *const c_char,
        verbatim: bool,
        out: *mut *mut ResultHandle,
    ) -> i32;
    fn kinewright_cohere_v2_result_text(result: *const ResultHandle) -> *const c_char;
    fn kinewright_cohere_v2_result_align_error(result: *const ResultHandle) -> *const c_char;
    fn kinewright_cohere_v2_result_word_count(result: *const ResultHandle) -> usize;
    fn kinewright_cohere_v2_result_word_text(
        result: *const ResultHandle,
        index: usize,
    ) -> *const c_char;
    fn kinewright_cohere_v2_result_word_start_s(result: *const ResultHandle, index: usize) -> f32;
    fn kinewright_cohere_v2_result_word_end_s(result: *const ResultHandle, index: usize) -> f32;
    fn kinewright_cohere_v2_result_destroy(result: *mut ResultHandle);
}

fn default_config() -> Result<Config, Error> {
    let mut value = MaybeUninit::<Config>::uninit();
    // SAFETY: writes only when capacity equals native sizeof(kinewright_cohere_v2_config).
    let native =
        unsafe { kinewright_cohere_v2_config_default(value.as_mut_ptr(), size_of::<Config>()) };
    if native != size_of::<Config>() {
        return Err(Error::AbiMismatch {
            structure: "Config",
            rust: size_of::<Config>(),
            native,
        });
    }
    // SAFETY: matching capacity initialized every field of Config.
    Ok(unsafe { value.assume_init() })
}

pub(super) fn probe_gpu() -> Result<GpuInfo, Error> {
    let mut value = MaybeUninit::<RawGpuInfo>::uninit();
    // SAFETY: writes only when capacity equals native sizeof(kinewright_cohere_v2_gpu_info).
    let native =
        unsafe { kinewright_cohere_v2_probe_gpu(value.as_mut_ptr(), size_of::<RawGpuInfo>()) };
    if native != size_of::<RawGpuInfo>() {
        return Err(Error::AbiMismatch {
            structure: "GpuInfo",
            rust: size_of::<RawGpuInfo>(),
            native,
        });
    }
    // SAFETY: matching capacity initialized every field of RawGpuInfo, including NUL-terminated name.
    let raw = unsafe { value.assume_init() };
    let name = if raw.name[0] == 0 {
        String::new()
    } else {
        // SAFETY: `raw.name` is a 128-byte zero-initialized NUL-terminated buffer.
        unsafe { CStr::from_ptr(raw.name.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    };
    Ok(GpuInfo {
        compiled_with_vulkan: raw.compiled_with_vulkan,
        available: raw.available,
        is_discrete: raw.is_discrete,
        memory_free_bytes: raw.memory_free_bytes,
        memory_total_bytes: raw.memory_total_bytes,
        name,
    })
}

#[cfg(test)]
pub(super) fn check_abi() -> Result<(), Error> {
    let _ = default_config()?;
    let _ = probe_gpu()?;
    Ok(())
}

pub(super) fn runtime_version() -> String {
    // SAFETY: library returns a static NUL-terminated version string.
    unsafe { CStr::from_ptr(kinewright_cohere_v2_version()) }
        .to_string_lossy()
        .into_owned()
}

fn status_result(code: i32) -> Result<(), NativeError> {
    let status = match code {
        0 => return Ok(()),
        1 => Status::InvalidArgument,
        2 => Status::OutOfMemory,
        3 => Status::Runtime,
        4 => Status::UnsupportedLanguage,
        5 => Status::AlignmentFailed,
        other => Status::Unknown(other),
    };
    // SAFETY: last_error is thread-local and valid until the next C call on this thread.
    let message = unsafe { CStr::from_ptr(kinewright_cohere_v2_last_error()) }
        .to_string_lossy()
        .into_owned();
    Err(NativeError { status, message })
}

pub(super) struct RawWord {
    pub text: String,
    pub start_s: f32,
    pub end_s: f32,
}

pub(super) struct RawResult {
    pub text: String,
    pub align_error: Option<String>,
    pub words: Vec<RawWord>,
}

struct ResultOwner(NonNull<ResultHandle>);
impl Drop for ResultOwner {
    fn drop(&mut self) {
        // SAFETY: successful C call transferred one result; only this owner destroys it.
        unsafe { kinewright_cohere_v2_result_destroy(self.0.as_ptr()) };
    }
}

pub(super) struct Recognizer(NonNull<Handle>);
impl Recognizer {
    pub(super) fn load(path: &Path, threads: u8, use_gpu: bool) -> Result<Self, Error> {
        let path = CString::new(path.to_str().ok_or(Error::InvalidPath)?)
            .map_err(|_| Error::InvalidPath)?;
        let mut config = default_config()?;
        config.threads = i32::from(threads);
        config.verbosity = 0;
        config.use_gpu = use_gpu;
        config.word_timestamps = true;
        config.beam_size = 1;
        let mut out = ptr::null_mut();
        // SAFETY: path and config stay live through create; out is writable.
        let status =
            unsafe { kinewright_cohere_v2_create(path.as_ptr(), &raw const config, &raw mut out) };
        if let Err(error) = status_result(status) {
            return Err(if error.status == Status::Runtime {
                Error::InvalidModel(error)
            } else {
                Error::Native(error)
            });
        }
        NonNull::new(out).map(Self).ok_or_else(|| {
            Error::Native(NativeError {
                status: Status::Runtime,
                message: "create succeeded without a recognizer".into(),
            })
        })
    }

    pub(super) fn is_using_gpu(&self) -> bool {
        // SAFETY: handle is live for `&self`.
        unsafe { kinewright_cohere_v2_is_using_gpu(self.0.as_ptr()) }
    }

    pub(super) fn recognize(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
        verbatim: bool,
    ) -> Result<RawResult, Error> {
        let lang_cstring = match language {
            Some(code) if !code.trim().is_empty() => {
                Some(CString::new(code.trim()).map_err(|_| {
                    Error::Native(NativeError {
                        status: Status::InvalidArgument,
                        message: "language code contains NUL".into(),
                    })
                })?)
            }
            _ => None,
        };
        let lang_ptr = lang_cstring.as_ref().map_or(ptr::null(), |s| s.as_ptr());
        let mut out = ptr::null_mut();
        // SAFETY: recognizer, samples slice, and optional language stay live during synchronous inference.
        let status = unsafe {
            kinewright_cohere_v2_recognize_f32(
                self.0.as_ptr(),
                samples.as_ptr(),
                samples.len(),
                lang_ptr,
                verbatim,
                &raw mut out,
            )
        };
        status_result(status).map_err(Error::Native)?;
        let result = NonNull::new(out).map(ResultOwner).ok_or_else(|| {
            Error::Native(NativeError {
                status: Status::Runtime,
                message: "recognition succeeded without a result".into(),
            })
        })?;
        read_result(&result)
    }
}

impl Drop for Recognizer {
    fn drop(&mut self) {
        // SAFETY: this owner holds the successful create handle and destroys it once.
        unsafe { kinewright_cohere_v2_destroy(self.0.as_ptr()) };
    }
}

fn read_result(result: &ResultOwner) -> Result<RawResult, Error> {
    let pointer = result.0.as_ptr();
    // SAFETY: accessors borrow `result`, which lives through all copies below.
    let (text_ptr, align_err_ptr, count) = unsafe {
        (
            kinewright_cohere_v2_result_text(pointer),
            kinewright_cohere_v2_result_align_error(pointer),
            kinewright_cohere_v2_result_word_count(pointer),
        )
    };
    let text = if text_ptr.is_null() {
        String::new()
    } else {
        // SAFETY: non-null NUL-terminated string owned by `result`.
        unsafe { CStr::from_ptr(text_ptr) }
            .to_string_lossy()
            .into_owned()
    };
    let align_error = if align_err_ptr.is_null() {
        None
    } else {
        // SAFETY: non-null NUL-terminated string owned by `result`.
        let s = unsafe { CStr::from_ptr(align_err_ptr) }
            .to_string_lossy()
            .into_owned();
        (!s.is_empty()).then_some(s)
    };
    let mut words = Vec::with_capacity(count);
    for index in 0..count {
        // SAFETY: `index < count`, strings owned by `result`.
        let (word_ptr, start_s, end_s) = unsafe {
            (
                kinewright_cohere_v2_result_word_text(pointer, index),
                kinewright_cohere_v2_result_word_start_s(pointer, index),
                kinewright_cohere_v2_result_word_end_s(pointer, index),
            )
        };
        if word_ptr.is_null() {
            return Err(Error::Native(NativeError {
                status: Status::Runtime,
                message: "missing native word text".into(),
            }));
        }
        // SAFETY: non-null NUL-terminated string owned by `result`.
        let word_text = unsafe { CStr::from_ptr(word_ptr) }
            .to_string_lossy()
            .into_owned();
        words.push(RawWord {
            text: word_text,
            start_s,
            end_s,
        });
    }
    Ok(RawResult {
        text,
        align_error,
        words,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cohere_v2_all_status_codes_map_to_typed_errors() {
        assert_eq!(status_result(0), Ok(()));
        for (code, expected) in [
            (1, Status::InvalidArgument),
            (2, Status::OutOfMemory),
            (3, Status::Runtime),
            (4, Status::UnsupportedLanguage),
            (5, Status::AlignmentFailed),
            (9, Status::Unknown(9)),
        ] {
            assert_eq!(status_result(code).unwrap_err().status, expected);
        }
    }

    #[test]
    fn cohere_v2_sized_default_refuses_to_write_a_mismatched_buffer() {
        let mut value = Config {
            size: 99,
            threads: 77,
            verbosity: 5,
            use_gpu: false,
            word_timestamps: false,
            beam_size: 9,
        };
        // SAFETY: sized constructor must not write when capacity differs from sizeof(Config).
        let native =
            unsafe { kinewright_cohere_v2_config_default(&raw mut value, size_of::<Config>() - 1) };
        assert_eq!(native, size_of::<Config>());
        assert_eq!(
            (
                value.size,
                value.threads,
                value.verbosity,
                value.use_gpu,
                value.word_timestamps,
                value.beam_size
            ),
            (99, 77, 5, false, false, 9)
        );
    }
}
