//! Isolated Cohere Transcribe 2 (ggml Vulkan + AVX2 CPU) ownership boundary.
//! Callers must verify weights before using this low-level loader;
//! `recognizer/model.rs` owns verification.
use std::{fmt, fs, path::Path, sync::OnceLock};

#[allow(
    unsafe_code,
    reason = "the hand-written Cohere-v2 C ABI is confined to this module"
)]
mod ffi;

/// Identifies the pinned CrispASR/ggml sources, patches, compiler and build settings.
pub const BUILD_KEY: &str = env!("KINEWRIGHT_COHERE_V2_BUILD_KEY");

/// Default CPU thread cap when running on CPU (or CPU fallback).
pub(crate) const CPU_THREADS: u8 = 4;

/// Minimum total hardware VRAM (4 GiB) to default to the 2.15B model over Nano.
pub const MIN_VRAM_FOR_2B_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Status codes of the C ABI, including any unexpected value from a changed ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    InvalidArgument,
    OutOfMemory,
    Runtime,
    UnsupportedLanguage,
    AlignmentFailed,
    Unknown(i32),
}

/// A failed C call. The thread-local error is copied before another C call.
#[derive(Debug, PartialEq, Eq)]
pub struct NativeError {
    pub status: Status,
    pub message: String,
}

/// Failures before or during Cohere Transcribe 2 creation or inference.
#[derive(Debug)]
pub enum Error {
    UnsupportedCpu,
    MissingModel,
    EmptyModel,
    ModelIo(std::io::Error),
    InvalidPath,
    InvalidModel(NativeError),
    Native(NativeError),
    AbiMismatch {
        structure: &'static str,
        rust: usize,
        native: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedCpu => {
                f.write_str("Cohere Transcribe 2 requires AVX2, FMA, F16C, BMI2 and SSE4.2")
            }
            Self::MissingModel => f.write_str("Cohere Transcribe 2 model file is missing"),
            Self::EmptyModel => f.write_str("Cohere Transcribe 2 model file is empty"),
            Self::ModelIo(error) => write!(f, "could not read Cohere Transcribe 2 model: {error}"),
            Self::InvalidPath => {
                f.write_str("Cohere Transcribe 2 model path must be UTF-8 without NUL")
            }
            Self::InvalidModel(error) => {
                write!(f, "invalid Cohere Transcribe 2 model: {}", error.message)
            }
            Self::Native(error) => {
                write!(
                    f,
                    "Cohere Transcribe 2 {:?}: {}",
                    error.status, error.message
                )
            }
            Self::AbiMismatch {
                structure,
                rust,
                native,
            } => write!(
                f,
                "Cohere Transcribe 2 ABI mismatch for {structure}: Rust {rust}, library {native}"
            ),
        }
    }
}
impl std::error::Error for Error {}

/// Result of probing hardware Vulkan GPU acceleration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInfo {
    pub compiled_with_vulkan: bool,
    pub available: bool,
    pub is_discrete: bool,
    pub memory_free_bytes: u64,
    pub memory_total_bytes: u64,
    pub name: String,
}

/// Probe hardware Vulkan GPU availability once for the process.
#[must_use]
pub fn gpu_info() -> &'static GpuInfo {
    static INFO: OnceLock<GpuInfo> = OnceLock::new();
    INFO.get_or_init(|| {
        let unavailable = || GpuInfo {
            compiled_with_vulkan: false,
            available: false,
            is_discrete: false,
            memory_free_bytes: 0,
            memory_total_bytes: 0,
            name: String::new(),
        };
        if check_cpu().is_err() {
            return unavailable();
        }
        ffi::probe_gpu().unwrap_or_else(|_| unavailable())
    })
}

/// Pure selection rule: choose the 2B model when a hardware GPU with at least
/// 4 GiB total memory is available; otherwise choose Nano.
#[must_use]
pub const fn gpu_supports_2b(info: &GpuInfo) -> bool {
    info.available && info.memory_total_bytes >= MIN_VRAM_FOR_2B_BYTES
}

/// Whether this machine's probed GPU supports defaulting to the 2B model.
#[must_use]
pub fn has_usable_gpu_for_2b() -> bool {
    gpu_supports_2b(gpu_info())
}

/// Version reported by the linked runtime.
#[must_use]
pub fn runtime_version() -> String {
    ffi::runtime_version()
}

pub(crate) struct Word {
    pub text: String,
    pub start_us: i64,
    pub end_us: i64,
}

pub(crate) struct Frame {
    pub text: String,
    pub words: Vec<Word>,
    pub audio_processed_us: i64,
}

/// One Cohere Transcribe 2 recognizer. Its native handle is released on drop.
pub struct Recognizer {
    native: ffi::Recognizer,
}

impl Recognizer {
    /// Load a verified GGUF model on GPU (with CPU fallback) or CPU only.
    ///
    /// # Errors
    /// Returns a typed CPU, ABI, file, path, or native model error.
    pub fn load(model: &Path) -> Result<Self, Error> {
        Self::load_config(model, CPU_THREADS, has_usable_gpu_for_2b())
    }

    /// Load with explicit CPU thread cap and GPU preference.
    ///
    /// # Errors
    /// Returns a typed CPU, ABI, file, path, or native model error.
    pub fn load_config(model: &Path, threads: u8, use_gpu: bool) -> Result<Self, Error> {
        check_cpu()?;
        let metadata = fs::metadata(model).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Error::MissingModel
            } else {
                Error::ModelIo(error)
            }
        })?;
        if !metadata.is_file() {
            return Err(Error::InvalidPath);
        }
        if metadata.len() == 0 {
            return Err(Error::EmptyModel);
        }
        Ok(Self {
            native: ffi::Recognizer::load(model, cpu_threads(threads), use_gpu)?,
        })
    }

    /// Whether the loaded model is executing on a Vulkan GPU rather than CPU.
    #[must_use]
    pub fn is_using_gpu(&self) -> bool {
        self.native.is_using_gpu()
    }

    pub(crate) fn recognize(
        &mut self,
        samples: &[f32],
        language: Option<&str>,
        verbatim: bool,
    ) -> Result<Frame, Error> {
        let piece_duration_us = i64::try_from(
            u64::try_from(samples.len())
                .map_err(|_| {
                    Error::Native(NativeError {
                        status: Status::InvalidArgument,
                        message: "sample count overflow".into(),
                    })
                })?
                .saturating_mul(1_000_000)
                / 16_000,
        )
        .map_err(|_| {
            Error::Native(NativeError {
                status: Status::InvalidArgument,
                message: "piece duration overflow".into(),
            })
        })?;
        let raw = self.native.recognize(samples, language, verbatim)?;
        if let Some(align_error) = raw.align_error
            && raw.words.is_empty()
            && !raw.text.trim().is_empty()
        {
            return Err(Error::Native(NativeError {
                status: Status::AlignmentFailed,
                message: align_error,
            }));
        }
        let words = sanitize_words(raw.words, piece_duration_us);
        Ok(Frame {
            text: raw.text,
            words,
            audio_processed_us: piece_duration_us,
        })
    }
}

fn cpu_threads(requested: u8) -> u8 {
    let requested = requested.max(1);
    let available = std::thread::available_parallelism()
        .map_or(usize::from(CPU_THREADS), std::num::NonZeroUsize::get);
    u8::try_from(available.min(usize::from(requested))).unwrap_or(requested)
}

fn check_cpu() -> Result<(), Error> {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2")
        && std::is_x86_feature_detected!("fma")
        && std::is_x86_feature_detected!("f16c")
        && std::is_x86_feature_detected!("bmi2")
        && std::is_x86_feature_detected!("sse4.2")
    {
        return Ok(());
    }
    Err(Error::UnsupportedCpu)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "native seconds are bounded below 2^52 microseconds before i64 cast"
)]
fn seconds_to_clamped_us(seconds: f32, limit_us: i64) -> i64 {
    // 2^52 microseconds (~142 years) is exact in f64 and well below i64::MAX.
    const MAX_EXACT_US: f64 = 4_503_599_627_370_496.0;
    if limit_us <= 0 {
        return 0;
    }
    let micros = (f64::from(seconds) * 1_000_000.0).round();
    if !micros.is_finite() || micros <= 0.0 {
        return 0;
    }
    if micros >= MAX_EXACT_US {
        return limit_us;
    }
    (micros as i64).clamp(0, limit_us)
}

/// Convert native float word intervals into valid, monotone, strictly positive
/// microsecond intervals bounded by `piece_duration_us`.
fn sanitize_words(raw: Vec<ffi::RawWord>, piece_duration_us: i64) -> Vec<Word> {
    if piece_duration_us <= 0 {
        return Vec::new();
    }
    let mut words = Vec::with_capacity(raw.len());
    let mut prev_start = 0_i64;
    let mut prev_end = 0_i64;
    let max_start = piece_duration_us - 1;
    for item in raw {
        if item.text.trim().is_empty() {
            continue;
        }
        let mut start = seconds_to_clamped_us(item.start_s, piece_duration_us)
            .min(max_start)
            .max(prev_start);
        let mut end = seconds_to_clamped_us(item.end_s, piece_duration_us).max(prev_end);
        if end <= start {
            end = start.saturating_add(10_000).min(piece_duration_us);
        }
        if end <= start {
            start = end.saturating_sub(10_000).max(prev_start).min(max_start);
            end = end.max(start + 1).min(piece_duration_us);
        }
        prev_start = start;
        prev_end = end;
        words.push(Word {
            text: item.text,
            start_us: start,
            end_us: end,
        });
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDirectory;

    #[test]
    fn cohere_v2_struct_sizes_match_library_defaults() {
        ffi::check_abi().unwrap();
        assert_eq!(runtime_version(), "cohere-v2-ggml 0.8.57");
    }

    #[test]
    fn cohere_v2_missing_model_is_typed() {
        let dir = TempDirectory::new("cohere-v2-missing");
        assert!(matches!(
            Recognizer::load_config(&dir.path("missing.gguf"), 4, false),
            Err(Error::MissingModel)
        ));
    }

    #[test]
    fn cohere_v2_empty_model_is_typed() {
        let dir = TempDirectory::new("cohere-v2-empty");
        let path = dir.path("empty.gguf");
        fs::write(&path, []).unwrap();
        assert!(matches!(
            Recognizer::load_config(&path, 4, false),
            Err(Error::EmptyModel)
        ));
    }

    #[test]
    fn cohere_v2_garbage_model_is_typed_by_real_library() {
        let dir = TempDirectory::new("cohere-v2-garbage");
        let path = dir.path("garbage.gguf");
        fs::write(&path, b"not a GGUF model").unwrap();
        let error = Recognizer::load_config(&path, 4, false)
            .err()
            .expect("garbage must fail in the native loader");
        let Error::InvalidModel(error) = error else {
            panic!("garbage must reach the native model loader, got {error}");
        };
        assert_eq!(error.status, Status::Runtime);
        assert!(!error.message.is_empty(), "expected native diagnostic");
    }

    #[test]
    fn cohere_v2_gpu_tier_selection_requires_4gib_hardware_gpu() {
        let no_gpu = GpuInfo {
            compiled_with_vulkan: true,
            available: false,
            is_discrete: false,
            memory_free_bytes: 0,
            memory_total_bytes: 0,
            name: String::new(),
        };
        assert!(!gpu_supports_2b(&no_gpu));

        let small_igpu = GpuInfo {
            compiled_with_vulkan: true,
            available: true,
            is_discrete: false,
            memory_free_bytes: 2 << 30,
            memory_total_bytes: 2 << 30,
            name: "Small iGPU".into(),
        };
        assert!(!gpu_supports_2b(&small_igpu));

        let ok_gpu = GpuInfo {
            compiled_with_vulkan: true,
            available: true,
            is_discrete: true,
            memory_free_bytes: 3 << 30,
            memory_total_bytes: 4 << 30,
            name: "4GB GPU".into(),
        };
        assert!(gpu_supports_2b(&ok_gpu));
    }

    #[test]
    fn cohere_v2_sanitize_words_enforces_strict_bounds_and_monotonicity() {
        let words = sanitize_words(
            vec![
                ffi::RawWord {
                    text: "   ".into(),
                    start_s: 0.0,
                    end_s: 0.1,
                },
                ffi::RawWord {
                    text: "Hello".into(),
                    start_s: -0.05,
                    end_s: 0.0,
                },
                ffi::RawWord {
                    text: "world".into(),
                    start_s: 0.50,
                    end_s: 0.45,
                },
                ffi::RawWord {
                    text: "tail".into(),
                    start_s: 1.05,
                    end_s: 1.20,
                },
                ffi::RawWord {
                    text: "extra".into(),
                    start_s: 1.25,
                    end_s: 1.30,
                },
            ],
            1_000_000,
        );
        assert_eq!(words.len(), 4);
        for word in &words {
            assert!(!word.text.trim().is_empty());
            assert!(
                word.start_us < word.end_us,
                "strict duration: {:?}",
                word.text
            );
            assert!(word.end_us <= 1_000_000, "bounded end: {:?}", word.text);
        }
        assert!(
            words
                .windows(2)
                .all(|w| w[0].start_us <= w[1].start_us && w[0].end_us <= w[1].end_us)
        );
    }
}
