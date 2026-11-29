// Copyright 2024 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Query support.

use crate::{Charmap, CharmapIndex};

use super::super::{Collection, SourceCache, matching::match_fonts};

use alloc::vec::Vec;
use parlance::Script;
use smallvec::SmallVec;

use super::{
    super::{Attributes, Blob, FallbackKey, FamilyId, FamilyInfo, GenericFamily, Synthesis},
    Inner,
};

#[derive(Clone, Default)]
pub(super) struct QueryState {
    families: Vec<CachedFamily>,
    fallback_families: Vec<CachedFamily>,
}

impl QueryState {
    fn clear(&mut self) {
        self.families.clear();
        self.fallback_families.clear();
    }
}

/// State for font selection.
///
/// Instances of this can be obtained from [`Collection::query`].
pub struct Query<'a> {
    collection: &'a mut Inner,
    state: &'a mut QueryState,
    source_cache: &'a mut SourceCache,
    attributes: Attributes,
    fallbacks: Option<FallbackKey>,
}

impl<'a> Query<'a> {
    pub(super) fn new(collection: &'a mut Collection, source_cache: &'a mut SourceCache) -> Self {
        collection.query_state.clear();
        Self {
            collection: &mut collection.inner,
            state: &mut collection.query_state,
            source_cache,
            attributes: Attributes::default(),
            fallbacks: None,
        }
    }

    /// Sets the ordered sequence of families to match against.
    pub fn set_families<'f, I>(&mut self, families: I)
    where
        I: IntoIterator,
        I::Item: Into<QueryFamily<'f>>,
    {
        self.state.families.clear();
        for family in families {
            let family = family.into();
            match family {
                QueryFamily::Named(name) => {
                    if let Some(id) = self.collection.family_id(name) {
                        self.state.families.push(CachedFamily::new(id));
                    }
                }
                QueryFamily::Id(id) => {
                    self.state.families.push(CachedFamily::new(id));
                }
                QueryFamily::Generic(generic) => {
                    for id in self.collection.generic_families(generic) {
                        self.state.families.push(CachedFamily::new(id));
                    }
                }
            }
        }
    }

    /// Sets the primary attributes to match against.
    pub fn set_attributes(&mut self, attributes: Attributes) {
        if self.attributes != attributes {
            for family in &mut self.state.families {
                family.clear_fonts();
            }
            for family in &mut self.state.fallback_families {
                family.clear_fonts();
            }
            self.attributes = attributes;
        }
    }

    /// Sets the script and locale for fallback fonts.
    pub fn set_fallbacks(&mut self, key: impl Into<FallbackKey>) {
        let key = key.into();
        if self.fallbacks != Some(key) {
            self.state.fallback_families.clear();
            self.state.fallback_families.extend(
                self.collection
                    .fallback_families(key)
                    .map(CachedFamily::new),
            );
            // HACK: always add a Han font to the fallback list to capture
            // punctuation in the common script
            // See <https://github.com/linebender/parley/issues/597>
            self.state.fallback_families.extend(
                self.collection
                    .fallback_families(FallbackKey::new(Script::from_bytes(*b"Hani"), None))
                    .map(CachedFamily::new),
            );
            // known-future (outside round 5): with Chrome's generics, the system's sans-serif families after them
            let tail = self.collection.system_fallback_tail();
            self.state.fallback_families.extend(tail.into_iter().map(CachedFamily::new));
            self.fallbacks = Some(key);
        }
    }

    /// known-future (wave 4): whether [`Self::system_fallback_font`] asks the system (fontconfig) as Chrome on Linux
    /// does. When it does not (another platform, or a collection without system fonts), it finds nothing, and the
    /// fallback families of [`Self::set_fallbacks`] are the way to fall back.
    pub fn has_system_fallback(&self) -> bool {
        self.collection.has_system_char_fallback()
    }

    /// known-future (wave 4): the font Chrome on Linux falls back to for a character that none of the fonts a run's
    /// `font-family` names has, for the text's locale (its BCP 47 tag, as Chrome passes it to fontconfig: `zh-CN`):
    /// the first font fontconfig sorts for that locale whose character set holds the character (Chrome's
    /// `gfx::GetFallbackFontForChar`). A family, and the index in it of the very font found (Chrome draws with that
    /// font, not with the family's face for the text's weight and style). `None` when no system font has the
    /// character, or without [`Self::has_system_fallback`].
    ///
    /// Chrome asks this once per *hint* character of what a run's fonts leave undrawn, not per character (Blink's
    /// `FontFallbackIterator`); see parley's `FontSelector`.
    pub fn system_fallback_font(&mut self, ch: char, locale: &str) -> Option<(FamilyId, usize)> {
        self.collection.system_char_fallback(ch, locale)
    }

    /// known-future (wave 4): the system's own first family for a generic family (fontconfig's choice for it, as
    /// Chrome's last-resort font comes from it), even where the collection replaced the generic family's families.
    pub fn system_generic_first(&self, generic: GenericFamily) -> Option<FamilyId> {
        self.collection.system_generic_first(generic)
    }

    /// known-future (wave 4): replaces the fallback families with these, in this order, as Chrome's system fallback
    /// chose them for a run (see [`Self::system_fallback_font`]): a family with the index of one of its fonts is that
    /// font alone; a family with `None` is its face for the attributes, as for [`Self::set_families`]. Fonts reached
    /// here are fallback fonts (Chrome's rule for faking bold applies). A later [`Self::set_fallbacks`] replaces them.
    pub fn set_fallback_fonts(&mut self, fonts: impl IntoIterator<Item = (FamilyId, Option<usize>)>) {
        self.state.fallback_families.clear();
        self.state
            .fallback_families
            .extend(fonts.into_iter().map(|(id, index)| CachedFamily {
                pinned: index,
                ..CachedFamily::new(id)
            }));
        self.fallbacks = None;
    }

    /// known-future (wave 4): the font of `family` at `index` (one of [`Self::system_fallback_font`]'s), loaded with
    /// default attributes so fallback planning can inspect its charmap without mutating query attributes; `None` if it
    /// cannot be loaded.
    pub fn fallback_font(&mut self, family: FamilyId, index: usize) -> Option<QueryFont> {
        let info = self.collection.family(family)?;
        let mut slot = Entry::Vacant;
        load_font_at(
            &info,
            index,
            Attributes::default(),
            &mut slot,
            self.source_cache,
            true,
        )
        .cloned()
    }

    /// Invokes the given callback with all fonts that match the current
    /// settings.
    ///
    /// Return [`QueryStatus::Stop`] to end iterating over the matching
    /// fonts or [`QueryStatus::Continue`] to continue iterating.
    pub fn matches_with<'q>(&'q mut self, f: impl FnMut(&'q QueryFont) -> QueryStatus) {
        self.matches_impl(true, f);
    }

    /// known-future (wave 4): [`Self::matches_with`] over the families of [`Self::set_families`] alone, not the
    /// fallback families.
    pub fn family_matches_with<'q>(&'q mut self, f: impl FnMut(&'q QueryFont) -> QueryStatus) {
        self.matches_impl(false, f);
    }

    fn matches_impl<'q>(
        &'q mut self,
        with_fallbacks: bool,
        mut f: impl FnMut(&'q QueryFont) -> QueryStatus,
    ) {
        let n_families = self.state.families.len();
        let n_fallbacks = if with_fallbacks {
            self.state.fallback_families.len()
        } else {
            0
        };
        for (k, family) in self
            .state
            .families
            .iter_mut()
            .chain(self.state.fallback_families.iter_mut().take(n_fallbacks))
            .enumerate()
        {
            // known-future (outside round 5): a fallback family's fonts are faked bold by Chrome's fallback rule
            let fallback = k >= n_families;
            match &mut family.family {
                Entry::Error => continue,
                Entry::Ok(..) => {}
                status @ Entry::Vacant => {
                    if let Some(info) = self.collection.family(family.id) {
                        *status = Entry::Ok(info);
                    } else {
                        *status = Entry::Error;
                        continue;
                    }
                }
            }
            let Entry::Ok(family_info) = &family.family else {
                continue;
            };
            // known-future (wave 4): a font chosen by Chrome's system fallback is that font alone
            if let Some(index) = family.pinned {
                if let Some(font) = load_font_at(
                    family_info,
                    index,
                    self.attributes,
                    &mut family.default,
                    self.source_cache,
                    fallback,
                ) && f(font) == QueryStatus::Stop
                {
                    return;
                }
                continue;
            }
            let bucket = load_bucket(
                family_info,
                self.attributes,
                &mut family.best,
                self.source_cache,
                fallback,
            );
            let mut yielded_default = false;
            for font in bucket {
                if font.family.1 == family_info.default_font_index() {
                    yielded_default = true;
                }
                if f(font) == QueryStatus::Stop {
                    return;
                }
            }
            if yielded_default {
                continue;
            }
            if let Some(font) = load_font(
                family_info,
                self.attributes,
                &mut family.default,
                self.source_cache,
                fallback,
            ) && f(font) == QueryStatus::Stop
            {
                return;
            }
        }
    }

    /// Returns the [first available font] for the current settings: the first
    /// font that [`matches_with`](Self::matches_with) would yield, if any.
    ///
    /// As CSS requires, a font whose `unicode-range` does not include U+0020
    /// SPACE is passed over (known-future, wave 2).
    ///
    /// [first available font]: https://drafts.csswg.org/css-fonts-4/#first-available-font
    pub fn first_available_font(&mut self) -> Option<QueryFont> {
        let mut found = None;
        self.matches_with(|font| {
            if !font.stands_for(0x20) {
                return QueryStatus::Continue;
            }
            found = Some(font.clone());
            QueryStatus::Stop
        });
        found
    }
}

impl Drop for Query<'_> {
    fn drop(&mut self) {
        self.state.clear();
    }
}

/// Determines whether a font query operation will continue.
///
/// See [`Query::matches_with`].
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum QueryStatus {
    /// Query should continue with the next font.
    Continue,
    /// Query should stop.
    Stop,
}

/// Family descriptor for a font query.
///
/// This allows [`Query::set_families`] to
/// take a variety of family types.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub enum QueryFamily<'a> {
    /// A named font family.
    Named(&'a str),
    /// An identifier for a font family.
    Id(FamilyId),
    /// A generic font family.
    Generic(GenericFamily),
}

impl<'a> From<&'a str> for QueryFamily<'a> {
    fn from(value: &'a str) -> Self {
        Self::Named(value)
    }
}

impl From<FamilyId> for QueryFamily<'static> {
    fn from(value: FamilyId) -> Self {
        Self::Id(value)
    }
}

impl From<GenericFamily> for QueryFamily<'static> {
    fn from(value: GenericFamily) -> Self {
        Self::Generic(value)
    }
}

/// Candidate font generated by a [`Query`].
#[derive(Clone, Debug)]
pub struct QueryFont {
    /// Family identifier and index of the font in the family font list.
    pub family: (FamilyId, usize),
    /// Blob containing the font data.
    pub blob: Blob<u8>,
    /// Index of a font in a font collection (`ttc`) file.
    pub index: u32,
    /// Synthesis suggestions for this font based on the requested attributes.
    pub synthesis: Synthesis,
    /// Data used for constructing a character map for this font.
    pub charmap_index: CharmapIndex,
    /// known-future (wave 2): the `unicode-range` of the `@font-face` rule the font comes from (inclusive ranges
    /// of code points), when it has one. See [`Self::stands_for`].
    pub unicode_ranges: Option<alloc::sync::Arc<[(u32, u32)]>>,
}

impl QueryFont {
    /// known-future (wave 2): whether the font may be used for the character at all: it has no `unicode-range`,
    /// or the character is in it. A face is not used for a character outside its range even where it has a glyph
    /// for it (CSS Fonts 4, 4.5).
    pub fn stands_for(&self, ch: u32) -> bool {
        match &self.unicode_ranges {
            Some(ranges) => ranges.iter().any(|(start, end)| *start <= ch && ch <= *end),
            None => true,
        }
    }

    /// Attempts to construct a [Charmap] for this font.
    pub fn charmap(&self) -> Option<Charmap<'_>> {
        self.charmap_index.charmap(self.blob.as_ref())
    }
}

/// Loads every font in `family` matching `attributes` (all coverage variants of the best match).
fn load_bucket<'a>(
    family: &FamilyInfo,
    attributes: Attributes,
    bucket: &'a mut Entry<SmallVec<[QueryFont; 1]>>,
    source_cache: &mut SourceCache,
    fallback: bool,
) -> &'a [QueryFont] {
    match bucket {
        Entry::Error => &[],
        Entry::Ok(fonts) => fonts,
        status @ Entry::Vacant => {
            *status = Entry::Error;
            let indices = match_fonts(
                family.fonts(),
                attributes.width,
                attributes.style,
                attributes.weight,
                true,
            );
            let mut fonts: SmallVec<[QueryFont; 1]> = SmallVec::new();
            for index in indices {
                let Some(font_info) = family.fonts().get(index) else {
                    continue;
                };
                let Some(blob) = font_info.load(Some(source_cache)) else {
                    continue;
                };
                fonts.push(QueryFont {
                    family: (family.id(), index),
                    blob: blob.clone(),
                    index: font_info.index(),
                    synthesis: font_info.synthesis_with(
                        attributes.width,
                        attributes.style,
                        attributes.weight,
                        fallback,
                    ),
                    charmap_index: font_info.charmap_index(),
                    unicode_ranges: font_info.unicode_ranges().cloned(),
                });
            }
            if fonts.is_empty() {
                return &[];
            }
            *status = Entry::Ok(fonts);
            let Entry::Ok(fonts) = status else {
                unreachable!()
            };
            fonts
        }
    }
}

fn load_font<'a>(
    family: &FamilyInfo,
    attributes: Attributes,
    font: &'a mut Entry<QueryFont>,
    source_cache: &mut SourceCache,
    fallback: bool,
) -> Option<&'a QueryFont> {
    load_font_at(
        family,
        family.default_font_index(),
        attributes,
        font,
        source_cache,
        fallback,
    )
}

/// The font of `family` at `family_index` (known-future, wave 4: [`load_font`] for any of the family's fonts).
fn load_font_at<'a>(
    family: &FamilyInfo,
    family_index: usize,
    attributes: Attributes,
    font: &'a mut Entry<QueryFont>,
    source_cache: &mut SourceCache,
    fallback: bool,
) -> Option<&'a QueryFont> {
    match font {
        Entry::Error => None,
        Entry::Ok(font) => Some(font),
        status @ Entry::Vacant => {
            // Set to error in case we fail. This simplifies
            // the following code.
            *status = Entry::Error;
            let font_info = family.fonts().get(family_index)?;
            let blob = font_info.load(Some(source_cache))?;
            let blob_index = font_info.index();
            let synthesis = font_info.synthesis_with(
                attributes.width,
                attributes.style,
                attributes.weight,
                fallback,
            );
            *status = Entry::Ok(QueryFont {
                family: (family.id(), family_index),
                blob,
                index: blob_index,
                synthesis,
                charmap_index: font_info.charmap_index(),
                unicode_ranges: font_info.unicode_ranges().cloned(),
            });
            if let Entry::Ok(font) = status {
                Some(font)
            } else {
                None
            }
        }
    }
}

#[derive(Clone)]
struct CachedFamily {
    id: FamilyId,
    family: Entry<FamilyInfo>,
    best: Entry<SmallVec<[QueryFont; 1]>>,
    default: Entry<QueryFont>,
    /// known-future (wave 4): the index of the one font of the family to use (in `default`), for a font found by
    /// Chrome's system fallback (see [`Query::set_fallback_fonts`])
    pinned: Option<usize>,
}

impl CachedFamily {
    fn new(id: FamilyId) -> Self {
        Self {
            id,
            family: Entry::Vacant,
            best: Entry::Vacant,
            default: Entry::Vacant,
            pinned: None,
        }
    }

    fn clear_fonts(&mut self) {
        self.best = Entry::Vacant;
        self.default = Entry::Vacant;
    }
}

#[derive(Clone)]
enum Entry<T> {
    Ok(T),
    Vacant,
    Error,
}
