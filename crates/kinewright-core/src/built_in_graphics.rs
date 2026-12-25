//! Ready-made animated graphics, drawn from titles and solids.
//!
//! A built-in graphic is a function of the project's frame size, its frame rate
//! and the words and colours filled in. It returns an ordinary composite shot
//! with named template fields, so nothing downstream knows it was not made by
//! hand. The same request always gives the same shot.
//!
//! Each design lays itself out for the shape of the frame. Text keeps inside a
//! safe area, which on a portrait frame also stays clear of the bottom fifth
//! and the right edge, where phone apps draw their controls.

mod designs;
mod stage;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{CompositeId, CompositeShot, Rational, SolidColor, TemplateFields, TimeCode};

/// One of the graphics that come with the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BuiltInGraphic {
    LowerThird,
    TitleCard,
    EndCard,
    Callout,
    BigStatistic,
    PlayerComparison,
}

/// The words or the colour of one field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphicValue {
    Text(String),
    Color(SolidColor),
}

/// One named thing a person can change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphicField {
    pub name: String,
    pub value: GraphicValue,
}

/// A graphic laid out for one frame size, at its default length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltGraphic {
    /// The layer of field `n`, counted from 0, is clip `n + 1`. A field left
    /// blank has no layer, and is not in the shot's template fields.
    pub shot: CompositeShot,
    /// Fields whose text had to be drawn smaller than reads well to fit its
    /// place. None of the text is cut off.
    pub tight_text: Vec<String>,
}

impl BuiltInGraphic {
    pub const ALL: [Self; 6] = [
        Self::LowerThird,
        Self::TitleCard,
        Self::EndCard,
        Self::Callout,
        Self::BigStatistic,
        Self::PlayerComparison,
    ];

    /// The name used in saved requests and by agents.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::LowerThird => "lower_third",
            Self::TitleCard => "title_card",
            Self::EndCard => "end_card",
            Self::Callout => "callout",
            Self::BigStatistic => "big_statistic",
            Self::PlayerComparison => "player_comparison",
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::LowerThird => "Lower third",
            Self::TitleCard => "Title card",
            Self::EndCard => "End card",
            Self::Callout => "Callout",
            Self::BigStatistic => "Big statistic",
            Self::PlayerComparison => "Player comparison",
        }
    }

    /// What the graphic is for, in one line.
    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::LowerThird => "Who is talking, over the picture",
            Self::TitleCard => "A full-screen opening title",
            Self::EndCard => "A full-screen sign-off",
            Self::Callout => "A label that points at a detail",
            Self::BigStatistic => "One number and what it means",
            Self::PlayerComparison => "Two players, side by side",
        }
    }

    /// Whether the graphic hides the picture under it.
    #[must_use]
    pub const fn fills_the_frame(self) -> bool {
        matches!(
            self,
            Self::TitleCard | Self::EndCard | Self::PlayerComparison
        )
    }

    /// What can be filled in, in form order, with the values it starts with.
    #[must_use]
    pub fn fields(self) -> Vec<GraphicField> {
        designs::fields(self)
    }

    /// Lay the graphic out for a project of this frame size and rate.
    ///
    /// `fields` are this graphic's own [`fields`](Self::fields) with other
    /// values in them. Text is sized to its place, and long text goes onto more
    /// lines where the design has room for them. Blank text leaves its layer
    /// out, and a comparison closes up over a blank row.
    ///
    /// # Errors
    /// Returns why the graphic cannot be made, such as a frame too small for
    /// text or fields that belong to another graphic.
    pub fn build(
        self,
        size: (u32, u32),
        fps: Rational,
        fields: &[GraphicField],
    ) -> Result<BuiltGraphic, String> {
        let expected = self.fields();
        let same = expected.len() == fields.len()
            && expected.iter().zip(fields).all(|(expected, given)| {
                expected.name == given.name
                    && matches!(expected.value, GraphicValue::Text(_))
                        == matches!(given.value, GraphicValue::Text(_))
            });
        if !same {
            return Err(format!("These fields do not belong to “{}”.", self.name()));
        }
        let mut stage = stage::Stage::new(size, fps, self.length_ms(), fields)?;
        designs::draw(self, &mut stage);
        let finished = stage.finish()?;
        Ok(BuiltGraphic {
            shot: CompositeShot {
                id: CompositeId(1),
                name: self.name().to_owned(),
                tracks: finished.tracks,
                markers: Vec::new(),
                audio_mix: crate::AudioMix::default(),
                fps,
                resolution: size,
                duration: TimeCode(finished.length),
                template_fields: TemplateFields::Selected(finished.template_fields),
            },
            tight_text: finished.tight_text,
        })
    }

    const fn length_ms(self) -> i64 {
        match self {
            Self::TitleCard | Self::Callout => 4_000,
            Self::LowerThird | Self::BigStatistic => 5_000,
            Self::EndCard => 6_000,
            Self::PlayerComparison => 8_000,
        }
    }
}

#[cfg(test)]
mod tests;
