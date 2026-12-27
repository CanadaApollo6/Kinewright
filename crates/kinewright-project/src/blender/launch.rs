use std::{
    fs::{self, File},
    io::Read as _,
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
};

#[path = "launch/command.rs"]
mod command;
#[path = "launch/scope.rs"]
mod scope;
use command::command;
pub(super) use scope::Report;
use scope::Scope;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Device {
    Inspect,
    Cpu,
    Eevee,
    Compute,
}

#[derive(Debug)]
pub(super) struct Stage {
    dir: PathBuf,
    unit: String,
    remove: bool,
}

#[derive(Debug)]
pub(super) struct Stopped {
    stage: Stage,
    pub report: Report,
}

impl Stage {
    pub(super) fn new() -> Result<Self, String> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|err| err.to_string())?;
        let id = format!("kinewright-blender-{:032x}", u128::from_le_bytes(bytes));
        let dir = Path::new("/tmp").join(&id);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|err| err.to_string())?;
        let stage = Self {
            dir,
            unit: format!("{id}.scope"),
            remove: true,
        };
        fs::create_dir(stage.dir.join("out")).map_err(|err| err.to_string())?;
        Ok(stage)
    }

    pub(super) fn scene(&self) -> PathBuf {
        self.dir.join("scene.blend")
    }

    pub(super) fn prepare(&self, driver: &str, request: &[u8]) -> Result<(), String> {
        fs::write(self.dir.join("request.json"), request).map_err(|err| err.to_string())?;
        fs::write(self.dir.join("driver.py"), driver).map_err(|err| err.to_string())
    }

    pub(super) fn run(
        mut self,
        program: &Path,
        render: Option<(Device, bool)>,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(u32),
    ) -> Result<Stopped, String> {
        if cancelled() {
            return Err("Blender cancelled.".into());
        }
        let mut cmd = command(program, &self.dir, render, &self.unit)?;
        let child = cmd
            .spawn()
            .map_err(|e| format!("Cannot start Blender in isolation ({e})."))?;
        self.remove = false;
        let mut scope = Scope::new(child, self.unit.clone());
        let report = scope.wait(cancelled, progress);
        self.remove = scope.can_clean_up();
        let report = report?;
        Ok(Stopped {
            stage: self,
            report,
        })
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        if self.remove {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

impl Stopped {
    pub(super) fn read(&self, name: &str, max: u64) -> Result<Vec<u8>, String> {
        if name.is_empty() || name.starts_with('.') || name.contains('/') {
            return Err("Invalid Blender output name.".into());
        }
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(self.stage.dir.join("out").join(name))
            .map_err(|_| format!("Cannot read Blender output {name}."))?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() || meta.nlink() != 1 || !(1..=max).contains(&meta.len()) {
            return Err(format!("Invalid Blender output {name}."));
        }
        let mut data = Vec::with_capacity(usize::try_from(meta.len()).map_err(|e| e.to_string())?);
        file.take(meta.len())
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        if data.len() as u64 != meta.len() {
            return Err(format!("Incomplete Blender output {name}."));
        }
        Ok(data)
    }
}

#[cfg(test)]
#[path = "launch/tests.rs"]
mod tests;
