#!/usr/bin/env bash
# Sourced by setup-ffmpeg.sh after its environment is active.
_kw_setup_cohere_v2() {
    local cohere_script_dir cohere_root
    cohere_script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
    cohere_root="$(nice -n 19 python3 -I "$cohere_script_dir/cohere_v2.py")" || return 1
    export KINEWRIGHT_COHERE_V2_DIR="$cohere_root"
    export LD_LIBRARY_PATH="$cohere_root/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    echo "Cohere-v2 root: $cohere_root"
}
_kw_setup_cohere_v2
