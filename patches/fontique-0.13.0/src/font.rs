// Copyright 2024 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Model for a font.

use crate::CharmapIndex;

use super::source::{SourceInfo, SourceKind};
use super::{Blob, source_cache::SourceCache};
use crate::{FontStyle, FontWeight, FontWidth};
use core::fmt;
use read_fonts::{FontRef, TableProvider as _, types::Tag};
use smallvec::SmallVec;

type AxisVec = SmallVec<[AxisInfo; 1]>;

/// Representation of a single font in a family.
#[derive(Clone, Debug)]
pub struct FontInfo {
    source: SourceInfo,
    index: u32,
    width: FontWidth,
    style: FontStyle,
    weight: FontWeight,
    /// known-future (outside round 5): the upper end of an `@font-face` `font-weight` range (`400 800`), whose
    /// lower end is `weight`; None for a single weight
    weight_max: Option<FontWeight>,
    /// known-future (outside round 5): registered from a CSS `@font-face` rule (FontInfoOverride::css_face)
    css_face: bool,
    /// known-future (wave 2): the `unicode-range` of the face's `@font-face` rule, as inclusive ranges of
    /// code points; `None` for a face that stands for every character it has a glyph for
    unicode_ranges: Option<alloc::sync::Arc<[(u32, u32)]>>,
    /// known-future (wave 2): where the face's `@font-face` rule comes among the others (later rules have
    /// larger numbers; 0 for a face that no rule declares)
    css_order: u128,
    axes: AxisVec,
    attr_axes: u8,
    charmap_index: CharmapIndex,
}

impl FontInfo {
    /// Creates a new font object from the given source and index.
    pub fn from_source(source: SourceInfo, index: u32) -> Option<Self> {
        match &source.kind {
            #[cfg(feature = "std")]
            SourceKind::Path(path) => {
                let file = std::fs::File::open(&**path).ok()?;
                let mapped = unsafe { memmap2::Mmap::map(&file).ok()? };
                let font = FontRef::from_index(&mapped, index).ok()?;
                Self::from_font_ref(&font, source.clone(), index)
            }
            SourceKind::Memory(memory) => {
                let font = FontRef::from_index(memory.as_ref(), index).ok()?;
                Self::from_font_ref(&font, source.clone(), index)
            }
        }
    }

    /// Returns an object describing how to locate the data containing this
    /// font.
    pub fn source(&self) -> &SourceInfo {
        &self.source
    }

    /// Returns the index of the font in a collection.
    pub fn index(&self) -> u32 {
        self.index
    }

    /// Attempts to load the font, optionally from a source cache.
    pub fn load(&self, source_cache: Option<&mut SourceCache>) -> Option<Blob<u8>> {
        if let Some(source_cache) = source_cache {
            source_cache.get(&self.source)
        } else {
            match &self.source.kind {
                SourceKind::Memory(blob) => Some(blob.clone()),
                #[cfg(feature = "std")]
                SourceKind::Path(path) => super::source_cache::load_blob(path),
            }
        }
    }

    /// Returns the visual width of the font-- a relative change from the normal
    /// aspect ratio, typically in the range `0.5` to `2.0`.
    pub fn width(&self) -> FontWidth {
        self.width
    }

    /// Returns the visual style or 'slope' of the font.
    pub fn style(&self) -> FontStyle {
        self.style
    }

    /// Returns the visual weight class of the font, typically on a scale
    /// from `1.0` to `1000.0`.
    pub fn weight(&self) -> FontWeight {
        self.weight
    }

    /// known-future (outside round 5): the upper end of the face's `@font-face` weight range, when it has one
    pub fn weight_max(&self) -> Option<FontWeight> {
        self.weight_max
    }

    /// known-future (wave 2): the `unicode-range` of the face's `@font-face` rule (inclusive ranges of code
    /// points), when it has one: the face is used for those characters alone
    pub fn unicode_ranges(&self) -> Option<&alloc::sync::Arc<[(u32, u32)]>> {
        self.unicode_ranges.as_ref()
    }

    /// known-future (wave 2): where the face's `@font-face` rule comes among the others (0: no rule)
    pub fn css_order(&self) -> u128 {
        self.css_order
    }

    /// Returns synthesis suggestions for this font with the given attributes.
    pub fn synthesis(&self, width: FontWidth, style: FontStyle, weight: FontWeight) -> Synthesis {
        self.synthesis_with(width, style, weight, false)
    }

    /// known-future (outside round 5): [`Self::synthesis`] for a font that a query reached among its fallback
    /// families (`fallback`), whose bold Chrome fakes by another rule than a named font's (below)
    pub fn synthesis_with(
        &self,
        width: FontWidth,
        style: FontStyle,
        weight: FontWeight,
        fallback: bool,
    ) -> Synthesis {
        let mut synth = Synthesis::default();
        let mut len = 0_usize;
        // known-future (outside round 5): Chrome's synthetic bold, measured (tools/checks/pages/o5/synthetic_bold.html):
        // - a CSS @font-face face is faked bold when 600 or more is asked and its declared weight (the upper end of a
        //   range) is under 600 (Blink CSSSegmentedFontFace), and is drawn at the asked weight clamped to its declared
        //   weight or range (a variable face declared 400 asked at 700: wght 400, faked bold);
        // - a font reached by fallback for a character no font of the stack holds is faked bold when 600 or more is
        //   asked and it is not bold itself (under 700; Blink FontCache::PlatformFallbackFontForCharacter on Linux);
        // - a font named directly keeps fontique's rule (more than its weight + 200), which is Chrome's too.
        let asked = weight.value();
        let css_hi = self.weight_max.unwrap_or(self.weight).value();
        let fake_bold = if self.css_face {
            Some(asked >= 600.0 && css_hi < 600.0)
        } else if fallback && !self.has_weight_axis() {
            Some(asked >= 600.0 && self.weight.value() < 700.0)
        } else {
            None
        };
        // A variable font is shaped at its axis defaults unless we set the axes,
        // and those defaults don't need to match the font's declared attributes.
        //
        // Imagine a caller requests weight 400, but the `wght` axis defaults to
        // 100. Unless we synthesize `wght=400`, shaping will use weight 100. So,
        // when the axis default and requested weight are not the same, synthesize
        // the requested weight for correct shaping.
        //
        // The font's declared attributes and the axis defaults can differ when:
        // 1. A `FontInfoOverride` overrides the width, style, or weight.
        // 2. A non-conformant font specifies different values in its OS/2 and `fvar` tables.
        //      - See: <https://learn.microsoft.com/en-us/typography/opentype/spec/dvaraxistag_wght#additional-information>
        if let Some(width_axis) = self.axes.iter().find(|axis| axis.tag == Tag::new(b"wdth"))
            && width_axis.default != width.percentage()
        {
            synth.vars[len] = (Tag::new(b"wdth"), width.percentage());
            len += 1;
        }
        // known-future (outside round 5): a face declared with a weight range is drawn at the weight asked, clamped to
        // that range, as Chrome does (a single declared weight keeps fontique's behaviour)
        let weight = match (self.weight_max, self.css_face) {
            (Some(hi), _) => FontWeight::new(weight.value().clamp(self.weight.value(), hi.value())),
            (None, true) => self.weight,
            (None, false) => weight,
        };
        if let Some(weight_axis) = self.axes.iter().find(|axis| axis.tag == Tag::new(b"wght")) {
            if weight_axis.default != weight.value() {
                synth.vars[len] = (Tag::new(b"wght"), weight.value());
                len += 1;
            }
        } else if fake_bold.is_none() && weight.value() > self.weight_max.unwrap_or(self.weight).value() + 200.0 {
            synth.embolden = true;
        }
        if fake_bold == Some(true) {
            synth.embolden = true;
        }
        // A positive `slnt` slants counter-clockwise, whereas positive CSS obliques slant
        // clockwise. Hence, we need to negate angles for `slnt`.
        match style {
            FontStyle::Normal => {}
            FontStyle::Italic => {
                if self.has_italic_axis() {
                    synth.vars[len] = (Tag::new(b"ital"), 1.0);
                    len += 1;
                } else if self.has_slant_axis() {
                    synth.vars[len] = (Tag::new(b"slnt"), -14.0);
                    len += 1;
                } else if self.style == FontStyle::Normal {
                    synth.skew = 14;
                }
            }
            FontStyle::Oblique(angle) => {
                let degrees = angle.unwrap_or(14.0);
                if self.has_slant_axis() {
                    synth.vars[len] = (Tag::new(b"slnt"), -degrees);
                    len += 1;
                } else if self.has_italic_axis() && degrees > 0. {
                    synth.vars[len] = (Tag::new(b"ital"), 1.0);
                    len += 1;
                } else if self.style == FontStyle::Normal {
                    synth.skew = degrees as i8;
                }
            }
        }
        synth.len = len as u8;
        synth
    }

    /// Returns the variation [axes] for the font.
    ///
    /// [axes]: crate::AxisInfo
    pub fn axes(&self) -> &[AxisInfo] {
        &self.axes
    }

    /// Returns `true` if the font has a `wght` [axis].
    ///
    /// This is a quicker check than scanning the [axes].
    ///
    /// [axes]: Self::axes
    /// [axis]: crate::AxisInfo
    pub fn has_weight_axis(&self) -> bool {
        self.attr_axes & WEIGHT_AXIS != 0
    }

    /// Returns `true` if the font has a `wdth` [axis].
    ///
    /// This is a quicker check than scanning the [axes].
    ///
    /// [axes]: Self::axes
    /// [axis]: crate::AxisInfo
    pub fn has_width_axis(&self) -> bool {
        self.attr_axes & WIDTH_AXIS != 0
    }

    /// Returns `true` if the font has a `slnt` [axis].
    ///
    /// This is a quicker check than scanning the [axes].
    ///
    /// [axes]: Self::axes
    /// [axis]: crate::AxisInfo
    pub fn has_slant_axis(&self) -> bool {
        self.attr_axes & SLANT_AXIS != 0
    }

    /// Returns `true` if the font has an `ital` [axis].
    ///
    /// This is a quicker check than scanning the [axes].
    ///
    /// [axes]: Self::axes
    /// [axis]: crate::AxisInfo
    pub fn has_italic_axis(&self) -> bool {
        self.attr_axes & ITALIC_AXIS != 0
    }

    /// Returns `true` if the font as an `opsz` [axis].
    ///
    /// This is a quicker check than scanning the [axes].
    ///
    /// [axes]: Self::axes
    /// [axis]: crate::AxisInfo
    pub fn has_optical_size_axis(&self) -> bool {
        self.attr_axes & OPTICAL_SIZE_AXIS != 0
    }

    /// Returns the index used for constructing a [Charmap] for this font.
    ///
    /// [Charmap]: crate::Charmap
    pub fn charmap_index(&self) -> CharmapIndex {
        self.charmap_index
    }
}

impl FontInfo {
    pub(crate) fn from_font_ref(
        font: &FontRef<'_>,
        source: SourceInfo,
        index: u32,
    ) -> Option<Self> {
        // It's probably not useful to retain fonts that don't have
        // a valid cmap so just bail here if we fail.
        let charmap_index = CharmapIndex::new(font)?;
        let (width, style, weight) = read_attributes(font);
        let (axes, attr_axes) = if let Ok(fvar_axes) = font.fvar().and_then(|fvar| fvar.axes()) {
            let mut axes = SmallVec::<[AxisInfo; 1]>::with_capacity(fvar_axes.len());
            let mut attrs_axes = 0_u8;
            for fvar_axis in fvar_axes {
                let axis = AxisInfo {
                    tag: fvar_axis.axis_tag(),
                    min: fvar_axis.min_value().to_f32(),
                    max: fvar_axis.max_value().to_f32(),
                    default: fvar_axis.default_value().to_f32(),
                };
                axes.push(axis);
                match &axis.tag.to_be_bytes() {
                    b"wght" => attrs_axes |= WEIGHT_AXIS,
                    b"wdth" => attrs_axes |= WIDTH_AXIS,
                    b"slnt" => attrs_axes |= SLANT_AXIS,
                    b"ital" => attrs_axes |= ITALIC_AXIS,
                    b"opsz" => attrs_axes |= OPTICAL_SIZE_AXIS,
                    _ => {}
                }
            }
            (axes, attrs_axes)
        } else {
            (SmallVec::default(), 0)
        };
        Some(Self {
            source,
            index,
            width,
            style,
            weight,
            weight_max: None,
            css_face: false,
            unicode_ranges: None,
            css_order: 0,
            axes,
            attr_axes,
            charmap_index,
        })
    }

    #[allow(unused)]
    pub(crate) fn maybe_override_attributes(
        &mut self,
        width: FontWidth,
        style: FontStyle,
        weight: FontWeight,
    ) {
        if self.width == FontWidth::default() {
            self.width = width;
        }
        if self.style == FontStyle::default() {
            self.style = style;
        }
        if self.weight == FontWeight::default() {
            self.weight = weight;
        }
    }

    pub(crate) fn apply_override(&mut self, info_override: &FontInfoOverride<'_>) {
        if let Some(width) = info_override.width {
            self.width = width;
        }
        if let Some(style) = info_override.style {
            self.style = style;
        }
        if let Some(weight) = info_override.weight {
            self.weight = weight;
        }
        if let Some(hi) = info_override.weight_max {
            self.weight_max = (hi.value() > self.weight.value()).then_some(hi);
        }
        self.css_face |= info_override.css_face;
        if let Some(ranges) = info_override.unicode_ranges {
            self.unicode_ranges = Some(ranges.into());
        }
        if let Some(order) = info_override.css_order {
            self.css_order = order;
        }
        if let Some(axes) = info_override.axes {
            // This is O(n^2) but no font should have enough axes for that to
            // matter (read-fonts does the same thing)
            for (tag, value) in axes {
                if let Some(axis) = self.axes.iter_mut().find(|axis| axis.tag == *tag) {
                    axis.default = *value;
                }
            }
        }
    }
}

const WEIGHT_AXIS: u8 = 0x01;
const WIDTH_AXIS: u8 = 0x02;
const SLANT_AXIS: u8 = 0x04;
const ITALIC_AXIS: u8 = 0x08;
const OPTICAL_SIZE_AXIS: u8 = 0x10;

/// An axis of variation for a variable font.
///
/// Instances of this can be obtained from [`FontInfo::axes`].
///
/// These give the [`Tag`] and range of valid values for a given font
/// variation. In `parley`, these values are used to create a
/// `FontVariation`.
///
/// OpenType defines some common axes:
///
/// * [Italic](https://fonts.google.com/knowledge/glossary/italic_axis) or `ital`
/// * [Optical Size](https://fonts.google.com/knowledge/glossary/optical_size_axis) or `opsz`
/// * [Slant](https://fonts.google.com/knowledge/glossary/slant_axis) or `slnt`
/// * [FontWeight](https://fonts.google.com/knowledge/glossary/weight_axis) or `wght`
/// * [Width](https://fonts.google.com/knowledge/glossary/width_axis) or `wdth`
///
/// For a broader explanation of this, see
/// [Axis in Variable Fonts](https://fonts.google.com/knowledge/glossary/axis_in_variable_fonts)
/// from Google Fonts.
#[derive(Copy, Clone, Default, Debug)]
pub struct AxisInfo {
    /// The tag that identifies the axis.
    pub tag: Tag,
    /// The inclusive minimum value of the axis.
    pub min: f32,
    /// The inclusive maximum value of the axis.
    pub max: f32,
    /// The default value of the axis.
    pub default: f32,
}

/// Suggestions for synthesizing a set of font attributes for a given
/// font.
///
/// Instances of this can be obtained from [`FontInfo::synthesis`]
/// as well as [`QueryFont::synthesis`].
///
/// [`QueryFont::synthesis`]: crate::QueryFont::synthesis
#[derive(Copy, Clone, Default, PartialEq)]
pub struct Synthesis {
    vars: [(Tag, f32); 3],
    len: u8,
    embolden: bool,
    skew: i8,
}

impl Synthesis {
    /// Returns `true` if any synthesis suggestions are available.
    pub fn any(&self) -> bool {
        self.len != 0 || self.embolden || self.skew != 0
    }

    /// Returns the variation settings that should be applied to match the
    /// requested attributes.
    ///
    /// When using `parley`, these can be used to create `FontVariation`
    /// settings.
    pub fn variation_settings(&self) -> &[(Tag, f32)] {
        &self.vars[..self.len as usize]
    }

    /// Returns `true` if the scaler should apply a faux bold.
    pub fn embolden(&self) -> bool {
        self.embolden
    }

    /// Returns a skew angle for faux italic/oblique, if requested.
    pub fn skew(&self) -> Option<f32> {
        if self.skew != 0 {
            Some(self.skew as f32)
        } else {
            None
        }
    }
}

#[allow(clippy::missing_fields_in_debug)]
impl fmt::Debug for Synthesis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Synthesis")
            .field("vars", &self.variation_settings())
            .field("embolden", &self.embolden)
            .field("skew", &self.skew)
            .finish()
    }
}

fn read_attributes(font: &FontRef<'_>) -> (FontWidth, FontStyle, FontWeight) {
    use read_fonts::{
        TableProvider,
        tables::{
            head::{Head, MacStyle},
            os2::{Os2, SelectionFlags},
            post::Post,
        },
    };

    fn width_from_width_class(width_class: u16) -> FontWidth {
        FontWidth::from_ratio(match width_class {
            0..=1 => 0.5,
            2 => 0.625,
            3 => 0.75,
            4 => 0.875,
            5 => 1.0,
            6 => 1.125,
            7 => 1.25,
            8 => 1.5,
            _ => 2.0,
        })
    }

    fn from_os2_post(os2: Os2<'_>, post: Option<Post<'_>>) -> (FontWidth, FontStyle, FontWeight) {
        let width = width_from_width_class(os2.us_width_class());
        // Bits 1 and 9 of the fsSelection field signify italic and
        // oblique, respectively.
        // See: <https://learn.microsoft.com/en-us/typography/opentype/spec/os2#fsselection>
        let fs_selection = os2.fs_selection();
        let style = if fs_selection.contains(SelectionFlags::ITALIC) {
            FontStyle::Italic
        } else if fs_selection.contains(SelectionFlags::OBLIQUE) {
            // A positive `italicAngle` slants counter-clockwise, whereas positive CSS obliques
            // slant clockwise. Hence, we need to negate the angle.
            let angle = post.map(|post| -post.italic_angle().to_f64() as f32);
            FontStyle::Oblique(angle)
        } else {
            FontStyle::Normal
        };
        // The usFontWeightClass field is specified with a 1-1000 range, but
        // we don't clamp here because variable fonts could potentially
        // have a value outside of that range.
        // See <https://learn.microsoft.com/en-us/typography/opentype/spec/os2#usweightclass>
        let weight = FontWeight::new(os2.us_weight_class() as f32);
        (width, style, weight)
    }

    fn from_head(head: Head<'_>) -> (FontWidth, FontStyle, FontWeight) {
        let mac_style = head.mac_style();
        let style = if mac_style.contains(MacStyle::ITALIC) {
            FontStyle::Italic
        } else {
            FontStyle::default()
        };
        let weight = if mac_style.contains(MacStyle::BOLD) {
            FontWeight::BOLD
        } else {
            FontWeight::default()
        };
        (FontWidth::default(), style, weight)
    }

    if let Ok(os2) = font.os2() {
        // Prefer values from the OS/2 table if it exists. We also use
        // the post table to extract the angle for oblique styles.
        from_os2_post(os2, font.post().ok())
    } else if let Ok(head) = font.head() {
        // Otherwise, fall back to the macStyle field of the head table.
        from_head(head)
    } else {
        (
            FontWidth::default(),
            FontStyle::Normal,
            FontWeight::default(),
        )
    }
}

/// Helper for specifying aspects of a font's metadata to be overridden when the
/// font is registered. Helpful when implementing a `@font-face`-like API, which
/// allows those defining the fonts to specify certain font properties manually.
#[derive(Copy, Clone, Debug, Default)]
pub struct FontInfoOverride<'a> {
    /// Font family name to be used instead of the one specified in the font
    /// itself.
    pub family_name: Option<&'a str>,
    /// Font width to be used instead of the one specified in the font itself.
    pub width: Option<FontWidth>,
    /// Font's visual style / "slope" to be used instead of the one specified in
    /// the font itself.
    pub style: Option<FontStyle>,
    /// Font weight to be used instead of the one specified in the font itself.
    pub weight: Option<FontWeight>,
    /// known-future (outside round 5): the upper end of an `@font-face` `font-weight` range whose lower end is
    /// `weight`: the face is matched by the whole range and drawn at the weight asked within it.
    pub weight_max: Option<FontWeight>,
    /// known-future (outside round 5): the font comes from a CSS `@font-face` rule, whose weight Chrome draws and
    /// fakes by the rule's descriptors (FontInfo::synthesis_with)
    pub css_face: bool,
    /// known-future (wave 2): the `unicode-range` descriptor of the `@font-face` rule the font comes from, as
    /// inclusive ranges of code points. The face is then one of the faces that together make the family's face of
    /// that weight, style and width, and is used for the characters in its range alone (CSS Fonts 4, 4.5).
    pub unicode_ranges: Option<&'a [(u32, u32)]>,
    /// known-future (wave 2): where the `@font-face` rule comes among the others, later rules having larger
    /// numbers. Of the faces that could draw a character, the one declared last is used (CSS Fonts 4, 5.2: "in
    /// reverse order of @font-face rule definition").
    pub css_order: Option<u128>,
    /// Default values for the font's variation axes. Axes not included within
    /// the font will be ignored.
    pub axes: Option<&'a [(Tag, f32)]>,
}

#[cfg(test)]
mod tests {
    use alloc::sync::Arc;

    use super::*;
    use crate::SourceId;

    const ROBOTO: &[u8] =
        include_bytes!("../../parley_dev/assets/fonts/roboto_fonts/Roboto-Regular.ttf");
    const ROBOTO_FLEX: &[u8] =
        include_bytes!("../../parley_dev/assets/fonts/roboto_fonts/RobotoFlex-VariableFont.ttf");

    fn font_info(data: &[u8]) -> FontInfo {
        let source = SourceInfo::new(
            SourceId::new(),
            SourceKind::Memory(Blob::new(Arc::new(data.to_vec()))),
        );
        FontInfo::from_source(source, 0).unwrap()
    }

    #[test]
    fn variable_weight_synthesis_uses_axis_default() {
        let mut font = font_info(ROBOTO_FLEX);
        let axes = [(Tag::new(b"wght"), FontWeight::THIN.value())];
        font.apply_override(&FontInfoOverride {
            axes: Some(&axes),
            ..Default::default()
        });

        // Model a face whose declared weight is 400 but whose `wght` axis
        // defaults to 100.
        assert_eq!(font.weight(), FontWeight::NORMAL);
        assert_eq!(
            font.axes()
                .iter()
                .find(|axis| axis.tag == Tag::new(b"wght"))
                .unwrap()
                .default,
            FontWeight::THIN.value()
        );

        let synthesis = font.synthesis(font.width(), font.style(), FontWeight::NORMAL);
        assert_eq!(
            synthesis.variation_settings(),
            &[(Tag::new(b"wght"), FontWeight::NORMAL.value())]
        );
        assert!(!synthesis.embolden());

        let synthesis = font.synthesis(font.width(), font.style(), FontWeight::THIN);
        assert!(!synthesis.any());
    }

    #[test]
    fn static_weight_synthesis_requires_more_than_200_weight_increase() {
        let font = font_info(ROBOTO);

        let synthesis = font.synthesis(
            font.width(),
            font.style(),
            FontWeight::new(font.weight().value() + 1.0),
        );
        assert!(!synthesis.any());

        let synthesis = font.synthesis(
            font.width(),
            font.style(),
            FontWeight::new(font.weight().value() + 201.0),
        );
        assert!(synthesis.embolden());
        assert!(synthesis.variation_settings().is_empty());
    }
}
