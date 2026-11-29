// Copyright 2024 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Support for script/language based font fallback.

use super::{Language, Script, family::FamilyId};
use alloc::vec::Vec;
use hashbrown::HashMap;
use smallvec::SmallVec;

type FamilyList = SmallVec<[FamilyId; 1]>;

/// Maps script and language pairs to font families.
#[derive(Clone, Default, Debug)]
pub struct FallbackMap {
    fallbacks: HashMap<Script, PerScript>,
}

impl FallbackMap {
    /// Returns the font fallback families for the given key.
    pub fn get(&self, key: impl Into<FallbackKey>) -> Option<&[FamilyId]> {
        let key = key.into();
        let entry = self.fallbacks.get(&key.script)?;
        if key.is_default() {
            Some(entry.default.as_ref()?.as_slice())
        } else {
            for other in &entry.others {
                if key.locale() == Some(other.0) {
                    return Some(other.1.as_slice());
                }
            }
            None
        }
    }

    /// Inserts or replaces the fallback families for the given script and
    /// language.
    ///
    /// Returns `false` if we don't track that particular pair of script and
    /// language.
    pub fn set(
        &mut self,
        key: impl Into<FallbackKey>,
        families: impl Iterator<Item = FamilyId>,
    ) -> bool {
        self.set_or_append(key, families, true)
    }

    /// Inserts or appends the fallback families for the given script and
    /// language.
    ///
    /// Returns `false` if we don't track that particular pair of script and
    /// language.
    pub fn append(
        &mut self,
        key: impl Into<FallbackKey>,
        families: impl Iterator<Item = FamilyId>,
    ) -> bool {
        self.set_or_append(key, families, false)
    }

    fn set_or_append(
        &mut self,
        key: impl Into<FallbackKey>,
        families: impl Iterator<Item = FamilyId>,
        do_set: bool,
    ) -> bool {
        let key = key.into();
        let script = key.script;
        if key.is_tracked() {
            if key.is_default() {
                let existing_families = self
                    .fallbacks
                    .entry(script)
                    .or_default()
                    .default
                    .get_or_insert(SmallVec::default());
                if do_set {
                    existing_families.clear();
                }
                existing_families.extend(families);
                true
            } else {
                let locale = key
                    .locale
                    .expect("non-default fallback keys must have a locale");
                let script_fallbacks = self.fallbacks.entry(script).or_default();
                if let Some(existing_families) = script_fallbacks
                    .others
                    .iter_mut()
                    .find(|x| x.0 == locale)
                    .map(|x| &mut x.1)
                {
                    if do_set {
                        existing_families.clear();
                    }
                    existing_families.extend(families);
                } else {
                    script_fallbacks.others.push((locale, families.collect()));
                }
                true
            }
        } else {
            false
        }
    }
}

/// Describes a selector for fallback families.
///
/// This is a [`Script`] and optionally, a `locale`, represented as a [`Language`].
///
/// It can be constructed directly via [`FallbackKey::new`] or any of
/// a variety of `From` implementations to improve the ease of use.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Hash)]
pub struct FallbackKey {
    script: Script,
    locale: Option<Language>,
    is_default: bool,
    is_tracked: bool,
}

impl FallbackKey {
    /// Creates a new fallback key from the given script and locale.
    pub fn new(script: impl Into<Script>, locale: Option<&Language>) -> Self {
        let script = script.into();
        let (locale, is_default, is_tracked) = match canonical_locale(script, locale) {
            Some((is_default, locale)) => (locale, is_default, true),
            None => (None, true, false),
        };
        Self {
            script,
            locale,
            is_default,
            is_tracked,
        }
    }

    /// Returns the requested script.
    pub fn script(&self) -> Script {
        self.script
    }

    /// Returns a normalized version of the requested locale.
    pub fn locale(&self) -> Option<Language> {
        self.locale
    }

    /// Returns the requested locale as a string, if present.
    pub fn locale_str(&self) -> Option<&str> {
        self.locale.as_ref().map(Language::as_str)
    }

    /// Returns `true` if the requested locale is considered the "default"
    /// language/region for the requested script.
    ///
    /// Always returns `true` when [`locale`](Self::locale) returns `None`.
    pub fn is_default(&self) -> bool {
        self.is_default
    }

    /// Returns `true` if the requested script and locale pair are actually
    /// tracked for fallback.
    pub fn is_tracked(&self) -> bool {
        self.is_tracked
    }
}

impl<S> From<(S, &str)> for FallbackKey
where
    S: Into<Script>,
{
    fn from(value: (S, &str)) -> Self {
        let locale = Language::parse(value.1).ok();
        Self::new(value.0, locale.as_ref())
    }
}

impl<S> From<(S, &Language)> for FallbackKey
where
    S: Into<Script>,
{
    fn from(value: (S, &Language)) -> Self {
        Self::new(value.0, Some(value.1))
    }
}

impl From<Script> for FallbackKey {
    fn from(value: Script) -> Self {
        Self::new(value, None)
    }
}

#[derive(Clone, Default, Debug)]
struct PerScript {
    default: Option<FamilyList>,
    others: Vec<(Language, FamilyList)>,
}

fn canonical_locale(script: Script, locale: Option<&Language>) -> Option<(bool, Option<Language>)> {
    let Some(locale) = locale else {
        return Some((true, None));
    };
    let lang = locale.language();
    let region = locale.region().unwrap_or_default();
    let (is_default, token) = match &script.to_bytes() {
        b"Arab" => match (lang, region) {
            ("ar", "") => (true, "ar"),
            ("ar", "IR") => (false, "ar-IR"),
            ("fa", "") => (false, "fa"),
            ("ks", "") => (false, "ks"),
            ("ku", "IQ") => (false, "ku-IQ"),
            ("ku", "IR") => (false, "ku-IR"),
            ("la", "") => (false, "la"),
            ("ota", "") => (false, "ota"),
            ("pa", "PK") => (false, "pa-PK"),
            ("ps", "AF") => (false, "ps-AF"),
            ("ps", "PK") => (false, "ps-PK"),
            ("sd", "") => (false, "sd"),
            ("ug", "") => (false, "ug"),
            ("ur", "") => (false, "ur"),
            _ => return None,
        },
        b"Beng" => match (lang, region) {
            ("bn", "") => (true, "bn"),
            ("as", "") => (false, "as"),
            ("mni", "") => (false, "mni"),
            _ => return None,
        },
        b"Deva" => match (lang, region) {
            ("hi", "") => (true, "hi"),
            ("bh", "") => (false, "bh"),
            ("bho", "") => (false, "bho"),
            ("brx", "") => (false, "brx"),
            ("doi", "") => (false, "doi"),
            ("hne", "") => (false, "hne"),
            ("kok", "") => (false, "kok"),
            ("mai", "") => (false, "mai"),
            ("mr", "") => (false, "mr"),
            ("bne", "") => (false, "bne"),
            ("sa", "") => (false, "sa"),
            ("sat", "") => (false, "sat"),
            _ => return None,
        },
        b"Ethi" => match (lang, region) {
            ("gez", "") => (true, "gez"),
            ("am", "") => (false, "am"),
            ("byn", "") => (false, "byn"),
            ("sid", "") => (false, "sid"),
            ("ti", "ER") => (false, "ti-ER"),
            ("ti", "ET") => (false, "ti-ET"),
            ("tig", "") => (false, "tig"),
            ("wal", "") => (false, "wal"),
            _ => return None,
        },
        b"Hani" => match lang {
            "ja" => (false, "ja"),
            "ko" => (false, "ko"),
            "zh" => {
                match region {
                    "HK" => (false, "zh-HK"),
                    "TW" => (false, "zh-TW"),
                    "MO" => (false, "zh-MO"),
                    "SG" => (false, "zh-SG"),
                    _ => {
                        if locale.script() == Some("Hant") {
                            (false, "zh-TW")
                        } else {
                            // Default to simplified Chinese
                            (true, "zh-CN")
                        }
                    }
                }
            }
            _ => return None,
        },
        b"Hebr" => match (lang, region) {
            ("he", "") => (true, "he"),
            ("yi", "") => (false, "yi"),
            _ => return None,
        },
        b"Tibt" => match (lang, region) {
            ("bo", "") => (true, "bo"),
            ("dz", "") => (false, "dz"),
            _ => return None,
        },
        _ => return None,
    };
    Some((
        is_default,
        Some(Language::parse(token).expect("valid canonical locale")),
    ))
}

/// known-future (wave 4): a character of what a run's fonts left undrawn, as Chrome's system font fallback on Linux
/// sees it (see [`chrome_fallback_fonts`]).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct FallbackHint {
    /// The character.
    pub ch: char,
    /// Whether a font must have it to draw its cluster (a character that does not contribute to shaping, such as a
    /// variation selector, need not).
    pub shaping: bool,
    /// Its script is neither Common nor Inherited (Blink's `!unicode::IsCommonOrInheritedScript`): Blink collects the
    /// hint characters up to and with the first such one.
    pub definite: bool,
    /// It has a likely script (Blink's `unicode::HasLikelyScript`): a script other than Common, Inherited and
    /// Unknown, where a Common or Inherited character takes the script of its Unicode block for a few blocks.
    pub likely: bool,
}

impl FallbackHint {
    /// The hint character `ch`, whose Unicode Script property is `script` (an ISO 15924 tag: `Zyyy` for Common, `Zinh`
    /// for Inherited, `Zzzz` for Unknown).
    pub fn new(ch: char, script: Script, shaping: bool) -> Self {
        let common_or_inherited =
            script == Script::from_bytes(*b"Zyyy") || script == Script::from_bytes(*b"Zinh");
        let likely = if common_or_inherited {
            // Blink's GetScriptBasedOnUnicodeBlock: the blocks whose Common and Inherited characters it gives a script
            matches!(
                ch as u32,
                // CJK Symbols and Punctuation (Han), Hiragana, Katakana
                0x3000..=0x30FF
                    // Arabic (Blink counts the Arabic supplement and extensions only with its Nastaliq feature)
                    | 0x0600..=0x06FF
                    // Thai, Greek and Coptic, Devanagari, Armenian, Georgian, Kannada, Gothic
                    | 0x0E00..=0x0E7F
                    | 0x0370..=0x03FF
                    | 0x0900..=0x097F
                    | 0x0530..=0x058F
                    | 0x10A0..=0x10FF
                    | 0x0C80..=0x0CFF
                    | 0x10330..=0x1034F
            )
        } else {
            script != Script::from_bytes(*b"Zzzz")
        };
        Self {
            ch,
            shaping,
            definite: !common_or_inherited,
            likely,
        }
    }
}

/// known-future (wave 4): the fonts Chrome on Linux falls back to for a run of text, for the characters none of the
/// fonts its `font-family` names has, in the order it finds them; and whether it gave up with some still undrawn.
///
/// Chrome (Blink's `HarfBuzzShaper`, with one `FontFallbackIterator` for a run of one font, script and emoji-ness) does
/// not ask the system about each character it has no font for. It takes a *hint*: what is left undrawn, in order, up to
/// and with the first character whose script is not Common or Inherited (`CollectFallbackHintChars`); of these, the
/// first after the first that has a likely script, else the first (`ChooseHintIndex`, [`chrome_hint_index`]). It asks
/// the system for a font for that one character (`FontCache::PlatformFallbackFontForCharacter`:
/// `gfx::GetFallbackFontForChar`, fontconfig's first font for the locale that has it); the font draws all that is left
/// that it has, wherever it is in the run; and the next hint is taken from what is still left. Chrome gives up at the
/// first hint it finds no font for, or that it asked about before, or whose font it had before
/// (`UniqueSystemFontForHintList`, `UniqueOrNext`); what is left is then drawn in its last-resort font where that has
/// the character, else as the `.notdef` glyph of the first font. It looks for no font for a private-use character or a
/// noncharacter (`FontCache::FallbackFontForCharacter`).
///
/// So with no CJK font on the system, a run of Chinese text such as `同一个面板` is all `.notdef` boxes: its hint `同`
/// has no font, though one font has `一` (Noto Traditional Nushu) and one `、` (Noto Sans Mongolian). Where the hint is
/// `一` (`一个`), Chrome does draw it in Nushu.
///
/// `holes` are the clusters of the run no font of its `font-family` draws, in order, each its characters. `find` is the
/// system's font for a character (with what `has` needs to say which characters the font has), `None` for none.
pub fn chrome_fallback_fonts<F: Copy + PartialEq, D>(
    holes: &[&[FallbackHint]],
    mut find: impl FnMut(char) -> Option<(F, D)>,
    has: impl Fn(&D, char) -> bool,
) -> (SmallVec<[F; 2]>, bool) {
    let mut drawn: SmallVec<[bool; 16]> = holes.iter().map(|_| false).collect();
    let mut fonts: SmallVec<[F; 2]> = SmallVec::new();
    let mut asked: SmallVec<[char; 4]> = SmallVec::new();
    let mut hints: SmallVec<[FallbackHint; 8]> = SmallVec::new();
    loop {
        // HarfBuzzShaper::CollectFallbackHintChars
        hints.clear();
        'collect: for (hole, chars) in holes.iter().enumerate() {
            if drawn[hole] {
                continue;
            }
            for hint in chars.iter() {
                hints.push(*hint);
                if hint.definite {
                    break 'collect;
                }
            }
        }
        if hints.is_empty() {
            return (fonts, false);
        }
        let hint = hints[chrome_hint_index(&hints)].ch;
        if asked.contains(&hint) || is_private_use_or_noncharacter(hint) {
            return (fonts, true);
        }
        asked.push(hint);
        let Some((font, data)) = find(hint) else {
            return (fonts, true);
        };
        if fonts.contains(&font) {
            return (fonts, true);
        }
        fonts.push(font);
        for (hole, chars) in holes.iter().enumerate() {
            if !drawn[hole] && chars.iter().all(|c| !c.shaping || has(&data, c.ch)) {
                drawn[hole] = true;
            }
        }
    }
}

/// known-future (wave 4): Blink's `FontFallbackIterator::ChooseHintIndex`: which of the hint characters Chrome asks the
/// system about (see [`chrome_fallback_fonts`]).
pub fn chrome_hint_index(hints: &[FallbackHint]) -> usize {
    if hints.len() <= 1 {
        return 0;
    }
    hints
        .iter()
        .skip(1)
        .position(|hint| hint.likely)
        .map_or(0, |i| i + 1)
}

fn is_private_use_or_noncharacter(ch: char) -> bool {
    let c = ch as u32;
    matches!(
        c,
        0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD | 0xFDD0..=0xFDEF
    ) || c & 0xFFFE == 0xFFFE
}
