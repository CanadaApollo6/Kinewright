//! Separate process so the test observes library output without libtest output.
use kinewright_media::cohere_v2;
use kinewright_media::nemo::{Error, Recognizer, Status};
use kinewright_media::recognizer::{COHERE_2B_MODEL, COHERE_NANO_MODEL, ENGLISH_MODEL, ModelSpec};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

fn provision_model(spec: &'static ModelSpec, data: &Path) -> ExitCode {
    match kinewright_media::recognizer::provision(
        spec,
        data,
        &kinewright_core::ExportCancellation::default(),
        |_, _| {},
    ) {
        Ok(root) => {
            println!("{}", root.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let first = arguments.next().expect("model path or installer command");
    if first == "model-key" {
        println!("{}", ENGLISH_MODEL.files[0].sha256);
        return ExitCode::SUCCESS;
    }
    if first == "cohere-nano-model-key" {
        println!("{}", COHERE_NANO_MODEL.files[0].sha256);
        return ExitCode::SUCCESS;
    }
    if first == "provision" {
        let data = PathBuf::from(arguments.next().expect("isolated model data directory"));
        return provision_model(&ENGLISH_MODEL, &data);
    }
    if first == "provision-cohere-nano" {
        let data = PathBuf::from(arguments.next().expect("isolated model data directory"));
        return provision_model(&COHERE_NANO_MODEL, &data);
    }
    if first == "provision-cohere-2b" {
        let data = PathBuf::from(arguments.next().expect("isolated model data directory"));
        return provision_model(&COHERE_2B_MODEL, &data);
    }
    if first == "gpu-info" {
        let gpu = cohere_v2::gpu_info();
        let default_model = kinewright_media::recognizer::default_model();
        println!(
            "compiled_with_vulkan={} available={} is_discrete={} total_vram={} free_vram={} supports_2b={} default_model={} name={}",
            gpu.compiled_with_vulkan,
            gpu.available,
            gpu.is_discrete,
            gpu.memory_total_bytes,
            gpu.memory_free_bytes,
            cohere_v2::gpu_supports_2b(gpu),
            default_model.id,
            gpu.name
        );
        return ExitCode::SUCCESS;
    }
    if first == "cohere-v2" {
        let path = PathBuf::from(arguments.next().expect("cohere model path"));
        let expected = arguments.next().expect("error kind");
        let _ = cohere_v2::gpu_info();
        let actual = cohere_v2::Recognizer::load_config(&path, 4, false).err();
        let matches = match expected.to_str() {
            Some("missing") => matches!(actual, Some(cohere_v2::Error::MissingModel)),
            Some("empty") => matches!(actual, Some(cohere_v2::Error::EmptyModel)),
            Some("garbage") => {
                matches!(actual, Some(cohere_v2::Error::InvalidModel(error)) if error.status == cohere_v2::Status::Runtime)
            }
            _ => false,
        };
        return if matches {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let path = PathBuf::from(first);
    let expected = arguments.next().expect("error kind");
    let actual = Recognizer::load(&path).err();
    let matches = match expected.to_str() {
        Some("missing") => matches!(actual, Some(Error::MissingModel)),
        Some("empty") => matches!(actual, Some(Error::EmptyModel)),
        Some("garbage") => {
            matches!(actual, Some(Error::InvalidModel(error)) if error.status == Status::Runtime)
        }
        _ => false,
    };
    if matches {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
