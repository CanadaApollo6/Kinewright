//! An open local project publishes the store beside its saved document.
//! Neither a clip's numeric id nor a model's original locator selects a file.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use kinewright_core::{LegacyMediaGrant, LegacyMediaIdentity, MediaError, ModelAsset, ModelLook};

use super::{ModelFrame, ModelStore, Scene};
use crate::{TimelineModelLayer, sha256::FileStamp};

/// Publication happens at project changes. Keep a bounded set of the most
/// recently used locations, even when the user cycles through many projects.
#[derive(Debug, Default)]
pub(crate) struct PublishedModels {
    stores: VecDeque<PublishedStore>,
    previews: VecDeque<PublishedStore>,
}

#[derive(Debug)]
struct PublishedStore {
    owner: LegacyMediaIdentity,
    store: Arc<ModelStore>,
    hashes: std::collections::HashSet<String>,
}

impl PublishedModels {
    pub(crate) fn publish(
        &mut self,
        grant: &LegacyMediaGrant,
        assets: &[ModelAsset],
        store: &ModelStore,
    ) {
        let owner = grant.identity();
        self.stores.retain(|entry| entry.owner != owner);
        self.previews
            .retain(|entry| entry.owner != owner || entry.store.as_ref() == store);
        if !assets.is_empty() {
            self.stores.push_front(PublishedStore {
                owner,
                store: Arc::new(store.clone()),
                hashes: assets.iter().map(|a| a.sha256.clone()).collect(),
            });
            self.stores.truncate(64);
        }
    }

    pub(crate) fn publish_preview(
        &mut self,
        grant: &LegacyMediaGrant,
        assets: &[ModelAsset],
        store: &ModelStore,
    ) {
        let owner = grant.identity();
        if assets.is_empty()
            || self
                .stores
                .iter()
                .any(|entry| entry.owner == owner && entry.store.as_ref() != store)
        {
            return;
        }
        let hashes = assets.iter().map(|asset| asset.sha256.clone()).collect();
        self.previews.retain(|entry| {
            entry.owner != owner || (entry.store.as_ref() == store && entry.hashes != hashes)
        });
        self.previews.push_front(PublishedStore {
            owner,
            store: Arc::new(store.clone()),
            hashes,
        });
        self.previews.truncate(64);
    }

    pub(crate) fn bind(
        &self,
        grant: Option<&LegacyMediaGrant>,
        assets: &[ModelAsset],
    ) -> ModelBindings {
        let Some(grant) = grant else {
            return ModelBindings::default();
        };
        let owner = grant.identity();
        let mut locations = HashMap::new();
        for entry in self
            .stores
            .iter()
            .chain(&self.previews)
            .filter(|entry| entry.owner == owner)
        {
            for asset in assets {
                if entry.hashes.contains(&asset.sha256) {
                    locations.insert(asset.sha256.clone(), Arc::clone(&entry.store));
                }
            }
            if locations.len() == assets.len() {
                break;
            }
        }
        ModelBindings {
            owner: Some(owner),
            locations,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ModelBindings {
    owner: Option<LegacyMediaIdentity>,
    locations: HashMap<String, Arc<ModelStore>>,
}

impl ModelBindings {
    pub(crate) fn for_snapshot(
        grant: &LegacyMediaGrant,
        assets: &[ModelAsset],
        store: ModelStore,
    ) -> Self {
        let store = Arc::new(store);
        Self {
            owner: Some(grant.identity()),
            locations: assets
                .iter()
                .map(|asset| (asset.sha256.clone(), Arc::clone(&store)))
                .collect(),
        }
    }
}

const MAX_DECODED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SCENES: usize = 64;

struct Cached {
    stamp: FileStamp,
    hash: String,
    scene: Arc<Scene>,
}

impl Cached {
    fn matches(&self, asset: &ModelAsset, stamp: FileStamp) -> bool {
        stamp.supports_digest_reuse()
            && self.stamp == stamp
            && asset.byte_len == stamp.length
            && self.hash == asset.sha256
            && self.scene.matches_asset(asset)
    }
}

/// One bounded cache per renderer. A frame can contain repeated instances
/// across several nested shots. They share geometry and sample distinct poses.
#[derive(Default)]
pub(crate) struct ModelCache {
    recent: VecDeque<Cached>,
}

impl ModelCache {
    fn insert(&mut self, entry: Cached) -> Result<(), MediaError> {
        let mut total = self.recent.iter().fold(entry.scene.byte_cost, |sum, e| {
            sum.saturating_add(e.scene.byte_cost)
        });
        while total > MAX_DECODED_BYTES || self.recent.len() >= MAX_SCENES {
            let Some(old) = self
                .recent
                .iter()
                .rposition(|old| Arc::strong_count(&old.scene) == 1)
                .and_then(|i| self.recent.remove(i))
            else {
                return Err(MediaError::Backend(
                    "The visible 3D models exceed the scene cache limit.".into(),
                ));
            };
            total -= old.scene.byte_cost;
        }
        self.recent.push_front(entry);
        Ok(())
    }

    fn resolve(
        &mut self,
        store: &ModelStore,
        asset: &ModelAsset,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Arc<Scene>, MediaError> {
        let stamp = store.stamp(asset)?;
        if let Some(hit) = self
            .recent
            .iter()
            .position(|entry| entry.matches(asset, stamp))
            .and_then(|i| self.recent.remove(i))
        {
            let scene = Arc::clone(&hit.scene);
            self.recent.push_front(hit);
            return Ok(scene);
        }
        let scene = Arc::new(store.load(asset, cancelled)?);
        if stamp != store.stamp(asset)? {
            return Err(MediaError::Backend(format!(
                "Stored model changed while reading {}.",
                asset.title
            )));
        }
        self.insert(Cached {
            stamp,
            hash: asset.sha256.clone(),
            scene: Arc::clone(&scene),
        })?;
        Ok(scene)
    }

    pub(crate) fn frame(
        &mut self,
        library: &ModelBindings,
        grant: &LegacyMediaGrant,
        asset: &ModelAsset,
        layer: &TimelineModelLayer,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<ModelFrame, MediaError> {
        let cancelled = || stop.is_some_and(|stop| stop.load(std::sync::atomic::Ordering::Relaxed));
        check(grant, cancelled())?;
        let store = library
            .locations
            .get(&asset.sha256)
            .filter(|_| library.owner == Some(grant.identity()))
            .ok_or_else(|| {
                MediaError::Backend(format!(
                    "No stored copy of 3D model {} is available.",
                    asset.title
                ))
            })?;
        crate::locator::before_file_open()?;
        let scene = self.resolve(store, asset, &|| cancelled() || grant.check().is_err())?;
        let fps = layer.fps;
        #[allow(
            clippy::cast_precision_loss,
            reason = "The original integral frame is converted only for sampling glTF float timestamps."
        )]
        let seconds =
            layer.at.frames() as f64 * f64::from(fps.denominator()) / f64::from(fps.numerator());
        let draws = scene.pose(seconds)?.into();
        let camera = match &layer.camera {
            Some(kinewright_core::ModelCamera::File { key }) => {
                Some(super::View::File(scene.camera_pose(key, seconds, seconds)?))
            }
            Some(kinewright_core::ModelCamera::Matched(camera)) => {
                Some(super::View::Matched(*camera))
            }
            None => None,
        };
        check(grant, cancelled())?;
        Ok(ModelFrame {
            scene,
            draws,
            camera,
            exposure: layer.shutter.as_ref().map(|shutter| {
                Arc::new(super::exposure::Exposure {
                    shutter: Arc::clone(shutter),
                    seconds,
                    frame_duration: f64::from(fps.denominator()) / f64::from(fps.numerator()),
                    camera: layer.camera.clone(),
                })
            }),
            look: ModelLook::of(&layer.effects),
            floor: kinewright_core::ModelFloorLook::of(&layer.effects),
        })
    }
}

fn check(grant: &LegacyMediaGrant, cancelled: bool) -> Result<(), MediaError> {
    if cancelled {
        return Err(MediaError::Cancelled);
    }
    grant.check()?;
    crate::locator::check()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{MediaSourceOrigin, ModelAssetId};

    #[test]
    fn a_cached_model_must_still_match_the_requested_parts_and_cameras() {
        let dir = crate::test_support::TempDirectory::new("model-cache-parts");
        let store = ModelStore::for_project(&dir.path("saved.kinewright")).unwrap();
        let source = dir.path("display.glb");
        std::fs::write(&source, crate::model_camera_fixture()).unwrap();
        let mut asset = store.import(&source, ModelAssetId(1)).unwrap();
        let mut cache = ModelCache::default();
        let scene = cache.resolve(&store, &asset, &|| false).unwrap();
        asset.parts = None;
        assert_eq!(
            cache.resolve(&store, &asset, &|| false).unwrap().triangles,
            2
        );
        asset.parts = Some(scene.screen_parts());
        let valid = cache.resolve(&store, &asset, &|| false).unwrap();
        if store.stamp(&asset).unwrap().supports_digest_reuse() {
            assert!(Arc::ptr_eq(&scene, &valid));
        }
        asset.parts = Some(vec![]);
        assert!(cache.resolve(&store, &asset, &|| false).is_err());
        asset.parts = Some(scene.screen_parts());
        asset.cameras = None;
        let legacy = cache.resolve(&store, &asset, &|| false).unwrap();
        if store.stamp(&asset).unwrap().supports_digest_reuse() {
            assert!(Arc::ptr_eq(&scene, &legacy));
        }
        asset.cameras = Some(vec![]);
        assert!(cache.resolve(&store, &asset, &|| false).is_err());
        asset.cameras = Some(vec![format!("Other#{}", "0".repeat(32))]);
        assert!(cache.resolve(&store, &asset, &|| false).is_err());
    }

    #[test]
    fn branch_preview_keeps_the_live_catalog_bound_to_its_own_directory() {
        let dir = crate::test_support::TempDirectory::new("model-live-branch");
        let store = ModelStore::for_project(&dir.path("project.kinewright")).unwrap();
        let elsewhere = ModelStore::for_project(&dir.path("other.kinewright")).unwrap();
        let owner = MediaSourceOrigin::new_project().legacy_media().unwrap();
        let mut table = PublishedModels::default();
        let catalog = |hash: &str| {
            [ModelAsset {
                id: ModelAssetId(1),
                sha256: hash.repeat(64),
                byte_len: 100,
                title: "A".into(),
                source_path: "/example.glb".into(),
                cameras: None,
                parts: None,
                triangles: 1,
                animation: None,
                ignored_extensions: vec![],
            }]
        };
        let live = catalog("a");
        let branch = catalog("b");
        table.publish(&owner, &live, &store);
        assert!(table.bind(Some(&owner), &branch).locations.is_empty());
        table.publish_preview(&owner, &branch, &store);
        for assets in [&live, &branch] {
            let binding = table.bind(Some(&owner), assets);
            assert_eq!(*binding.locations[&assets[0].sha256], store);
        }
        table.publish(&owner, &live, &elsewhere);
        assert!(table.bind(Some(&owner), &branch).locations.is_empty());
        assert_eq!(
            *table.bind(Some(&owner), &live).locations[&live[0].sha256],
            elsewhere
        );
    }
}
