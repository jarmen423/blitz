// Copyright 2021 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Text shaping implementation using `harfrust`for shaping
//! and `icu` for text analysis.

use alloc::vec::Vec;
use core::ops::Range;
use parley_engine::shape::{CharCluster, Coverage};
use parley_engine::{Analysis, CharInfo, FontInstance, FontInstanceRef, ShapeOptions, Shaper};
use smallvec::SmallVec;

use super::layout::Layout;
use super::resolve::{ResolveContext, ResolvedStyle};
use super::style::{Brush, FontFeature};
use crate::inline_box::LayoutInlineBox;
use crate::util::{nearly_eq, nearly_zero};
use crate::{FontContext, FontData, Spacing};

use fontique::{self, Query, QueryFamily, QueryFont};
use parlance::{BidiLevel, GenericFamily, Tag};

/// If these font features are passed to the shaper, optional ligatures are not applied.
///
/// Required ligation such as is common in cursive scripts' fonts is still applied.
///
/// Following [CSS Text 3 § 7.2][css-letter-spacing], pass these features if you are going to apply
/// something like `letter-spacing`. Unfortunately, that specification doesn't say which font
/// features specifically should be disabled. Here, we disable the OpenType features for "common",
/// "discretionary" and "historic" ligatures as given by [CSS Fonts 4 § 6.4][css-fonts-ligatures].
///
/// As of writing, this list matches Gecko. Blink additionally disables contextual alternates
/// (`calt`), but that's perhaps not desirable: disabling contextual alternates potentially makes
/// text render wrong.
///
/// [css-letter-spacing]: https://www.w3.org/TR/css-text-3/#letter-spacing-property
/// [css-fonts-ligatures]: https://www.w3.org/TR/css-fonts-4/#font-variant-ligatures-prop
const OPTIONAL_LIGATURES_OFF: [FontFeature; 4] = [
    FontFeature::new(Tag::new(b"liga"), 0),
    FontFeature::new(Tag::new(b"clig"), 0),
    FontFeature::new(Tag::new(b"dlig"), 0),
    FontFeature::new(Tag::new(b"hlig"), 0),
];

pub(crate) fn shape_text<'a, B: Brush>(
    rcx: &'a ResolveContext,
    fcx: &'a mut FontContext,
    styles: &'a [ResolvedStyle<B>],
    inline_boxes: &[LayoutInlineBox],
    analysis: &Analysis,
    char_style_indices: &[u16],
    scx: &mut Shaper,
    text: &str,
    layout: &mut Layout<B>,
    style_features: &'a mut Vec<SmallVec<[FontFeature; 8]>>,
) {
    let scale = layout.data.scale;

    // Do nothing if there is no text or styles (there should always be a default style)
    if text.is_empty() || styles.is_empty() {
        // Empty text may still have out-of-flow boxes.
        for box_idx in 0..inline_boxes.len() {
            layout.data.push_out_of_flow_box(box_idx, BidiLevel::new(0));
        }
        return;
    }

    let mut fq = fcx.collection.query(&mut fcx.source_cache);

    let mut out_of_flow_box_iter = inline_boxes
        .iter()
        .filter(|b| !b.is_inline_object())
        .map(|b| &b.inline_box)
        .peekable();

    // Merge font features with letter-spacing ligature suppression.
    //
    // TODO: This copy is slightly unfortunate (though solvable). It's required currently,
    // because the iterator providing `ShapeOptions` has to provide a borrowed `&'a [FontFeature]`,
    // which cannot be tied to the lifetime of the call to `Iterator::next`. What we'd need is a
    // lending iterator (i.e., we probably just need to let `parley_engine` take some trait
    // providing the items).
    style_features.clear();
    style_features.extend(styles.iter().map(|style| {
        let style_features = rcx.features(style.font_features).unwrap_or(&[]);
        if !nearly_zero(style.letter_spacing) {
            // Later values override earlier values.
            OPTIONAL_LIGATURES_OFF
                .into_iter()
                .chain(style_features.iter().copied())
                .collect()
        } else {
            style_features.iter().copied().collect()
        }
    }));
    let style_features = &*style_features;

    // Split when shaping-relevant style properties change and at out-of-flow boxes.
    let items = {
        // TODO: we currently walk characters here, but we could instead just walk boundaries of
        // styles and inline boxes.
        let char_count = char_style_indices.len();

        // The first character of the item currently being built.
        let mut item_start_char = 0_usize;

        // Positioned at `item_start_char`, i.e., the first character not yet covered by an item.
        let mut chars = text.char_indices().enumerate().peekable();
        core::iter::from_fn(move || {
            if item_start_char == char_count {
                return None;
            }

            let item_style_index = char_style_indices[item_start_char];
            let item_style = &styles[usize::from(item_style_index)];

            // Items are at least one character long, therefore the item's own first character is
            // never a split point.
            chars.next();

            let char_end = loop {
                let Some(&(char_index, (byte_index, _))) = chars.peek() else {
                    // End of text.
                    break char_count;
                };

                // Split at inlines boxes, so each box falls on a shaping boundary.
                //
                // We loop because there may be multiple boxes at this index.
                let mut split = false;
                while let Some(inline_box) = out_of_flow_box_iter.peek() {
                    if inline_box.index < byte_index {
                        // Inline boxes *before* this index are popped (this occurs if the itemizer
                        // split a run and we were not called, such as at a bidi boundary).
                        out_of_flow_box_iter.next();
                    } else if inline_box.index == byte_index {
                        out_of_flow_box_iter.next();
                        split = true;
                    } else {
                        break;
                    }
                }

                if split {
                    break char_index;
                }

                let style_index = char_style_indices[char_index];
                if style_index != item_style_index {
                    let style = &styles[usize::from(style_index)];
                    split = !nearly_eq(style.font_size, item_style.font_size)
                        || style.locale != item_style.locale
                        || style.font_variations != item_style.font_variations
                        || style.font_features != item_style.font_features
                        || !nearly_eq(style.letter_spacing, item_style.letter_spacing)
                        || !nearly_eq(style.word_spacing, item_style.word_spacing);
                }

                if split {
                    break char_index;
                }

                chars.next();
            };

            item_start_char = char_end;
            Some(parley_engine::itemize::Item {
                char_end: char_end as u32,
                options: ShapeOptions {
                    language: item_style.locale,
                    font_size: item_style.font_size,
                    // TODO: Keep the logical font size in `ResolvedStyle` instead of
                    // dividing the scale back out.
                    point_size: item_style.font_size / scale,
                    features: &style_features[item_style_index as usize],
                    variations: rcx.variations(item_style.font_variations).unwrap_or(&[]),
                    // (known-future, wave 2)
                    whole_pixel_advances: crate::text_mode() == crate::TextMode::WholePixel,
                },
            })
        })
    };

    let font_selector = FontSelector::new(&mut fq, rcx, styles);

    scx.shape_text(
        text,
        analysis,
        char_style_indices,
        items,
        font_selector,
        false,
        &mut layout.data.shaped_text,
    );
    add_inline_room(styles, &mut layout.data.shaped_text);

    // Out-of-flow boxes are laid out as items of their own.
    let mut out_of_flow_box_iter = inline_boxes
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.is_inline_object())
        .map(|(box_idx, b)| (box_idx, &b.inline_box))
        .peekable();
    for shaped_run_idx in 0..layout.data.shaped_text.runs().len() {
        let shaped_run = &layout.data.shaped_text.runs()[shaped_run_idx];
        let run_text_byte_start = shaped_run.range.byte_range.start;
        let run_style_index = char_style_indices[shaped_run.range.char_range.start];
        let run_style = &styles[usize::from(run_style_index)];

        // Push out-of-flow boxes positioned before the start of this item.
        //
        // TODO: this gives the box the bidi level of the previous run. At direction boundaries it
        // puts the box on the wrong side, e.g. at the start of an RTL paragraph, or at the end of
        // an LTR one that ends in RTL text.
        let prev_bidi_level = if shaped_run_idx > 0 {
            layout.data.shaped_text.runs()[&shaped_run_idx - 1].bidi_level
        } else {
            BidiLevel::new(0)
        };
        while let Some((box_idx, inline_box)) = out_of_flow_box_iter.peek() {
            if inline_box.index <= run_text_byte_start {
                layout.data.push_out_of_flow_box(*box_idx, prev_bidi_level);
                out_of_flow_box_iter.next();
            } else {
                break;
            }
        }

        layout.data.process_shaped_run(
            shaped_run_idx,
            // TODO: should we get the *item's* style here?
            //
            // Using the run's style for word and letter spacing is probably correct (and in fact,
            // we probably shouldn't itemize on them; we should just ensure we don't ligate if
            // they're non-zero).
            run_style,
            Spacing::new(run_style.word_spacing, run_style.letter_spacing),
            char_style_indices,
        );
    }

    // Process any remaining inline boxes whose index is greater than the length of the text
    //
    // Give the box the same bidi level as the last text run (or else default to 0 if there is no
    // text run).
    let bidi_level = layout
        .data
        .shaped_text
        .runs()
        .last()
        .map(|r| r.bidi_level)
        .unwrap_or(BidiLevel::new(0));
    for (box_idx, _inline_box) in out_of_flow_box_iter {
        layout.data.push_out_of_flow_box(box_idx, bidi_level);
    }
}

/// The font to use if a font query doesn't return any font candidates at all.
#[derive(Debug)]
enum LastResortFont {
    Unresolved,
    Resolved(FontInstance),
    Unavailable,
}

struct FontSelector<'a, 'b, B: Brush> {
    query: &'b mut Query<'a>,
    fonts_id: Option<usize>,
    rcx: &'a ResolveContext,
    styles: &'a [ResolvedStyle<B>],
    style_index: u16,
    attrs: fontique::Attributes,

    /// Whether [`Self::query`] yields any font, cached.
    query_yields_font: Option<bool>,

    /// The font to use if [`Self::query`] doesn't return any font.
    last_resort_font: LastResortFont,

    /// known-future (wave 4): Chrome's system font fallback for the segment being shaped, on a collection that has it
    /// ([`Query::has_system_fallback`]: fontconfig); `None` elsewhere, where the fallback families of
    /// [`Query::set_fallbacks`] are used, as before.
    system_fallback: Option<SystemFallback>,
}

/// known-future (wave 4): the locale Chrome falls back for when the text has no `lang` (its default locale, en-US in
/// the reference renderer: headless Chrome under `LANG=C.UTF-8`).
const CHROME_DEFAULT_LOCALE: &str = "en-US";

/// known-future (wave 4): Chrome's system font fallback on Linux for the clusters of one segment, which `select_font`
/// draws from.
///
/// Before the segment's clusters are shaped, each run of them that Chrome shapes with one fallback iterator (one font
/// stack and attributes, emoji apart) is looked at as a whole: its clusters no font of its `font-family` has are the
/// holes, and [`fontique::chrome_fallback_fonts`] gives the system fonts Chrome falls back to for them, by a hint
/// character at a time (fontconfig's first font for the text's locale that has it: [`Query::system_fallback_font`]),
/// with the last-resort font after them when it gave up. A cluster is then drawn in the first font, of its stack and
/// then those, that has it all, else in its stack's first font (a `.notdef` glyph where it lacks the character).
///
/// So a run of Chinese text with no CJK font on the machine (`同一个面板`) is all `.notdef` boxes, as in Chrome, though
/// the system has a font with `一` (Noto Traditional Nushu) and one with `、` (Noto Sans Mongolian): the hint is `同`,
/// which no font has. The fallback families of [`Query::set_fallbacks`] (fontconfig's best font for the script, a Han
/// font, the system's sans-serif fonts) were looked through for each character on its own, which drew `一` and `、` in
/// those fonts, and their tall line metrics (Mongolian's ascent and descent are 1.75 em) made the line taller.
#[derive(Default)]
struct SystemFallback {
    /// The segment's clusters, in order (inline objects left out).
    clusters: Vec<PlanCluster>,
    /// The characters of the clusters no font of their stack has (the others have none here).
    chars: Vec<fontique::FallbackHint>,
    /// The fallback fonts of each run of clusters Chrome shapes with one fallback iterator.
    runs: Vec<SmallVec<[(fontique::FamilyId, Option<usize>); 2]>>,
    /// The run whose fonts the query's fallback fonts are (`None`: none).
    current_run: Option<usize>,
    /// The cluster `select_font` was last asked about.
    cursor: usize,
}

struct PlanCluster {
    /// The cluster's first byte in the text.
    start: u32,
    /// The font stack and attributes of the cluster (`None` for an emoji cluster, which Chrome shapes apart, with the
    /// emoji font).
    key: Option<(usize, fontique::Attributes)>,
    /// Whether a font of the stack has the whole cluster.
    covered: bool,
    /// Its characters in [`SystemFallback::chars`].
    chars: Range<usize>,
    /// Its run in [`SystemFallback::runs`] (`None` for a run that needs no fallback).
    run: Option<usize>,
}

impl<'a, 'b, B: Brush> FontSelector<'a, 'b, B> {
    /// Construct a new `FontSelector`.
    ///
    /// If `query` ends up not returning a font for a query, the `last_resort_font` is returned
    /// instead.
    fn new(
        query: &'b mut Query<'a>,
        rcx: &'a ResolveContext,
        styles: &'a [ResolvedStyle<B>],
    ) -> Self {
        let attrs = fontique::Attributes::default();
        let system_fallback = query
            .has_system_fallback()
            .then(SystemFallback::default);

        Self {
            query,
            fonts_id: None,
            rcx,
            styles,
            style_index: 0,
            attrs,
            query_yields_font: None,
            last_resort_font: LastResortFont::Unresolved,
            system_fallback,
        }
    }

    /// known-future (wave 4): the font stack and attributes of a style (what makes a run of text one run for Chrome's
    /// font fallback).
    fn font_key(&self, style_index: u16) -> (usize, fontique::Attributes) {
        let style = &self.styles[style_index as usize];
        (
            style.font_family.id(),
            fontique::Attributes {
                width: style.font_width,
                weight: style.font_weight,
                style: style.font_style,
            },
        )
    }

    /// known-future (wave 4): the fallback fonts Chrome's system fallback finds for the run of `clusters` (see
    /// [`SystemFallback`]), in the order it finds them, with the last-resort font after them when it gave up.
    fn run_fallback_fonts(
        &mut self,
        plan: &SystemFallback,
        clusters: Range<usize>,
        locale: &str,
    ) -> SmallVec<[(fontique::FamilyId, Option<usize>); 2]> {
        let holes: SmallVec<[&[fontique::FallbackHint]; 16]> = clusters
            .filter(|&i| !plan.clusters[i].covered)
            .map(|i| &plan.chars[plan.clusters[i].chars.clone()])
            .collect();
        let query = &mut *self.query;
        let (found, gave_up) = fontique::chrome_fallback_fonts(
            &holes,
            |hint| {
                let (family, index) = query.system_fallback_font(hint, locale)?;
                Some(((family, index), query.fallback_font(family, index)))
            },
            |font: &Option<QueryFont>, ch| {
                font.as_ref()
                    .and_then(QueryFont::charmap)
                    .and_then(|charmap| charmap.map(ch))
                    .is_some_and(|glyph| glyph != 0)
            },
        );
        let mut fonts: SmallVec<[(fontique::FamilyId, Option<usize>); 2]> = found
            .into_iter()
            .map(|(family, index)| (family, Some(index)))
            .collect();
        if gave_up {
            // FontCache::GetLastResortFallbackFont
            if let Some(last) = self.query.system_generic_first(GenericFamily::SansSerif)
                && !fonts.iter().any(|&(family, _)| family == last)
            {
                fonts.push((last, None));
            }
        }
        fonts
    }

    /// Sets the query's families (with the emoji family for an emoji cluster) and attributes to the style's.
    fn apply_style(&mut self, style_index: u16, is_emoji: bool) {
        if style_index != self.style_index || is_emoji || self.fonts_id.is_none() {
            self.style_index = style_index;
            let style = &self.styles[style_index as usize];

            let fonts_id = style.font_family.id();
            let fonts = self.rcx.stack(style.font_family).unwrap_or(&[]);
            let fonts = fonts.iter().copied().map(QueryFamily::Id);
            if is_emoji {
                use core::iter::once;
                let emoji_family = QueryFamily::Generic(GenericFamily::Emoji);
                self.query.set_families(fonts.chain(once(emoji_family)));
                self.fonts_id = None;
                self.query_yields_font = None;
            } else if self.fonts_id != Some(fonts_id) {
                self.query.set_families(fonts);
                self.fonts_id = Some(fonts_id);
                self.query_yields_font = None;
            }

            let attrs = fontique::Attributes {
                width: style.font_width,
                weight: style.font_weight,
                style: style.font_style,
            };
            if self.attrs != attrs {
                self.query.set_attributes(attrs);
                self.attrs = attrs;
                self.query_yields_font = None;
            }
        }
    }
}

impl<'a, 'b, B: Brush> parley_engine::FontSelector for FontSelector<'a, 'b, B> {
    fn begin_segment(
        &mut self,
        segment: &parley_engine::itemize::Segment,
        options: &ShapeOptions<'_>,
    ) {
        if let Some(plan) = self.system_fallback.as_mut() {
            // (known-future, wave 4) the fallback fonts are set run by run, by `select_font`
            plan.clusters.clear();
            plan.chars.clear();
            plan.runs.clear();
            plan.current_run = None;
            plan.cursor = 0;
            self.query.set_fallback_fonts(core::iter::empty());
        } else {
            self.query.set_fallbacks(fontique::FallbackKey::new(
                segment.script,
                options.language.as_ref(),
            ));
        }
        self.query_yields_font = None;
    }

    fn wants_plan(&self) -> bool {
        self.system_fallback.is_some()
    }

    fn plan_cluster(
        &mut self,
        _segment: &parley_engine::itemize::Segment,
        _options: &ShapeOptions<'_>,
        cluster: &mut CharCluster,
        infos: &[CharInfo],
    ) {
        if self.system_fallback.is_none() {
            return;
        }
        let style_index = cluster.style_index();
        let is_emoji = cluster.is_emoji();
        let key = (!is_emoji).then(|| self.font_key(style_index));
        // whether a font of the cluster's `font-family` has all of it (Blink's font group fonts)
        let mut covered = true;
        if !is_emoji {
            self.apply_style(style_index, false);
            covered = false;
            self.query.family_matches_with(|font| {
                let Some(charmap) = font.charmap() else {
                    return fontique::QueryStatus::Continue;
                };
                let coverage = cluster.calculate_coverage(|ch| {
                    font.stands_for(ch as u32) && charmap.map(ch).is_some_and(|g| g != 0)
                });
                if coverage.is_complete() {
                    covered = true;
                    fontique::QueryStatus::Stop
                } else {
                    fontique::QueryStatus::Continue
                }
            });
        }
        let Some(plan) = self.system_fallback.as_mut() else {
            return;
        };
        // (only a cluster no font of its stack has is a hint for the system's fallback)
        let first = plan.chars.len();
        if !covered {
            for (c, info) in cluster.chars().iter().zip(infos) {
                plan.chars.push(fontique::FallbackHint::new(
                    c.ch,
                    info.script_tag(),
                    c.contributes_to_shaping,
                ));
            }
        }
        plan.clusters.push(PlanCluster {
            start: cluster.range().start,
            key,
            covered,
            chars: first..plan.chars.len(),
            run: None,
        });
    }

    fn end_plan(&mut self, _segment: &parley_engine::itemize::Segment, options: &ShapeOptions<'_>) {
        let Some(mut plan) = self.system_fallback.take() else {
            return;
        };
        let locale = options
            .language
            .as_ref()
            .map_or(CHROME_DEFAULT_LOCALE, |language| language.as_str());
        // a run: consecutive clusters of one font stack and attributes (an emoji cluster ends one)
        let mut start = 0;
        while start < plan.clusters.len() {
            let key = plan.clusters[start].key;
            let mut end = start + 1;
            while end < plan.clusters.len() && plan.clusters[end].key == key {
                end += 1;
            }
            if let Some((_, attrs)) = key
                && plan.clusters[start..end].iter().any(|c| !c.covered)
            {
                // (the attributes of the run, for the synthesis of the fonts loaded to see what they have)
                if self.attrs != attrs {
                    self.query.set_attributes(attrs);
                    self.attrs = attrs;
                    self.query_yields_font = None;
                }
                let fonts = self.run_fallback_fonts(&plan, start..end, locale);
                let run = plan.runs.len();
                plan.runs.push(fonts);
                for cluster in &mut plan.clusters[start..end] {
                    cluster.run = Some(run);
                }
            }
            start = end;
        }
        self.system_fallback = Some(plan);
    }

    fn select_font(
        &mut self,
        _segment: &parley_engine::itemize::Segment,
        _options: &ShapeOptions<'_>,
        cluster: &mut CharCluster,
    ) -> Option<FontInstanceRef<'_>> {
        let style_index = cluster.style_index();
        let is_emoji = cluster.is_emoji();
        self.apply_style(style_index, is_emoji);

        // known-future (wave 4): after the fonts of the cluster's `font-family`, the fallback fonts Chrome's system
        // fallback found for the run the cluster is in (none for an emoji cluster)
        if let Some(plan) = self.system_fallback.as_mut() {
            let start = cluster.range().start;
            while plan.cursor < plan.clusters.len() && plan.clusters[plan.cursor].start < start {
                plan.cursor += 1;
            }
            let run = plan
                .clusters
                .get(plan.cursor)
                .filter(|c| c.start == start && !is_emoji)
                .and_then(|c| c.run);
            if run != plan.current_run {
                plan.current_run = run;
                let fonts = run.map(|run| plan.runs[run].clone()).unwrap_or_default();
                self.query.set_fallback_fonts(fonts);
                self.query_yields_font = None;
            }
        }

        // Fall back to the last-resort font if the query doesn't yield a font (with a charmap) at
        // all. This is checked before the actual query below due to lifetime issues. While this is
        // not *too* expensive, once the new borrow checker (Polonius) is stable, we could remove
        // this check and do the last-resort scan after the failed query:
        // <https://blog.rust-lang.org/2026/08/04/enabling-polonius-alpha-on-nightly/>.
        let query = &mut *self.query;
        let query_yields_font = *self.query_yields_font.get_or_insert_with(|| {
            let mut yields_font = false;
            query.matches_with(|font| {
                if font.charmap().is_some() {
                    yields_font = true;
                    fontique::QueryStatus::Stop
                } else {
                    fontique::QueryStatus::Continue
                }
            });
            yields_font
        });
        if !query_yields_font {
            if matches!(self.last_resort_font, LastResortFont::Unresolved) {
                if let Some(font) = any_font(self.query) {
                    self.last_resort_font = LastResortFont::Resolved(FontInstance {
                        font: FontData {
                            data: font.blob,
                            index: font.index,
                        },
                        synthesis: font.synthesis,
                    });
                } else {
                    self.last_resort_font = LastResortFont::Unavailable;
                }

                self.fonts_id = None;
            }

            return if let LastResortFont::Resolved(ref font) = self.last_resort_font {
                Some(font.as_ref())
            } else {
                None
            };
        }

        let mut selected_font = None;
        let mut best_coverage = Coverage::NONE;

        self.query.matches_with(|font| {
            let Some(charmap) = font.charmap() else {
                return fontique::QueryStatus::Continue;
            };

            let coverage = cluster.calculate_coverage(|ch| {
                // (known-future, wave 2) a face with a `unicode-range` draws the characters in it alone
                font.stands_for(ch as u32)
                    && charmap
                        .map(ch)
                        .map(|g| {
                            // Any non-zero value indicates the existence of a glyph.
                            g != 0
                        })
                        .unwrap_or_default()
            });
            if coverage > best_coverage {
                selected_font = Some(font);
                best_coverage = coverage;

                if coverage.is_complete() {
                    fontique::QueryStatus::Stop
                } else {
                    fontique::QueryStatus::Continue
                }
            } else {
                if selected_font.is_none() {
                    selected_font = Some(font);
                }
                fontique::QueryStatus::Continue
            }
        });

        selected_font.map(|font| FontInstanceRef {
            data: &font.blob,
            index: font.index,
            synthesis: &font.synthesis,
        })
    }
}

/// Just query for any generic family's font from the font collection.
///
/// This sets generic families on `query`, so callers need to make sure to set families back again.
/// This returns `None` if it doesn't find any fonts, but note this only checks generic families.
///
/// This can be used to have a font at hand for shaping, in case more sophisticated font querying
/// returns no fonts.
fn any_font(query: &mut Query<'_>) -> Option<QueryFont> {
    let mut found = None;

    // Try the system's generic text families.
    //
    // At this point, the font itself doesn't really matter: we mostly just need any font to work
    // with. This has a cost, as it extends our query's candidate font families with all the generic
    // families registered on the system. A better future may be to allow users to register some
    // last resort in `fontique`, or pass it directly to `parley`.
    query.set_families([
        QueryFamily::Generic(GenericFamily::SansSerif),
        QueryFamily::Generic(GenericFamily::Serif),
        QueryFamily::Generic(GenericFamily::Monospace),
    ]);
    query.matches_with(
        #[inline]
        |font: &QueryFont| {
            found = Some(font.clone());
            fontique::QueryStatus::Stop
        },
    );

    found
}

/// known-future (outside round 4): the room CSS gives an inline element's inline-start and inline-end
/// margin, border and padding in its line (CSS 2.1 10.8 and 8.6: they take horizontal space where the
/// element's first and last box fragments begin and end). Blink lays it out so; the shaped text had none,
/// so a padded or bordered span's text sat where its neighbours did and its box was painted over them.
/// Each span with room gives it to the shaped cluster of the first character of its text (before) and of
/// the last (after), counting the characters of its descendant spans, so breaking, glyph positions and
/// alignment see it. Left-to-right text only (a right-to-left run is left as it was). A layout with no
/// such span is not touched.
fn add_inline_room<B: Brush>(styles: &[ResolvedStyle<B>], shaped: &mut parley_engine::ShapedText) {
    if !styles
        .iter()
        .any(|s| s.inline_start_room != 0. || s.inline_end_room != 0.)
    {
        return;
    }
    // the first and last character of each span with room (its own text and its descendants')
    let mut first = alloc::vec![u32::MAX; styles.len()];
    let mut last = alloc::vec![0u32; styles.len()];
    for (ci, c) in shaped.characters().iter().enumerate() {
        let mut s = usize::from(c.style_index);
        loop {
            let st = &styles[s];
            if st.inline_start_room != 0. || st.inline_end_room != 0. {
                first[s] = first[s].min(ci as u32);
                last[s] = last[s].max(ci as u32);
            }
            let p = usize::from(st.parent);
            if s == 0 || p >= s {
                break;
            }
            s = p;
        }
    }
    let mut room: alloc::vec::Vec<(u32, f32, f32)> = alloc::vec::Vec::new();
    for (s, st) in styles.iter().enumerate() {
        if first[s] == u32::MAX {
            continue;
        }
        let clusters = shaped.shaped_clusters();
        let at = |ch: u32| clusters.partition_point(|c| c.chars_range().end <= ch) as u32;
        if st.inline_start_room != 0. {
            room.push((at(first[s]), st.inline_start_room, 0.));
        }
        if st.inline_end_room != 0. {
            room.push((at(last[s]), 0., st.inline_end_room));
        }
    }
    let rtl: alloc::vec::Vec<(Range<u32>, bool)> = shaped
        .runs()
        .iter()
        .map(|r| (r.shaped_clusters_range.clone(), r.bidi_level.is_rtl()))
        .collect();
    for (ci, before, after) in room {
        if (ci as usize) >= shaped.shaped_clusters().len() {
            continue;
        }
        if rtl.iter().any(|(r, is_rtl)| *is_rtl && r.contains(&ci)) {
            continue;
        }
        shaped.add_cluster_room(ci, before, after);
    }
}
