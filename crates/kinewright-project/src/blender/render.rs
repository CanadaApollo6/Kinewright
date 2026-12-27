//! Only the host packages verified outputs. Movies, including explicit
//! re-renders, remain ordinary immutable media after publication.
use std::{io::Seek as _, sync::Arc};

use kinewright_core::{
    Analysis, AssetId, BlenderScene, Clip, ClipContent, ClipId, Document, MediaAsset, MediaError,
    MediaKind, Rational, RgbaImage, TimeCode, Track, TrackId, TrackKind,
};
use kinewright_hash::sha256_bytes;
use kinewright_media::mux_png_movie;
use serde::{Deserialize, Serialize};

use super::{
    Engine, Job, RenderRecord, RenderSettings, SceneInfo,
    files::{self, Directory, err},
    launch::{Device, Stopped},
    parse_completion,
    scenes::DRIVER,
    scripts_allowed,
};

mod frames;
mod png;
use frames::Frames;

/// A completed, probed render. Publication to the bin is a separate edit.
#[derive(Clone, Debug)]
pub struct Rendered {
    pub asset: MediaAsset,
    pub key: String,
    pub cached: bool,
    pub blocked: bool,
    pub peak_bytes: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    record: RenderRecord,
    movie_sha256: String,
    blocked: bool,
    peak_bytes: u64,
}

impl Receipt {
    fn filename(&self, key: &str) -> Result<String, String> {
        if self.movie_sha256.len() != 64
            || !self.movie_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("Invalid render receipt.".into());
        }
        Ok(format!("{key}-{}.mov", self.movie_sha256))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Complete {
    blocked: bool,
    peak_bytes: u64,
}

struct Take<'a> {
    dir: Directory,
    record: RenderRecord,
    scene: &'a BlenderScene,
    info: SceneInfo,
    key: String,
    fresh: bool,
}

impl Job<'_> {
    /// Render a scene or reuse a verified movie. A fresh take keeps earlier
    /// media intact. No project or timeline edits happen here.
    ///
    /// # Errors
    /// Refuses invalid settings, changed sources, partial or inconsistent
    /// results, cancellation, failed renders and revoked sessions.
    pub fn render(
        &self,
        scene: &BlenderScene,
        settings: &RenderSettings,
        fresh: bool,
    ) -> Result<Rendered, String> {
        let info = self.inspect(scene)?;
        settings.validate(&info)?;
        let record = RenderRecord {
            scene_sha256: scene.sha256.clone(),
            version: self.installation.version.clone(),
            settings: settings.clone(),
            fps_num: info.fps_num,
            fps_den: info.fps_den,
            view: info.view.clone(),
            driver_sha256: sha256_bytes(DRIVER.as_bytes()),
            scripts: scripts_allowed(&self.project),
            script_sha256: None,
        };
        let key = record.key()?;
        self.range(settings.count());
        let dir = Directory::under(&self.root, "renders", true)?;
        let take = Take {
            dir,
            record,
            scene,
            info,
            key,
            fresh,
        };
        take.execute(self)
    }
}

impl Take<'_> {
    fn revoked(&self, job: &Job<'_>) -> bool {
        job.cancelled() || (self.record.scripts && !scripts_allowed(&job.project))
    }

    fn execute(self, job: &Job<'_>) -> Result<Rendered, String> {
        let settings = &self.record.settings;
        let count = settings.count();
        let size = (settings.width, settings.height);
        let fps = Rational::new(self.record.fps_num, self.record.fps_den).map_err(err)?;
        let key = if self.fresh {
            format!("{}-{}", self.key, files::random()?)
        } else {
            self.key.clone()
        };
        let receipt = format!("{key}.json");
        let cached = self.dir.find(&receipt, 65_536)?.is_some();
        let result = if cached {
            let saved: Receipt =
                serde_json::from_slice(&self.dir.read(&receipt, 65_536)?).map_err(err)?;
            if saved.record != self.record {
                return Err("The saved render settings changed.".into());
            }
            let mut file = self
                .dir
                .find(&saved.filename(&key)?, u64::MAX)?
                .ok_or("Missing Blender movie.")?;
            if files::sha(&mut file, u64::MAX, &|| self.revoked(job))? != saved.movie_sha256 {
                return Err("The saved Blender movie changed.".into());
            }
            saved
        } else {
            let work = if self.fresh { "redo" } else { "work" };
            let dir = self.dir.child(format!("{}.{work}", self.key), true)?;
            let frames = Frames { dir, size, count };
            let complete = self.generate(job, &frames)?;
            let result = self.package(job, &frames, &complete, &key, fps)?;
            self.dir
                .install(&receipt, &serde_json::to_vec(&result).map_err(err)?)?;
            frames.clear()?;
            result
        };
        files::check(&|| self.revoked(job))?;
        let movie = job.root.join("renders").join(result.filename(&key)?);
        let mut asset = job.analysis.probe(&movie).map_err(err)?;
        let kind = if count == 1 {
            MediaKind::Image
        } else {
            MediaKind::Video
        };
        if asset.kind != kind
            || asset.duration != TimeCode(i64::from(count))
            || asset.resolution != Some(size)
            || (count > 1 && asset.fps != fps)
            || asset.path != movie
        {
            return Err("Unexpected Blender movie dimensions or timing.".into());
        }
        asset.name = format!("{} ({}–{})", self.scene.title, settings.start, settings.end);
        files::check(&|| self.revoked(job))?;
        job.progress(count);
        Ok(Rendered {
            asset,
            key,
            cached,
            blocked: result.blocked,
            peak_bytes: result.peak_bytes,
        })
    }

    fn generate(&self, job: &Job<'_>, frames: &Frames) -> Result<Complete, String> {
        let settings = &self.record.settings;
        let mut completed = frames.prefix(|n| {
            job.check()?;
            job.progress(n);
            Ok(())
        })?;
        if completed == frames.count {
            if frames.dir.find("complete.json", 1024)?.is_some() {
                return serde_json::from_slice(&frames.dir.read("complete.json", 1024)?)
                    .map_err(err);
            }
            completed -= 1;
            frames.dir.discard(&format!("{completed:06}.frame"))?;
        }
        let request = settings.request(&self.info, self.record.scripts, completed)?;
        let stage = job.stage_scene(self.scene)?;
        stage.prepare(DRIVER, &request)?;
        let device = match settings.engine {
            Engine::Eevee => Device::Eevee,
            Engine::CyclesCpu => Device::Cpu,
            Engine::CyclesGpu => Device::Compute,
        };
        let remaining = frames.count - completed;
        let worker = stage.run(
            &job.installation.path,
            Some((device, self.record.scripts)),
            &|| self.revoked(job),
            &mut |n| job.progress(completed + n.min(remaining)),
        )?;
        let done = worker
            .report
            .check("render this scene")
            .and_then(|()| parse_completion(&worker.read("result.json", 65_536)?, remaining));
        frames.collect(&worker, completed, done.is_ok())?;
        let complete = Complete {
            blocked: done?,
            peak_bytes: worker.report.peak,
        };
        frames.dir.install(
            "complete.json",
            &serde_json::to_vec(&complete).map_err(err)?,
        )?;
        Ok(complete)
    }

    fn package(
        &self,
        job: &Job<'_>,
        frames: &Frames,
        complete: &Complete,
        key: &str,
        fps: Rational,
    ) -> Result<Receipt, String> {
        let cancelled = || self.revoked(job);
        files::check(&cancelled)?;
        let mut output = self.dir.temporary()?;
        mux_png_movie(
            output.file.try_clone().map_err(err)?,
            frames.size,
            fps,
            frames.count,
            |index| frames.read(index).map_err(MediaError::Backend),
            cancelled,
        )
        .map_err(err)?;
        output.file.rewind().map_err(err)?;
        let receipt = Receipt {
            record: self.record.clone(),
            movie_sha256: files::sha(&mut output.file, u64::MAX, &cancelled)?,
            blocked: complete.blocked,
            peak_bytes: complete.peak_bytes,
        };
        let filename = receipt.filename(key)?;
        if !output.publish(&filename)? {
            let mut existing = self
                .dir
                .find(&filename, u64::MAX)?
                .ok_or("Missing movie.")?;
            if files::sha(&mut existing, u64::MAX, &cancelled)? != receipt.movie_sha256 {
                return Err("A different render already exists.".into());
            }
        }
        Ok(receipt)
    }
}

/// Read the first frame at a bounded size without adding the asset to a bin.
///
/// # Errors
/// Returns the normal media playback error for an unavailable frame.
pub fn preview(asset: &MediaAsset, analysis: &dyn Analysis) -> Result<RgbaImage, String> {
    let resolution = asset.resolution.ok_or("Blender preview has no picture.")?;
    if resolution.0 == 0 || resolution.1 == 0 || resolution.0.max(resolution.1) > 8192 {
        return Err("Invalid Blender preview dimensions.".into());
    }
    let doc = preview_document(asset, resolution);
    let width = (512 * resolution.0 / resolution.0.max(resolution.1)).max(1);
    analysis
        .thumbnail_for_document(Arc::new(doc), TimeCode::ZERO, width)
        .map_err(err)
}

fn preview_document(asset: &MediaAsset, resolution: (u32, u32)) -> Document {
    let mut media = asset.clone();
    media.id = AssetId(1);
    let mut clip = Clip::showing(
        ClipId(1),
        ClipContent::Media,
        TimeCode::ZERO..TimeCode(1),
        TimeCode::ZERO,
    );
    clip.asset = media.id;
    Document {
        resolution,
        fps: asset.fps,
        duration: TimeCode(1),
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        }],
        media_pool: vec![media],
        ..Document::default()
    }
}

#[cfg(test)]
mod tests;
