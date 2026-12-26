//! Project colour choices. Resolution never mutates a probe or reads the timeline.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de};

use crate::{
    AssetId, ColorContext, ColorDescription, ColorPrimaries, ColorSourceProfile,
    ColorSourceProfileAssumption, ColorTransfer, ColorWhitePoint, MediaAsset, OpError,
    classify_source_with_assumption, normative_d65_assumption,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkingSpace {
    #[default]
    Sdr709,
    Hdr2020,
}

impl WorkingSpace {
    #[allow(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde omission predicate"
    )]
    pub(crate) fn is_sdr(&self) -> bool {
        *self == Self::Sdr709
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct WorkingReference {
    pub space: WorkingSpace,
    pub reference_white_nits: u32,
    pub peak_nits: u32,
}

impl Default for WorkingReference {
    fn default() -> Self {
        Self {
            space: WorkingSpace::Sdr709,
            reference_white_nits: 203,
            peak_nits: 1000,
        }
    }
}

fn invalid(field: &'static str, observed: impl Into<String>, allowed: &'static str) -> OpError {
    OpError::InvalidColorManagement {
        field,
        observed: observed.into(),
        allowed,
        asset: None,
    }
}

impl WorkingReference {
    fn validate(self) -> Result<(), OpError> {
        if !(100..=400).contains(&self.reference_white_nits) {
            return Err(invalid(
                "reference_white_nits",
                self.reference_white_nits.to_string(),
                "100..=400",
            ));
        }
        if !(400..=10_000).contains(&self.peak_nits) {
            return Err(invalid(
                "peak_nits",
                self.peak_nits.to_string(),
                "400..=10000",
            ));
        }
        Ok(())
    }

    /// # Errors
    /// Refuses a reference outside the supported luminance range.
    pub fn gamma(self) -> Result<f32, OpError> {
        self.validate()?;
        let invalid_peak = || invalid("peak_nits", self.peak_nits.to_string(), "400..=10000");
        let peak = u16::try_from(self.peak_nits).map_err(|_| invalid_peak())?;
        crate::hlg_gamma(f32::from(peak)).map_err(|_| invalid_peak())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntentId {
    None,
    AppearancePreserving,
    SceneMatching,
    DisplayToScene,
    EetfToTarget,
    GamutCompress,
    HlgOutput,
    HardClipInspect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum IntentParams {
    Empty,
    Eetf { source_ceiling_nits: Option<u32> },
}

const fn version_one() -> u16 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VersionedIntent {
    pub id: IntentId,
    #[serde(default = "version_one")]
    pub version: u16,
    pub params: IntentParams,
}

impl VersionedIntent {
    #[must_use]
    pub const fn new(id: IntentId) -> Self {
        let params = match id {
            IntentId::EetfToTarget => IntentParams::Eetf {
                source_ceiling_nits: None,
            },
            _ => IntentParams::Empty,
        };
        Self {
            id,
            version: 1,
            params,
        }
    }

    fn validate(self, peak: u32) -> Result<(), OpError> {
        if self.version != 1 {
            return Err(invalid("intent.version", self.version.to_string(), "1"));
        }
        match (self.id, self.params) {
            (
                IntentId::EetfToTarget,
                IntentParams::Eetf {
                    source_ceiling_nits,
                },
            ) => {
                let ceiling = source_ceiling_nits.unwrap_or(peak);
                if !(peak..=10_000).contains(&ceiling) {
                    return Err(invalid(
                        "source_ceiling_nits",
                        ceiling.to_string(),
                        "reference peak through 10000 nits",
                    ));
                }
            }
            (IntentId::EetfToTarget, _) | (_, IntentParams::Eetf { .. }) => {
                return Err(invalid(
                    "intent.params",
                    format!("{self:?}"),
                    "eetf for eetf_to_target, empty otherwise",
                ));
            }
            (_, IntentParams::Empty) => {}
        }
        Ok(())
    }

    #[must_use]
    pub fn resolved(self, peak: u32) -> Self {
        if let IntentParams::Eetf {
            source_ceiling_nits: None,
        } = self.params
        {
            Self {
                params: IntentParams::Eetf {
                    source_ceiling_nits: Some(peak),
                },
                ..self
            }
        } else {
            self
        }
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryLane {
    PreviewSdr,
    SdrFromHdr,
    YoutubeHlg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputTarget {
    pub lane: DeliveryLane,
    pub target_peak_nits: Option<u32>,
    #[serde(default = "tone_default")]
    pub tone_intent: VersionedIntent,
    #[serde(default = "gamut_default")]
    pub gamut_intent: VersionedIntent,
}

const fn tone_default() -> VersionedIntent {
    VersionedIntent::new(IntentId::EetfToTarget)
}
const fn gamut_default() -> VersionedIntent {
    VersionedIntent::new(IntentId::GamutCompress)
}

impl OutputTarget {
    #[must_use]
    pub const fn new(lane: DeliveryLane) -> Self {
        Self {
            lane,
            target_peak_nits: None,
            tone_intent: tone_default(),
            gamut_intent: gamut_default(),
        }
    }

    fn validate(self, reference: WorkingReference) -> Result<(), OpError> {
        let hlg = self.lane == DeliveryLane::YoutubeHlg;
        let min = if hlg { 400 } else { 50 };
        if let Some(peak) = self.target_peak_nits
            && !(min..=10_000).contains(&peak)
        {
            return Err(invalid(
                "target_peak_nits",
                peak.to_string(),
                if hlg { "400..=10000" } else { "50..=10000" },
            ));
        }
        self.tone_intent.validate(reference.peak_nits)?;
        self.gamut_intent.validate(reference.peak_nits)?;
        let inspection = self.lane == DeliveryLane::PreviewSdr;
        if self.tone_intent.id != IntentId::EetfToTarget
            && !(inspection && self.tone_intent.id == IntentId::HardClipInspect)
        {
            return Err(invalid(
                "tone_intent",
                format!("{:?}", self.tone_intent.id),
                "eetf_to_target or preview inspection",
            ));
        }
        if self.gamut_intent.id != IntentId::GamutCompress
            && !(inspection && self.gamut_intent.id == IntentId::HardClipInspect)
        {
            return Err(invalid(
                "gamut_intent",
                format!("{:?}", self.gamut_intent.id),
                "gamut_compress or preview inspection",
            ));
        }
        Ok(())
    }
}

impl Default for OutputTarget {
    fn default() -> Self {
        Self::new(DeliveryLane::PreviewSdr)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Insertion {
    #[default]
    AppearancePreserving,
    SceneMatching,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum SourceInterpretation {
    #[default]
    Auto,
    Explicit {
        transfer: ColorTransfer,
        primaries: ColorPrimaries,
        white: ColorWhitePoint,
        ref_white_nits: u32,
        ref_peak_nits: u32,
        #[serde(default = "version_one")]
        gamma_rule_version: u16,
        #[serde(default)]
        insertion: Insertion,
        input_intent: VersionedIntent,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolvedSource {
    pub description: ColorDescription,
    pub profile: ColorSourceProfile,
    pub profile_assumption: Option<ColorSourceProfileAssumption>,
    pub reference: WorkingReference,
    pub gamma: f32,
    pub locked: bool,
    pub reference_mismatch: bool,
    pub input_intent: VersionedIntent,
}

fn input_id(profile: ColorSourceProfile, space: WorkingSpace, insertion: Insertion) -> IntentId {
    use ColorSourceProfile::{HlgRec2020, PqRec2020, Rec709Video, SrgbFull};
    match (profile, space) {
        (Rec709Video | SrgbFull, WorkingSpace::Sdr709) | (HlgRec2020, WorkingSpace::Hdr2020) => {
            IntentId::None
        }
        (PqRec2020, WorkingSpace::Hdr2020) => IntentId::DisplayToScene,
        (PqRec2020 | HlgRec2020, WorkingSpace::Sdr709) => IntentId::EetfToTarget,
        (Rec709Video | SrgbFull, WorkingSpace::Hdr2020) => match insertion {
            Insertion::AppearancePreserving => IntentId::AppearancePreserving,
            Insertion::SceneMatching => IntentId::SceneMatching,
        },
    }
}

impl SourceInterpretation {
    fn settings(
        &self,
        project: WorkingReference,
    ) -> Result<(WorkingReference, Insertion, Option<VersionedIntent>), OpError> {
        match self {
            Self::Auto => Ok((project, Insertion::default(), None)),
            Self::Explicit {
                ref_white_nits,
                ref_peak_nits,
                gamma_rule_version,
                insertion,
                input_intent,
                transfer,
                primaries,
                white,
            } => {
                if *gamma_rule_version != 1 {
                    return Err(invalid(
                        "gamma_rule_version",
                        gamma_rule_version.to_string(),
                        "1",
                    ));
                }
                let reference = WorkingReference {
                    reference_white_nits: *ref_white_nits,
                    peak_nits: *ref_peak_nits,
                    ..project
                };
                reference.validate()?;
                input_intent.validate(reference.peak_nits)?;
                if *white != ColorWhitePoint::D65 {
                    return Err(invalid("white", format!("{white:?}"), "d65"));
                }
                let profile = match (primaries, transfer) {
                    (ColorPrimaries::Bt2020, ColorTransfer::Smpte2084) => {
                        ColorSourceProfile::PqRec2020
                    }
                    (ColorPrimaries::Bt2020, ColorTransfer::AribStdB67) => {
                        ColorSourceProfile::HlgRec2020
                    }
                    (ColorPrimaries::Bt709, ColorTransfer::Bt709 | ColorTransfer::Bt1886) => {
                        ColorSourceProfile::Rec709Video
                    }
                    (ColorPrimaries::Bt709 | ColorPrimaries::Srgb, ColorTransfer::Srgb) => {
                        ColorSourceProfile::SrgbFull
                    }
                    _ => {
                        return Err(invalid(
                            "profile",
                            format!("{primaries:?} / {transfer:?}"),
                            "a supported source profile",
                        ));
                    }
                };
                let expected = input_id(profile, project.space, *insertion);
                if input_intent.id != expected
                    || (*insertion == Insertion::SceneMatching
                        && expected != IntentId::SceneMatching)
                {
                    return Err(invalid(
                        "input_intent",
                        format!(
                            "{:?} for {profile:?} in {:?}",
                            input_intent.id, project.space
                        ),
                        "the matching source and working-space intent",
                    ));
                }
                Ok((reference, *insertion, Some(*input_intent)))
            }
        }
    }
}

// Serde's default map visitor overwrites duplicates. Read string keys here as
// well as in flattened project envelopes, which buffer the map before decoding.
pub(crate) fn unique_map<'de, D, K, V>(de: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: Ord + Deserialize<'de>,
    V: Deserialize<'de>,
{
    struct Unique<K, V>(std::marker::PhantomData<(K, V)>);
    impl<'de, K: Ord + Deserialize<'de>, V: Deserialize<'de>> de::Visitor<'de> for Unique<K, V> {
        type Value = BTreeMap<K, V>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a map of unique colour keys")
        }
        fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut values = BTreeMap::new();
            while let Some((key, value)) = map.next_entry()? {
                if values.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate colour key"));
                }
            }
            Ok(values)
        }
    }
    de.deserialize_map(Unique(std::marker::PhantomData))
}

fn sources<'de, D: Deserializer<'de>>(
    de: D,
) -> Result<BTreeMap<AssetId, SourceInterpretation>, D::Error> {
    unique_map::<_, String, _>(de)?
        .into_iter()
        .map(|(key, value)| {
            let id = key.parse::<u64>().map_err(de::Error::custom)?;
            if id.to_string() != key {
                return Err(de::Error::custom("noncanonical source id"));
            }
            Ok((AssetId(id), value))
        })
        .collect()
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ColorManagement {
    pub working_reference: WorkingReference,
    #[serde(deserialize_with = "sources")]
    // JSON object names are strings. The wire visitor enforces canonical asset IDs.
    #[schemars(with = "BTreeMap<String, SourceInterpretation>")]
    pub sources: BTreeMap<AssetId, SourceInterpretation>,
    #[serde(deserialize_with = "unique_map")]
    pub outputs: BTreeMap<DeliveryLane, OutputTarget>,
    pub preview: OutputTarget,
}

fn at_asset(error: OpError, id: AssetId) -> OpError {
    match error {
        OpError::InvalidColorManagement {
            field,
            observed,
            allowed,
            ..
        } => OpError::InvalidColorManagement {
            field,
            observed,
            allowed,
            asset: Some(id),
        },
        other => other,
    }
}

impl ColorManagement {
    /// The legacy decoder consumes probe values directly. Until the input
    /// adapter is available it cannot honour a lock or decode HDR light.
    #[must_use]
    pub fn requires_source_transform(&self, asset: &MediaAsset) -> bool {
        matches!(
            self.sources.get(&asset.id),
            Some(SourceInterpretation::Explicit { .. })
        ) || (asset.color_description.primaries == ColorPrimaries::Bt2020
            && self.resolve_source(asset).is_ok_and(|s| s.profile.is_hdr()))
    }

    pub(crate) fn is_default(&self) -> bool {
        self == &Self::default()
    }

    /// # Errors
    /// Refuses a lane that cannot be produced in this working space or has invalid intents.
    pub fn resolve_output(&self, lane: DeliveryLane) -> Result<OutputTarget, OpError> {
        let reference = self.working_reference;
        reference.validate()?;
        let target = if lane == DeliveryLane::PreviewSdr {
            self.preview
        } else {
            if reference.space.is_sdr() {
                return Err(invalid("outputs", format!("{lane:?}"), "HDR working space"));
            }
            self.outputs
                .get(&lane)
                .copied()
                .unwrap_or_else(|| OutputTarget::new(lane))
        };
        if target.lane != lane {
            return Err(invalid(
                "lane",
                format!("{:?}", target.lane),
                "the requested lane",
            ));
        }
        target.validate(reference)?;
        let peak = reference.peak_nits;
        Ok(OutputTarget {
            target_peak_nits: Some(target.target_peak_nits.unwrap_or(
                if lane == DeliveryLane::YoutubeHlg {
                    peak
                } else {
                    100
                },
            )),
            tone_intent: target.tone_intent.resolved(peak),
            ..target
        })
    }

    /// # Errors
    /// Refuses incompatible source metadata, reference levels or interpretation.
    pub fn resolve_source(&self, asset: &MediaAsset) -> Result<ResolvedSource, OpError> {
        self.resolve(asset).map_err(|e| at_asset(e, asset.id))
    }

    fn resolve(&self, asset: &MediaAsset) -> Result<ResolvedSource, OpError> {
        let interpretation = self
            .sources
            .get(&asset.id)
            .unwrap_or(&SourceInterpretation::Auto);
        let project = self.working_reference;
        project.validate()?;
        let (reference, insertion, intent) = interpretation.settings(project)?;
        let mut description = asset.color_description.clone();
        if let SourceInterpretation::Explicit {
            transfer,
            primaries,
            white,
            ..
        } = interpretation
        {
            description.transfer = transfer.clone();
            description.primaries = primaries.clone();
            description.white_point = white.clone();
        }
        let profile_assumption = normative_d65_assumption(&description);
        let profile = classify_source_with_assumption(&description, profile_assumption)
            .map_err(|e| invalid(e.field(), e.observed(), e.allowed_values()))?;
        let input_intent = intent
            .unwrap_or_else(|| VersionedIntent::new(input_id(profile, project.space, insertion)));
        Ok(ResolvedSource {
            description,
            profile,
            profile_assumption,
            reference,
            gamma: reference.gamma()?,
            locked: intent.is_some(),
            reference_mismatch: reference != project,
            input_intent: input_intent.resolved(reference.peak_nits),
        })
    }
}

impl ColorContext {
    #[must_use]
    pub fn hdr_rec2020() -> Self {
        let mut context = Self::sdr_rec709();
        context.management.working_reference.space = WorkingSpace::Hdr2020;
        context.working.primaries = ColorPrimaries::Bt2020;
        context
    }

    /// Validate the working reference, source interpretations and output targets.
    ///
    /// # Errors
    /// Returns the offending colour field and its supported values.
    pub fn validate_management(&self) -> Result<(), OpError> {
        let management = &self.management;
        let reference = management.working_reference;
        let expected = match reference.space {
            WorkingSpace::Sdr709 => Self::sdr_rec709(),
            WorkingSpace::Hdr2020 => Self::hdr_rec2020(),
        };
        if !crate::color::color_description_matches_managed(&self.working, &expected.working) {
            return Err(invalid(
                "working",
                format!("{:?}", self.working),
                "linear RGB, full range, float16, D65 and working-space primaries",
            ));
        }
        management.resolve_output(DeliveryLane::PreviewSdr)?;
        for &lane in management.outputs.keys() {
            if lane == DeliveryLane::PreviewSdr {
                return Err(invalid("outputs", "preview_sdr", "a delivery lane"));
            }
            management.resolve_output(lane)?;
        }
        for (&id, source) in &management.sources {
            source.settings(reference).map_err(|e| at_asset(e, id))?;
        }
        Ok(())
    }
}
