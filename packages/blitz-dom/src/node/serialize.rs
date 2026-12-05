//! Serialization of nodes to HTML, and of inline `<svg>` subtrees to SVG source for usvg.

use html_escape::{encode_quoted_attribute_to_string, encode_text_to_string};
use markup5ever::{QualName, local_name, ns};
use style_traits::values::ToCss;
use stylo_taffy::CopyStyleGetters;

use super::{Node, NodeData};

#[derive(Clone, Copy)]
enum OutputStyle {
    Normal,
    Pretty,
}

#[derive(Clone, Copy)]
struct SerializeOpts {
    style: OutputStyle,
    /// Replace `currentColor` in attribute values with the element's computed `color`
    resolve_current_color: bool,
    /// Declare the `xlink` prefix on the root element so that the output is well-formed XML
    declare_xlink_ns: bool,
    /// Leave out the root element's `transform` attribute, which is applied as a CSS transform
    skip_root_transform: bool,
    /// known-future (wave 2, fix round 1): the `mask-type` to write for one `<mask>` (by node id)
    /// whatever its own is: the `mask-mode` of the CSS mask layer that names it
    mask_type: Option<(crate::NodeId, &'static str)>,
}

impl SerializeOpts {
    const fn html(style: OutputStyle) -> Self {
        Self {
            style,
            resolve_current_color: false,
            declare_xlink_ns: false,
            skip_root_transform: false,
            mask_type: None,
        }
    }
}

const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

/// A style attribute's declarations without `opacity` (split at semicolons outside parentheses and quotes).
#[cfg(feature = "svg")]
fn style_without_opacity(style: &str) -> String {
    let mut decls: Vec<&str> = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None::<char>, 0usize);
    for (i, c) in style.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"') | (None, '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            (None, ';') if depth <= 0 => {
                decls.push(&style[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    decls.push(&style[start..]);
    decls
        .into_iter()
        .map(str::trim)
        .filter(|d| !d.is_empty() && !d.split(':').next().unwrap_or("").trim().eq_ignore_ascii_case("opacity"))
        .collect::<Vec<_>>()
        .join(";")
}

/// known-future: the computed value of the custom property `name` (with or without its `--`) on
/// `node`, serialized.
fn custom_property(node: &Node, name: &str) -> Option<String> {
    let name = name.trim().trim_start_matches("--");
    let styles = node.primary_styles()?;
    let props = styles.custom_properties();
    let mut i = 0;
    while let Some((n, value)) = props.property_at(i) {
        if (&**n as &str).trim_start_matches("--") == name {
            return value.as_ref().map(|v| v.to_css_string());
        }
        i += 1;
    }
    None
}

/// known-future: `var(--name)` and `var(--name, fallback)` in an attribute value replaced with the
/// element's computed custom property (else the fallback, itself resolved). Chrome resolves them
/// in an SVG presentation attribute (`<path stroke="var(--fg)">`); usvg does not, and drew no
/// stroke (an outside project's infinity sign was missing).
fn resolve_vars(value: &str, node: &Node, depth: u8) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("var(") {
        out.push_str(&rest[..start]);
        let inner_start = start + 4;
        // the matching closing parenthesis, and the first top-level comma before it
        let (mut level, mut comma, mut end) = (0i32, None, None);
        for (k, c) in rest[inner_start..].char_indices() {
            match c {
                '(' => level += 1,
                ')' if level == 0 => {
                    end = Some(inner_start + k);
                    break;
                }
                ')' => level -= 1,
                ',' if level == 0 && comma.is_none() => comma = Some(inner_start + k),
                _ => {}
            }
        }
        let Some(end) = end else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &rest[inner_start..comma.unwrap_or(end)];
        let resolved = custom_property(node, name).or_else(|| {
            comma.map(|c| match depth {
                0..8 => resolve_vars(rest[c + 1..end].trim(), node, depth + 1),
                _ => String::new(),
            })
        });
        out.push_str(resolved.as_deref().unwrap_or("").trim());
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Format a Stylo `FontFamilyList` as a CSS `font-family` value that `svgtypes::parse_font_families`
/// accepts (single-quoted named families and standard SVG generic family keywords).
fn svg_font_family_css(families: &style::values::computed::font::FontFamilyList) -> String {
    use style::values::computed::font::{GenericFontFamily, SingleFontFamily};
    let mut out = String::new();
    for (i, family) in families.list.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match family {
            SingleFontFamily::FamilyName(name) => {
                let s = name.name.as_str();
                let quote = if s.contains('\'') { '"' } else { '\'' };
                out.push(quote);
                out.push_str(s);
                out.push(quote);
            }
            SingleFontFamily::Generic(generic) => {
                let kw = match generic {
                    GenericFontFamily::Serif | GenericFontFamily::None => "serif",
                    GenericFontFamily::SansSerif | GenericFontFamily::SystemUi => "sans-serif",
                    GenericFontFamily::Monospace => "monospace",
                    GenericFontFamily::Cursive => "cursive",
                    GenericFontFamily::Fantasy => "fantasy",
                };
                out.push_str(kw);
            }
        }
    }
    out
}

/// known-future (outside round 4): the SVG painting properties a stylesheet gives an element of an inline `<svg>` that it
/// does not set by its own attribute or style attribute, as declarations for usvg, which reads only this source. Chrome
/// applies them: hf-ex-decision-tree hides its connectors with `.connector{stroke-dasharray:1000;stroke-dashoffset:1000}`,
/// launch-spacex strokes its icons with a rule. A value is written where it is set, not where it is only inherited (the
/// root `<svg>`'s where it is not the initial value), so usvg's own inheritance, presentation attributes included, still
/// decides the rest.
///
/// (wave 2, fix round 1) So with what a rule says of a mask or a clip path: the `mask-type` of a `<mask>`
/// (`#m{mask-type:alpha}`), or the one `mask_type` gives it (the `mask-mode` of the CSS mask layer that names it,
/// which overrides the mask's own), and the `clip-rule` of a shape. Both are declared last, so they are what usvg
/// reads whatever the element's attribute says.
///
/// (nov21 regression fix) Also forwards computed typography (`font-family`, `font-size`, `font-weight`, `font-style`,
/// `letter-spacing`, `word-spacing`) so stylesheet rules (including CSS `font:` shorthand) and HTML-inherited font
/// styles reach `<text>` / `<tspan>` inside inline `<svg>`.
fn svg_rule_paint(
    node: &Node,
    el: &crate::node::ElementData,
    nesting: usize,
    current_color: Option<&str>,
    mask_type: Option<&'static str>,
) -> String {
    use std::fmt::Write;
    use style::computed_values::mask_type::T as MaskType;
    use style::values::computed::font::FontStyle;
    use style::values::computed::{Length, SVGLength, SVGPaint, SVGStrokeDashArray, SVGWidth};
    let Some(st) = node.primary_styles() else {
        return String::new();
    };
    let parent = if nesting == 0 {
        None
    } else {
        node.parent.and_then(|p| node.tree()[p].primary_styles())
    };
    let own = st.get_inherited_svg();
    let inline = el.attr(local_name!("style")).unwrap_or("").to_ascii_lowercase();
    let in_inline = |name: &str| inline.split(';').any(|d| d.split(':').next().is_some_and(|k| k.trim() == name));
    let has_attr = |name: &str| el.attrs().iter().any(|a| a.name.ns == ns!() && &*a.name.local == name);
    let mut out = String::new();
    let values: [(&str, String, String, Option<String>); 5] = [
        ("fill", own.fill.to_css_string(), SVGPaint::BLACK.to_css_string(),
            parent.as_ref().map(|p| p.get_inherited_svg().fill.to_css_string())),
        ("stroke", own.stroke.to_css_string(), SVGPaint::default().to_css_string(),
            parent.as_ref().map(|p| p.get_inherited_svg().stroke.to_css_string())),
        ("stroke-width", own.stroke_width.to_css_string(), SVGWidth::one().to_css_string(),
            parent.as_ref().map(|p| p.get_inherited_svg().stroke_width.to_css_string())),
        ("stroke-dasharray", own.stroke_dasharray.to_css_string(), SVGStrokeDashArray::default().to_css_string(),
            parent.as_ref().map(|p| p.get_inherited_svg().stroke_dasharray.to_css_string())),
        ("stroke-dashoffset", own.stroke_dashoffset.to_css_string(), SVGLength::zero().to_css_string(),
            parent.as_ref().map(|p| p.get_inherited_svg().stroke_dashoffset.to_css_string())),
    ];
    for (name, value, initial, from_parent) in values {
        let set_here = match &from_parent {
            Some(p) => *p != value,
            None => value != initial,
        };
        if !set_here || has_attr(name) || in_inline(name) {
            continue;
        }
        let value = match current_color {
            Some(c) => value.replace("currentcolor", c),
            None => value,
        };
        out.push_str(name);
        out.push(':');
        out.push_str(&value);
        out.push(';');
    }

    // Typography properties for SVG text (`usvg` does not see document stylesheets or the CSS
    // `font:` shorthand, and its standalone defaults are 12px "Times New Roman" rather than the
    // HTML document's computed font inherited by inline `<svg>`).
    let own_font = st.get_font();
    let parent_font = parent.as_ref().map(|p| p.get_font());

    let font_family = svg_font_family_css(&own_font.font_family.families);
    let font_family_set_here = match parent_font {
        Some(pf) => svg_font_family_css(&pf.font_family.families) != font_family,
        None => !font_family.is_empty(),
    };
    if (font_family_set_here || has_attr("font-family"))
        && !in_inline("font-family")
        && !font_family.is_empty()
    {
        out.push_str("font-family:");
        out.push_str(&font_family);
        out.push(';');
    }

    let font_size = own_font.font_size.used_size.0.px();
    let font_size_set_here = match parent_font {
        Some(pf) => (pf.font_size.used_size.0.px() - font_size).abs() > 1e-4,
        // Compare against usvg's Options::default().font_size (12.0) at the <svg> root so
        // inline <svg> inherits HTML's 16px medium (or any ancestor size), matching Chrome.
        None => (font_size - 12.0).abs() > 1e-4,
    };
    if (font_size_set_here || has_attr("font-size"))
        && !in_inline("font-size")
        && font_size.is_finite()
        && font_size > 0.0
    {
        let _ = write!(out, "font-size:{font_size}px;");
    }

    // usvg parses font-weight only as integer hundreds 100..=900 (or normal/bold).
    let svg_weight = |w: f32| ((w / 100.0).round() as i32 * 100).clamp(100, 900);
    let font_weight = svg_weight(own_font.font_weight.value());
    let font_weight_set_here = match parent_font {
        Some(pf) => svg_weight(pf.font_weight.value()) != font_weight,
        None => font_weight != 400,
    };
    if (font_weight_set_here || has_attr("font-weight")) && !in_inline("font-weight") {
        let _ = write!(out, "font-weight:{font_weight};");
    }

    // usvg parses font-style only as normal | italic | oblique (not `oblique <angle>`).
    let svg_style = |s: FontStyle| {
        if s == FontStyle::NORMAL {
            "normal"
        } else if s == FontStyle::ITALIC {
            "italic"
        } else {
            "oblique"
        }
    };
    let font_style = svg_style(own_font.font_style);
    let font_style_set_here = match parent_font {
        Some(pf) => svg_style(pf.font_style) != font_style,
        None => font_style != "normal",
    };
    if (font_style_set_here || has_attr("font-style")) && !in_inline("font-style") {
        out.push_str("font-style:");
        out.push_str(font_style);
        out.push(';');
    }

    let own_text = st.get_inherited_text();
    let parent_text = parent.as_ref().map(|p| p.get_inherited_text());
    let own_fs_len = Length::new(font_size);

    let letter_spacing = own_text.letter_spacing.0.resolve(own_fs_len).px();
    let letter_spacing_set_here = match (parent_text, parent_font) {
        (Some(pt), Some(pf)) => {
            let p_ls = pt
                .letter_spacing
                .0
                .resolve(Length::new(pf.font_size.used_size.0.px()))
                .px();
            (p_ls - letter_spacing).abs() > 1e-4
        }
        _ => letter_spacing.abs() > 1e-4,
    };
    if (letter_spacing_set_here || has_attr("letter-spacing"))
        && !in_inline("letter-spacing")
        && letter_spacing.is_finite()
    {
        let _ = write!(out, "letter-spacing:{letter_spacing}px;");
    }

    let word_spacing = own_text.word_spacing.resolve(own_fs_len).px();
    let word_spacing_set_here = match (parent_text, parent_font) {
        (Some(pt), Some(pf)) => {
            let p_ws = pt
                .word_spacing
                .resolve(Length::new(pf.font_size.used_size.0.px()))
                .px();
            (p_ws - word_spacing).abs() > 1e-4
        }
        _ => word_spacing.abs() > 1e-4,
    };
    if (word_spacing_set_here || has_attr("word-spacing"))
        && !in_inline("word-spacing")
        && word_spacing.is_finite()
    {
        let _ = write!(out, "word-spacing:{word_spacing}px;");
    }

    // `clip-rule` is inherited like the properties above, and unlike them it is written where the element's own
    // attribute disagrees with it too: the attribute is a presentational hint, which any rule overrides
    let clip_rule = own.clip_rule.to_css_string();
    let clip_rule_set_here = match &parent {
        Some(p) => p.get_inherited_svg().clip_rule.to_css_string() != clip_rule,
        None => clip_rule != "nonzero",
    };
    let clip_rule_attr = el
        .attrs()
        .iter()
        .find(|a| a.name.ns == ns!() && &*a.name.local == "clip-rule")
        .map(|a| a.value.trim().to_ascii_lowercase());
    let write_clip_rule = match &clip_rule_attr {
        Some(attr) => *attr != clip_rule,
        None => clip_rule_set_here,
    };
    if write_clip_rule && !in_inline("clip-rule") {
        out.push_str("clip-rule:");
        out.push_str(&clip_rule);
        out.push(';');
    }

    // `mask-type` is not inherited: a <mask>'s computed value (its attribute, a hint, or a rule's) is the mask's
    if &*el.name.local == "mask" {
        let computed = match st.get_svg().mask_type {
            MaskType::Alpha => "alpha",
            MaskType::Luminance => "luminance",
        };
        let stated = has_attr("mask-type") || in_inline("mask-type");
        match mask_type {
            Some(forced) => {
                out.push_str("mask-type:");
                out.push_str(forced);
                out.push(';');
            }
            // (the initial value where the source says nothing is usvg's own default)
            None if computed != "luminance" || stated => {
                out.push_str("mask-type:");
                out.push_str(computed);
                out.push(';');
            }
            None => {}
        }
    }
    out
}

/// Writes an attribute's serialized name, per the HTML fragment serialization algorithm
fn write_attr_name(name: &QualName, writer: &mut String) {
    match name.ns {
        ns!() | ns!(html) => {}
        ns!(xml) => writer.push_str("xml:"),
        ns!(xmlns) if name.local.as_str() == "xmlns" => {}
        ns!(xmlns) => writer.push_str("xmlns:"),
        ns!(xlink) => writer.push_str("xlink:"),
        _ => {
            if let Some(prefix) = &name.prefix {
                writer.push_str(prefix);
                writer.push(':');
            }
        }
    }
    writer.push_str(&name.local);
}

fn is_xlink_ns_decl(name: &QualName) -> bool {
    (name.ns == ns!(xmlns) && name.local.as_str() == "xlink")
        || name.local.as_str() == "xmlns:xlink"
}

impl Node {
    /// Renders the HTML of this node and all its children as a `String` without extra whitespace.
    ///
    /// Example output:
    ///
    /// ```text
    /// <html><head /><body><main id="main"><div class="arbitrary-class" /></main></body></html>
    /// ```
    pub fn outer_html(&self) -> String {
        let mut output = String::new();
        self.write_outer_html(&mut output);
        output
    }

    /// Renders the HTML of this node and all its children as a `String` with whitespace for human
    /// readability.
    ///
    /// Example output:
    ///
    /// ```text
    /// <html>
    ///   <head />
    ///   <body>
    ///     <main id="main">
    ///       <div class="arbitrary-class" />
    ///     </main>
    ///   </body>
    /// </html>
    /// ```
    pub fn outer_html_pretty(&self) -> String {
        let mut output = String::new();
        self.write_outer_html_pretty(&mut output);
        output
    }

    pub fn write_outer_html(&self, writer: &mut String) {
        self.write_outer_html_in_style(writer, SerializeOpts::html(OutputStyle::Normal), 0);
    }

    pub fn write_outer_html_pretty(&self, writer: &mut String) {
        self.write_outer_html_in_style(writer, SerializeOpts::html(OutputStyle::Pretty), 0);
    }

    /// Serializes this `<svg>` subtree as a standalone SVG document for usvg, with
    /// `currentColor` resolved against each element's computed `color`.
    #[cfg(feature = "svg")]
    pub(crate) fn svg_source(&self) -> String {
        let mut output = String::new();
        let opts = SerializeOpts {
            style: OutputStyle::Normal,
            resolve_current_color: true,
            declare_xlink_ns: true,
            skip_root_transform: true,
            mask_type: None,
        };
        self.write_outer_html_in_style(&mut output, opts, 0);
        output
    }

    /// known-future (wave 2): serializes this SVG subtree as part of a document made for usvg
    /// (`svg_refs.rs`): as [`Self::svg_source`], but the subtree's own root keeps its `transform`
    /// attribute (it is not a box with a CSS transform) and declares no namespace (the document
    /// around it does).
    ///
    /// `mask_type` (fix round 1) names a `<mask>` of the subtree by its node id and the `mask-type`
    /// it is written with in place of its own: `alpha` or `luminance`, the `mask-mode` of the CSS
    /// mask layer the document is made for.
    #[cfg(feature = "svg")]
    pub(crate) fn svg_definition_source(&self, mask_type: Option<(crate::NodeId, &'static str)>) -> String {
        let mut output = String::new();
        let opts = SerializeOpts {
            style: OutputStyle::Normal,
            resolve_current_color: true,
            declare_xlink_ns: false,
            skip_root_transform: false,
            mask_type,
        };
        self.write_outer_html_in_style(&mut output, opts, 0);
        output
    }

    fn write_outer_html_in_style(&self, writer: &mut String, opts: SerializeOpts, nesting: usize) {
        const INDENT: &str = "  ";
        let style = opts.style;
        let has_children = !self.children.is_empty();
        let current_color = opts
            .resolve_current_color
            .then(|| self.primary_styles())
            .flatten()
            .map(|style| style.clone_color())
            .map(|color| color.to_css_string());

        match &self.data {
            NodeData::Document(_) => {}
            NodeData::Comment { .. } => {}
            NodeData::AnonymousBlock(_) => {}
            // NodeData::Doctype { name, .. } => write!(s, "DOCTYPE {name}"),
            NodeData::Text(data) => {
                if matches!(style, OutputStyle::Pretty) {
                    for _ in 0..nesting {
                        writer.push_str(INDENT);
                    }
                }
                let in_raw_text_element = self
                    .parent
                    .and_then(|id| self.tree()[id].data.downcast_element())
                    .is_some_and(|el| {
                        // Documents are parsed with scripting disabled, so `<noscript>` is not raw text
                        el.name.ns == ns!(html)
                            && matches!(
                                el.name.local.as_ref(),
                                "style"
                                    | "script"
                                    | "xmp"
                                    | "iframe"
                                    | "noembed"
                                    | "noframes"
                                    | "plaintext"
                            )
                    });
                if in_raw_text_element {
                    writer.push_str(data.content.as_str());
                } else {
                    encode_text_to_string(data.content.as_str(), writer);
                }
                if matches!(style, OutputStyle::Pretty) {
                    writer.push('\n');
                }
            }
            NodeData::Element(data) => {
                if matches!(style, OutputStyle::Pretty) {
                    for _ in 0..nesting {
                        writer.push_str(INDENT);
                    }
                }
                writer.push('<');
                writer.push_str(&data.name.local);

                if opts.declare_xlink_ns
                    && nesting == 0
                    && !data.attrs().iter().any(|attr| is_xlink_ns_decl(&attr.name))
                {
                    writer.push_str(" xmlns:xlink=\"");
                    writer.push_str(XLINK_NS);
                    writer.push('"');
                }

                // (outside round 4) the painting properties rules give this SVG element, for usvg
                let rule_paint = if opts.resolve_current_color && data.name.ns == ns!(svg) {
                    // (fix round 1) the `mask-type` a CSS mask layer's `mask-mode` gives this <mask>
                    let mask_type = opts.mask_type.filter(|(id, _)| *id == self.id).map(|(_, value)| value);
                    svg_rule_paint(self, data, nesting, current_color.as_deref(), mask_type)
                } else {
                    String::new()
                };
                let mut rule_paint_written = rule_paint.is_empty();
                for attr in data.attrs() {
                    if opts.skip_root_transform
                        && nesting == 0
                        && attr.name.ns == ns!()
                        && attr.name.local == local_name!("transform")
                    {
                        continue;
                    }
                    // The root's `opacity` set in its style attribute is the element's CSS opacity, which the
                    // box is painted with; usvg read it again and multiplied it in (a shadow <svg style="...;
                    // opacity:0"> faded in by GSAP stayed invisible: prepare's `opacity:1 !important` reached the
                    // box, not the style attribute usvg reads). The `opacity` attribute is usvg's alone.
                    if opts.skip_root_transform
                        && nesting == 0
                        && attr.name.ns == ns!()
                        && attr.name.local == local_name!("style")
                        && attr.value.to_ascii_lowercase().contains("opacity")
                    {
                        let mut kept = style_without_opacity(&attr.value);
                        if !rule_paint_written {
                            kept = format!("{};{}", kept.trim_end().trim_end_matches(';'), rule_paint);
                            rule_paint_written = true;
                        }
                        if !kept.trim().is_empty() {
                            writer.push_str(" style=\"");
                            encode_quoted_attribute_to_string(&kept, writer);
                            writer.push('"');
                        }
                        continue;
                    }
                    if !rule_paint_written && attr.name.ns == ns!() && attr.name.local == local_name!("style") {
                        let joined = format!("{};{}", attr.value.trim_end().trim_end_matches(';'), rule_paint);
                        writer.push_str(" style=\"");
                        encode_quoted_attribute_to_string(&joined, writer);
                        writer.push('"');
                        rule_paint_written = true;
                        continue;
                    }
                    writer.push(' ');
                    write_attr_name(&attr.name, writer);
                    writer.push_str("=\"");
                    let resolved;
                    let attr_value: &str = if opts.resolve_current_color && attr.value.contains("var(") {
                        resolved = resolve_vars(&attr.value, self, 0);
                        &resolved
                    } else {
                        &attr.value
                    };
                    #[allow(clippy::unnecessary_unwrap)] // Convert to if-let chain once stabilised
                    if current_color.is_some() && attr_value.contains("currentColor") {
                        let value = attr_value.replace("currentColor", current_color.as_ref().unwrap());
                        encode_quoted_attribute_to_string(&value, writer);
                    } else {
                        encode_quoted_attribute_to_string(attr_value, writer);
                    }
                    writer.push('"');
                }
                if !rule_paint_written {
                    writer.push_str(" style=\"");
                    encode_quoted_attribute_to_string(&rule_paint, writer);
                    writer.push('"');
                }
                if !has_children {
                    writer.push_str(" /");
                }
                writer.push('>');
                if matches!(style, OutputStyle::Pretty) {
                    writer.push('\n');
                }

                if has_children {
                    for &child_id in &self.children {
                        self.tree()[child_id].write_outer_html_in_style(writer, opts, nesting + 1);
                    }

                    if matches!(style, OutputStyle::Pretty) {
                        for _ in 0..nesting {
                            writer.push_str(INDENT);
                        }
                    }
                    writer.push_str("</");
                    writer.push_str(&data.name.local);
                    writer.push('>');
                    if matches!(style, OutputStyle::Pretty) {
                        writer.push('\n');
                    }
                }
            }
        }
    }
}
