use std::{
    fs::{self, File},
    io::{Read, Seek, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use kinewright_core::MediaError;
use rustix::fs::{MemfdFlags, Mode, OFlags, SealFlags, fcntl_add_seals, memfd_create, open};

use super::{HOP, check, error};

const SIZE: u64 = 36_417_296;
const SHA256: &str = "70775e251eee44c0f2451a1e833326cf8bcbbe304d3e7cd12851e6fce72ef7da";
const DELAY: usize = 3 * HOP;

pub(super) fn snapshot(model: &Path, stop: &AtomicBool) -> Result<File, MediaError> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let mut source = File::from(open(model, flags, Mode::empty()).map_err(error)?);
    let meta = source.metadata().map_err(error)?;
    if !meta.is_file() || meta.len() != SIZE {
        return Err(error(
            "expected the DeepFilterNet 0.5.6 Linux musl executable",
        ));
    }
    let mut image = File::from(
        memfd_create(
            "deep-filter",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .map_err(error)?,
    );
    let mut buffer = vec![0; 256 * 1024];
    for chunk in (0..SIZE).step_by(buffer.len()) {
        check(stop)?;
        let n = usize::try_from(SIZE - chunk)
            .map_err(error)?
            .min(buffer.len());
        source.read_exact(&mut buffer[..n]).map_err(error)?;
        image.write_all(&buffer[..n]).map_err(error)?;
    }
    fcntl_add_seals(
        &image,
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
    )
    .map_err(error)?;
    image.rewind().map_err(error)?;
    let digest = kinewright_hash::sha256_reader_observed(&mut image, |_| check(stop), error)?;
    if digest != SHA256 {
        return Err(error("DeepFilterNet SHA-256 mismatch"));
    }
    Ok(image)
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn run(
    image: &mut File,
    mono: &[f32],
    stop: &AtomicBool,
) -> Result<Vec<f32>, MediaError> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(error)?;
    // Bubblewrap runs from / even when the caller sets a relative TMPDIR.
    let dir = std::path::absolute(std::env::temp_dir())
        .map_err(error)?
        .join(format!(
            "kinewright-voice-{:032x}",
            u128::from_le_bytes(random)
        ));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(error)?;
    let scratch = Scratch(dir);
    let input = scratch.0.join("input.wav");
    let output = scratch.0.join("output.wav");
    let padded = write_input(&mut File::create_new(&input).map_err(error)?, mono)?;
    let mut result = File::create_new(&output).map_err(error)?;
    check(stop)?;
    image.rewind().map_err(error)?;
    // Bubblewrap copies stdin from the sealed snapshot. No project directory
    // or user-selected path is visible inside the new namespaces.
    let mut child = Command::new("/usr/bin/bwrap")
        .env_clear()
        .current_dir("/")
        .stdin(image.try_clone().map_err(error)?)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "--unshare-all",
            "--unshare-net",
            "--die-with-parent",
            "--new-session",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--clearenv",
            "--setenv",
            "HOME",
            "/tmp",
            "--setenv",
            "OMP_NUM_THREADS",
            "1",
            "--perms",
            "0500",
            "--ro-bind-data",
            "0",
            "/deep-filter",
        ])
        .arg("--ro-bind")
        .arg(&input)
        .arg("/take.wav")
        .arg("--bind")
        .arg(&output)
        .arg("/out/take.wav")
        .args([
            "--remount-ro",
            "/",
            "/deep-filter",
            "-D",
            "-o",
            "/out",
            "/take.wav",
        ])
        .spawn()
        .map_err(|e| error(format!("Bubblewrap unavailable: {e}")))?;
    let limit = 44 + 2 * (padded - DELAY);
    if let Err(failure) = supervise(&mut child, &result, limit, stop) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(failure);
    }
    check(stop)?;
    if output_size(&result, limit)? != limit {
        return Err(error("incomplete DeepFilterNet output"));
    }
    let mut bytes = vec![0; limit];
    result.read_exact(&mut bytes).map_err(error)?;
    decode(&bytes, padded)
}

fn output_size(file: &File, limit: usize) -> Result<usize, MediaError> {
    let size = usize::try_from(file.metadata().map_err(error)?.len()).map_err(error)?;
    if size > limit {
        return Err(error("oversized DeepFilterNet output"));
    }
    Ok(size)
}

fn supervise(
    child: &mut Child,
    output: &File,
    limit: usize,
    stop: &AtomicBool,
) -> Result<(), MediaError> {
    let start = Instant::now();
    loop {
        check(stop)?;
        output_size(output, limit)?;
        if start.elapsed() >= Duration::from_secs(120) {
            return Err(error("DeepFilterNet timed out"));
        }
        if let Some(status) = child.try_wait().map_err(error)? {
            if !status.success() {
                return Err(error(format!("sandboxed DeepFilterNet failed ({status})")));
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn header(samples: usize, float: bool) -> Result<Vec<u8>, MediaError> {
    let mut wav = crate::audio::pcm16_wav(&[], 48_000, 1)?;
    let bytes_per_sample = if float { 4 } else { 2 };
    let size = u32::try_from(samples * bytes_per_sample).map_err(error)?;
    if float {
        wav[20] = 3; // WAVE_FORMAT_IEEE_FLOAT
        wav[28..32].copy_from_slice(&192_000_u32.to_le_bytes());
        wav[32] = 4;
        wav[34] = 32;
    }
    wav[4..8].copy_from_slice(&(36 + size).to_le_bytes());
    wav[40..44].copy_from_slice(&size.to_le_bytes());
    Ok(wav)
}

fn write_input(file: &mut impl Write, mono: &[f32]) -> Result<usize, MediaError> {
    let padded = mono.len().next_multiple_of(HOP) + 4 * HOP;
    file.write_all(&header(padded, true)?).map_err(error)?;
    file.write_all(bytemuck::cast_slice(mono)).map_err(error)?;
    file.write_all(&vec![0; (padded - mono.len()) * 4])
        .map_err(error)?;
    Ok(padded)
}

fn decode(bytes: &[u8], padded: usize) -> Result<Vec<f32>, MediaError> {
    let samples = padded - DELAY;
    if bytes.len() != 44 + 2 * samples || bytes[..44] != header(samples, false)? {
        return Err(error("expected one compensated mono 48 kHz PCM16 WAV"));
    }
    bytes[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let value = i16::from_le_bytes(*pair);
            if value.unsigned_abs() >= 32767 {
                return Err(error("DeepFilterNet reached the PCM16 limit"));
            }
            Ok(f32::from(value) / 32768.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_input_rounds_up_a_partial_hop_before_adding_four_hops() {
        let mut data = Vec::new();
        let padded = write_input(&mut data, &vec![0.25; 4801]).unwrap();
        assert_eq!(padded, 15 * 480);
        assert_eq!(data.len(), 44 + padded * 4);
        assert_eq!(&data[20..24], &[3, 0, 1, 0]);
        assert_eq!(&data[24..28], &48_000_u32.to_le_bytes());
        assert_eq!(&data[44..48], &0.25_f32.to_le_bytes());
        assert!(data[44 + 4801 * 4..].iter().all(|b| *b == 0));
    }

    #[test]
    fn only_exact_compensated_mono_pcm16_is_accepted() {
        let padded = 7200;
        let count = padded - 1440;
        let wav = crate::audio::pcm16_wav(&vec![-0.25; count], 48_000, 1).unwrap();
        let decoded = decode(&wav, padded).unwrap();
        assert_eq!(decoded.len(), count);
        assert_eq!(decoded[0].to_bits(), (-0.25_f32).to_bits());
        for offset in [0, 4, 8, 12, 16, 20, 22, 24, 28, 32, 34, 36, 40] {
            let mut corrupt = wav.clone();
            corrupt[offset] ^= 1;
            assert!(decode(&corrupt, padded).is_err(), "offset {offset}");
        }
        assert!(decode(&wav[..43], padded).is_err());
        assert!(decode(&wav, padded + 480).is_err());
        let mut corrupt = wav.clone();
        corrupt.extend_from_slice(&wav);
        assert!(decode(&corrupt, padded).is_err());
        for rail in [i16::MIN, -i16::MAX, i16::MAX] {
            let mut clipped = wav.clone();
            clipped[44..46].copy_from_slice(&rail.to_le_bytes());
            assert!(decode(&clipped, padded).is_err());
        }
    }

    #[test]
    fn output_size_is_bounded_even_before_the_child_exits() {
        let temp = crate::test_support::TempDirectory::new("voice-output");
        let output = File::create_new(temp.path("result.wav")).unwrap();
        let limit = 44 + 2 * (7200 - DELAY);
        assert!(output_size(&output, limit).is_ok());
        output.set_len(limit as u64).unwrap();
        assert_eq!(output_size(&output, limit).unwrap(), limit);
        output.set_len(limit as u64 + 1).unwrap();
        assert!(output_size(&output, limit).is_err());
    }
}
