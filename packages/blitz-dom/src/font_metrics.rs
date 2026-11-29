use std::sync::{Arc, Mutex};

use crate::stylo_to_parley;
use app_units::Au;
use parley::{FontContext, FontVariation};
use skrifa::MetadataProvider as _;
use skrifa::charmap::Charmap;
use style::properties::style_structs::Font as FontStyles;
use style::{
    device::servo::FontMetricsProvider,
    font_metrics::FontMetrics,
    values::computed::{CSSPixelLength, font::QueryFontMetricsFlags},
};

/// Query fontique for the fonts matching `font_styles` (family list and attributes).
fn query_for_font_styles<'a>(
    font_ctx: &'a mut FontContext,
    font_styles: &'a FontStyles,
) -> parley::fontique::Query<'a> {
    use parley::fontique::Attributes;

    let mut query = font_ctx.collection.query(&mut font_ctx.source_cache);
    let families = &font_styles.font_family.families;
    let fallback = stylo_to_parley::fallback_font_family(families);
    query.set_families(
        families
            .iter()
            .map(stylo_to_parley::query_font_family)
            .chain(fallback.map(parley::fontique::QueryFamily::Generic)),
    );
    query.set_attributes(Attributes {
        width: stylo_to_parley::font_width(font_styles.font_width),
        weight: stylo_to_parley::font_weight(font_styles.font_weight),
        style: stylo_to_parley::font_style(font_styles.font_style),
    });
    query
}

#[derive(Clone)]
pub(crate) struct BlitzFontMetricsProvider {
    pub(crate) font_ctx: Arc<Mutex<FontContext>>,
}

impl core::fmt::Debug for BlitzFontMetricsProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BlitzFontMetricsProvider")
    }
}

impl FontMetricsProvider for BlitzFontMetricsProvider {
    fn query_font_metrics(
        &self,
        _vertical: bool,
        font_styles: &FontStyles,
        font_size: CSSPixelLength,
        _flags: QueryFontMetricsFlags,
    ) -> FontMetrics {
        use parley::fontique::{Query, QueryFont, QueryStatus};
        use skrifa::instance::{LocationRef, Size};
        use skrifa::metrics::{GlyphMetrics, Metrics};

        // Lock font_ctx. Explicit reborrow required for borrow checker.
        let mut font_ctx = self.font_ctx.lock().unwrap();
        let font_ctx = &mut *font_ctx;

        // Query fontique for the font that matches the font styles
        let mut query = query_for_font_styles(font_ctx, font_styles);
        // let fb_script = crate::swash_convert::script_to_fontique(script);
        // let fb_language = locale.and_then(crate::swash_convert::locale_to_fontique);
        // query.set_fallbacks(fontique::FallbackKey::new(fb_script, fb_language.as_ref()));

        let variations = stylo_to_parley::font_variations(font_styles, font_size.px());
        // let features = self.rcx.features(style.font_features).unwrap_or(&[]);

        // fn name_of(font_ref: &skrifa::FontRef) -> String {
        //     use skrifa::string::StringId;
        //     font_ref
        //         .localized_strings(StringId::POSTSCRIPT_NAME)
        //         .english_or_first()
        //         .unwrap()
        //         .chars()
        //         .collect()
        // }

        fn find_font_for(query: &mut Query, ch: char) -> Option<QueryFont> {
            let mut font = None;
            query.matches_with(|q_font: &QueryFont| {
                use skrifa::MetadataProvider;

                let Ok(font_ref) = skrifa::FontRef::from_index(q_font.blob.as_ref(), q_font.index)
                else {
                    return QueryStatus::Continue;
                };

                let charmap = font_ref.charmap();
                if charmap.map(ch).is_some() {
                    font = Some(q_font.clone());
                    QueryStatus::Stop
                } else {
                    QueryStatus::Continue
                }
            });
            font
        }

        /// Scales the advance the same way as Parley's shaped glyph advances (font units × size / upem)
        /// rather than with skrifa's FreeType-compatible fixed-point scale, so that `ch`/`ic`
        /// lengths exactly match the width of the corresponding laid-out text.
        fn advance_of(
            query: &mut Query,
            ch: char,
            font_size: f32,
            variations: &[FontVariation],
        ) -> Option<f32> {
            let font = find_font_for(query, ch)?;
            let font_ref = skrifa::FontRef::from_index(font.blob.as_ref(), font.index).ok()?;
            let location = font_ref.axes().location(
                variations
                    .iter()
                    .map(|v| (skrifa::Tag::from_be_bytes(v.tag.to_bytes()), v.value)),
            );
            let location_ref = LocationRef::from(&location);
            let upem = Metrics::new(&font_ref, Size::unscaled(), location_ref).units_per_em;
            if upem == 0 {
                return None;
            }
            let glyph_metrics = GlyphMetrics::new(&font_ref, Size::unscaled(), location_ref);
            let char_map = Charmap::new(&font_ref);
            let glyph_id = char_map.map(ch)?;
            let advance = glyph_metrics.advance_width(glyph_id)?;
            Some(advance * (font_size / upem as f32))
        }

        fn metrics_of(
            query: &mut Query,
            ch: char,
            font_size: Size,
            variations: &[FontVariation],
        ) -> Option<(f32, Option<f32>, Option<f32>)> {
            let font = find_font_for(query, ch)?;
            let font_ref = skrifa::FontRef::from_index(font.blob.as_ref(), font.index).ok()?;
            let location = font_ref.axes().location(
                variations
                    .iter()
                    .map(|v| (skrifa::Tag::from_be_bytes(v.tag.to_bytes()), v.value)),
            );
            let location_ref = LocationRef::from(&location);
            let metrics = Metrics::new(&font_ref, font_size, location_ref);
            Some((metrics.ascent, metrics.x_height, metrics.cap_height))
        }

        let zero_advance = advance_of(&mut query, '0', font_size.px(), &variations);
        let ic_advance = advance_of(&mut query, '\u{6C34}', font_size.px(), &variations);
        let (ascent, x_height, cap_height) =
            metrics_of(&mut query, ' ', Size::new(font_size.px()), &variations)
                .unwrap_or((0.0, None, None));

        FontMetrics {
            ascent: CSSPixelLength::new(ascent),
            x_height: x_height.filter(|xh| *xh != 0.0).map(CSSPixelLength::new),
            cap_height: cap_height.map(CSSPixelLength::new),
            zero_advance_measure: zero_advance.map(CSSPixelLength::new),
            ic_width: ic_advance.map(CSSPixelLength::new),
            script_percent_scale_down: None,
            script_script_percent_scale_down: None,
        }
    }

    fn base_size_for_generic(
        &self,
        generic: style::values::computed::font::GenericFontFamily,
    ) -> style::values::computed::Length {
        let size = match generic {
            style::values::computed::font::GenericFontFamily::Monospace => 13.0,
            _ => 16.0,
        };
        style::values::computed::Length::from(Au::from_f32_px(size))
    }
}

/// known-future (wave 4): Chrome's system font fallback for a run (`fontique::chrome_fallback_fonts`, which the text
/// layout's font selection follows on Linux), on fonts made up for the purpose: what the Linux reference machine has
/// (fonts-noto-core, no CJK font: Noto Traditional Nushu has `一`, Noto Sans Mongolian `、`), and the same with a CJK
/// font. What Chrome 152 does on that machine was measured (CDP `CSS.getPlatformFontsForNode`), with and without
/// fonts-noto-cjk.
#[cfg(test)]
mod chrome_fallback_tests {
    use parley::fontique::{FallbackHint, Script, chrome_fallback_fonts, chrome_hint_index};

    /// A character as the layout gives it to the fallback, with its Unicode Script property.
    fn hint(ch: char) -> FallbackHint {
        let script = match ch as u32 {
            0x4E00..=0x9FFF => *b"Hani",
            0x3040..=0x309F => *b"Hira",
            0x1820..=0x1877 => *b"Mong",
            0x41..=0x5A | 0x61..=0x7A => *b"Latn",
            0x0300..=0x036F => *b"Zinh",
            0x0378 => *b"Zzzz",
            0xE000..=0xF8FF => *b"Zzzz",
            // spaces, punctuation (ASCII, fullwidth, CJK), symbols, the long sound mark, tatweel
            _ => *b"Zyyy",
        };
        FallbackHint::new(ch, Script::from_bytes(script), true)
    }

    /// A made-up system: each font's name and characters, in fontconfig's order for the locale.
    struct System(Vec<(&'static str, &'static str)>);

    impl System {
        /// The fallback for a run none of whose characters its `font-family` has (each a cluster): the names of the
        /// fonts found, and whether it gave up.
        fn fallback(&self, undrawn: &str) -> (Vec<&'static str>, bool) {
            let hints: Vec<[FallbackHint; 1]> = undrawn.chars().map(|ch| [hint(ch)]).collect();
            let holes: Vec<&[FallbackHint]> = hints.iter().map(|h| &h[..]).collect();
            let (fonts, gave_up) = chrome_fallback_fonts(
                &holes,
                |ch| self.0.iter().find(|(_, chars)| chars.contains(ch)).copied(),
                |chars: &&str, ch| chars.contains(ch),
            );
            (fonts.into_vec(), gave_up)
        }
    }

    /// The reference machine: no CJK font; Noto Sans Mongolian (sorted before Noto Sans PhagsPa, Yi and Tai Le, which
    /// have U+3001 too) and Noto Traditional Nushu, the only font with U+4E00.
    fn no_cjk() -> System {
        System(vec![
            ("Noto Sans Mongolian", "\u{3001}\u{3002}\u{1820}"),
            ("Noto Traditional Nushu", "\u{4E00}"),
            ("Noto Sans Symbols2", "\u{2605}"),
        ])
    }

    /// The same with a CJK font, which fontconfig sorts first for zh-CN.
    fn with_cjk() -> System {
        let mut system = no_cjk();
        system.0.insert(
            0,
            ("Noto Sans CJK SC", "同一个面板启动设备查看画面\u{3001}\u{3002}\u{FF0C}"),
        );
        system
    }

    #[test]
    fn a_han_run_with_no_cjk_font_on_the_system_is_all_notdef() {
        // ZSeven-W/dsh-ios f1400: the hint is 同, which no font has: Chrome gives up, 一 is not drawn in Nushu
        assert_eq!(no_cjk().fallback("同一个面板\u{FF0C}"), (vec![], true));
        // f0200: 、 is not drawn in Mongolian
        assert_eq!(no_cjk().fallback("启动设备\u{3001}查看画面"), (vec![], true));
    }

    #[test]
    fn a_han_run_with_a_cjk_font_is_drawn_in_it_alone() {
        assert_eq!(with_cjk().fallback("同一个面板\u{FF0C}"), (vec!["Noto Sans CJK SC"], false));
        assert_eq!(with_cjk().fallback("启动设备\u{3001}查看画面"), (vec!["Noto Sans CJK SC"], false));
        // the hint 一 is the CJK font's now: not Nushu's; nor is 、 Mongolian's
        assert_eq!(with_cjk().fallback("一"), (vec!["Noto Sans CJK SC"], false));
        assert_eq!(with_cjk().fallback("\u{3001}一"), (vec!["Noto Sans CJK SC"], false));
    }

    #[test]
    fn a_hint_that_a_system_font_has_is_drawn_in_it_as_chrome_draws_it() {
        // Chrome draws 一 in Noto Traditional Nushu where it is the hint (一个面板: Nushu, then .notdef for 个面板)
        assert_eq!(no_cjk().fallback("一个面板"), (vec!["Noto Traditional Nushu"], true));
        assert_eq!(no_cjk().fallback("一"), (vec!["Noto Traditional Nushu"], false));
        // and 、 in Noto Sans Mongolian where it is all that is left
        assert_eq!(no_cjk().fallback("\u{3001}"), (vec!["Noto Sans Mongolian"], false));
        // 一、: the hint is 一 (definite), then 、; 、一: 、 then 一 are collected, and 一 is the hint (the first likely)
        assert_eq!(
            no_cjk().fallback("一\u{3001}"),
            (vec!["Noto Traditional Nushu", "Noto Sans Mongolian"], false)
        );
        assert_eq!(
            no_cjk().fallback("\u{3001}一"),
            (vec!["Noto Traditional Nushu", "Noto Sans Mongolian"], false)
        );
    }

    #[test]
    fn a_font_found_draws_all_that_is_left_that_it_has() {
        // Common characters only: the hint is the first likely one after the first (、, likely Han by its block), else
        // the first; ★ twice, then, from one font
        assert_eq!(
            no_cjk().fallback("\u{2605}\u{3001}\u{2605}"),
            (vec!["Noto Sans Mongolian", "Noto Sans Symbols2"], false)
        );
    }

    #[test]
    fn the_fallback_gives_up_at_the_first_hint_no_font_has() {
        // the hint is ⌘, which no font has here: ★ stays undrawn though Noto Sans Symbols2 has it
        assert_eq!(no_cjk().fallback("\u{2318}\u{2605}"), (vec![], true));
        // 、 (the first, no character after it being of a likely script) is found, then ⌘ is not: ★ stays undrawn
        assert_eq!(no_cjk().fallback("\u{3001}\u{2318}\u{2605}"), (vec!["Noto Sans Mongolian"], true));
    }

    #[test]
    fn a_private_use_hint_finds_nothing() {
        let system = System(vec![("Private", "\u{E000}")]);
        assert_eq!(system.fallback("\u{E000}"), (vec![], true));
    }

    #[test]
    fn a_font_that_lacks_its_hint_is_not_asked_for_again() {
        // fontconfig's character set says the font has the hint, its cmap does not: asked once, then Chrome gives up
        let chars = [hint('同')];
        let holes: [&[FallbackHint]; 1] = [&chars];
        let mut asked = 0;
        let (fonts, gave_up) = chrome_fallback_fonts(
            &holes,
            |_| {
                asked += 1;
                Some(("Broken", ()))
            },
            |_: &(), _| false,
        );
        assert_eq!((fonts.into_vec(), gave_up, asked), (vec!["Broken"], true, 1));
    }

    #[test]
    fn a_character_that_does_not_shape_need_not_be_in_the_font() {
        // 一 with a variation selector (U+FE00, Inherited, not shaping): Nushu draws the cluster
        let chars = [hint('一'), FallbackHint::new('\u{FE00}', Script::from_bytes(*b"Zinh"), false)];
        let holes: [&[FallbackHint]; 1] = [&chars];
        let system = no_cjk();
        let (fonts, gave_up) = chrome_fallback_fonts(
            &holes,
            |ch| system.0.iter().find(|(_, chars)| chars.contains(ch)).copied(),
            |chars: &&str, ch| chars.contains(ch),
        );
        assert_eq!((fonts.into_vec(), gave_up), (vec!["Noto Traditional Nushu"], false));
    }

    #[test]
    fn hint_scripts_are_blinks() {
        let class = |h: FallbackHint| (h.ch, h.definite, h.likely);
        assert_eq!(class(hint('一')), ('一', true, true));
        // Common, likely by its block: CJK Symbols and Punctuation, Katakana (the long sound mark), Arabic (tatweel)
        assert_eq!(class(hint('\u{3001}')), ('\u{3001}', false, true));
        assert_eq!(class(hint('\u{30FC}')), ('\u{30FC}', false, true));
        assert_eq!(class(hint('\u{640}')), ('\u{640}', false, true));
        // Common, Inherited: not likely
        assert_eq!(class(hint('!')), ('!', false, false));
        assert_eq!(class(hint('\u{301}')), ('\u{301}', false, false));
        // Unknown (unassigned): definite (it ends the hint characters), but not likely
        assert_eq!(class(hint('\u{378}')), ('\u{378}', true, false));
    }

    #[test]
    fn chrome_hint_index_is_blinks() {
        // one character: it
        assert_eq!(chrome_hint_index(&[hint('\u{3001}')]), 0);
        // the first likely-script character after the first
        assert_eq!(chrome_hint_index(&[hint('!'), hint('\u{3001}'), hint('一')]), 1);
        assert_eq!(chrome_hint_index(&[hint('\u{3001}'), hint('一')]), 1);
        // none likely: the first
        assert_eq!(chrome_hint_index(&[hint('!'), hint('?')]), 0);
    }
}
