use std::{env, fs, path::PathBuf};

fn link_sdk(env_var: &str, key_env: &str, lib_name: &str, label: &str) {
    println!("cargo:rerun-if-env-changed={env_var}");
    let root =
        PathBuf::from(env::var_os(env_var).expect(
            "source scripts/setup-ffmpeg.sh (Windows: scripts/setup-ffmpeg.ps1) before cargo",
        ));
    let marker = root.join(".build-key");
    println!("cargo:rerun-if-changed={}", marker.display());
    let key = fs::read_to_string(marker)
        .unwrap_or_else(|e| panic!("{label} provisioning must finish before cargo: {e}"));
    let key = key.trim();
    assert!(
        key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid {label} build key"
    );
    println!("cargo:rustc-env={key_env}={key}");
    println!(
        "cargo:rustc-link-search=native={}",
        root.join("lib").display()
    );
    println!("cargo:rustc-link-lib=dylib={lib_name}");
}

fn main() {
    link_sdk(
        "KINEWRIGHT_NEMO_DIR",
        "KINEWRIGHT_NEMO_BUILD_KEY",
        "nemo_speech_asr_c",
        "NeMo",
    );
    link_sdk(
        "KINEWRIGHT_COHERE_V2_DIR",
        "KINEWRIGHT_COHERE_V2_BUILD_KEY",
        "cohere_v2_c",
        "Cohere-v2",
    );
}
