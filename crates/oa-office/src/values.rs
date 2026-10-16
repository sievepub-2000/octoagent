//! Shared value types of the edit vocabulary (D4): colours, lenient enumerations and the small
//! closed sets every program's formatting uses.
//!
//! Two rules shape everything here:
//! * **One spelling in the schema, many on the way in.** The JSON Schema the model sees lists one
//!   canonical snake_case name per value; deserialisation also accepts the spellings models really
//!   write — any case, spaces or hyphens for underscores, listed synonyms, Chinese names.
//! * **Refuse, don't guess.** A value outside the set is an error that lists the canonical names,
//!   never a silent fallback to a default.
//!
//! Everything here is pure and OS-independent, so it is tested on every platform.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The comparison key of a name: trimmed, lower-cased, with spaces and hyphens turned into
/// underscores (runs collapse to one). `"Title Slide"`, `"title-slide"` and `"TITLE_SLIDE"` all
/// become `"title_slide"`.
pub fn normalize_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_sep = false;
    for c in raw.trim().chars() {
        if c == ' ' || c == '-' || c == '_' || c == '\u{3000}' {
            pending_sep = !out.is_empty();
            continue;
        }
        if pending_sep {
            out.push('_');
            pending_sep = false;
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// Declares a closed set of names as a Rust enum with a lenient `Deserialize`.
///
/// ```ignore
/// oa_office::lenient_enum! {
///     /// Paragraph alignment.
///     pub enum Alignment {
///         /// Flush left.
///         Left = "left" ["左", "左对齐"],
///         Center = "center" ["centre", "居中"],
///     }
/// }
/// ```
///
/// The generated type serialises as its canonical name, shows the canonical names as the schema's
/// `enum`, and deserialises any spelling whose [`normalize_name`] equals the canonical name's or a
/// synonym's. Anything else is refused with a message that lists the canonical names.
#[macro_export]
macro_rules! lenient_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $(
                $(#[$vmeta:meta])*
                $variant:ident = $canon:literal $([$($syn:literal),* $(,)?])?
            ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        $vis enum $name {
            $( $(#[$vmeta])* $variant, )+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The canonical name: what the schema lists and what serialisation writes.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $canon,)+
                }
            }

            /// Other spellings accepted for this value (besides case and separators).
            pub const fn synonyms(self) -> &'static [&'static str] {
                match self {
                    $($name::$variant => &[$($($syn),*)?],)+
                }
            }

            /// The canonical names, comma-separated, for error messages.
            pub fn names() -> String {
                Self::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(", ")
            }

            /// Read a value leniently (see [`lenient_enum!`]); unknown names are refused with the
            /// list of canonical names.
            pub fn parse(raw: &str) -> Result<Self, String> {
                let key = $crate::values::normalize_name(raw);
                for v in Self::ALL {
                    if $crate::values::normalize_name(v.as_str()) == key
                        || v.synonyms().iter().any(|s| $crate::values::normalize_name(s) == key)
                    {
                        return Ok(*v);
                    }
                }
                Err(format!(
                    "“{}” is not a valid {}; use one of: {}",
                    raw.trim(),
                    $crate::values::label_of(stringify!($name)),
                    Self::names()
                ))
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = String;
            fn from_str(s: &str) -> Result<Self, String> {
                Self::parse(s)
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl $crate::__serde::Serialize for $name {
            fn serialize<S: $crate::__serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> $crate::__serde::Deserialize<'de> for $name {
            fn deserialize<D: $crate::__serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let raw = <String as $crate::__serde::Deserialize>::deserialize(d)?;
                Self::parse(&raw).map_err(<D::Error as $crate::__serde::de::Error>::custom)
            }
        }

        impl $crate::__schemars::JsonSchema for $name {
            fn schema_name() -> ::std::borrow::Cow<'static, str> {
                stringify!($name).into()
            }
            fn schema_id() -> ::std::borrow::Cow<'static, str> {
                concat!(module_path!(), "::", stringify!($name)).into()
            }
            fn json_schema(_: &mut $crate::__schemars::SchemaGenerator) -> $crate::__schemars::Schema {
                // Built without `json!`: its recursive muncher hits the recursion limit on long
                // lists (PowerPoint's 140-odd animation effects).
                let names: ::std::vec::Vec<$crate::__serde_json::Value> =
                    [$($canon),+].iter().map(|s| $crate::__serde_json::Value::from(*s)).collect();
                let mut map = $crate::__serde_json::Map::new();
                map.insert("type".into(), "string".into());
                map.insert("enum".into(), $crate::__serde_json::Value::Array(names));
                $crate::__schemars::Schema::from(map)
            }
        }
    };
}

/// `TypeName` → `type name`, for messages ("not a valid chart type").
#[doc(hidden)]
pub fn label_of(type_name: &str) -> String {
    let mut out = String::new();
    for (i, c) in type_name.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push(' ');
        }
        out.extend(c.to_lowercase());
    }
    out
}

// ---------------------------------------------------------------------------
// Colour
// ---------------------------------------------------------------------------

/// A colour, written by the model as `"#RRGGBB"`, `"RRGGBB"`, `"#RGB"` or a name.
///
/// Every Office object model this crate drives stores colours as a Windows `COLORREF` (red in the
/// low byte) — Word `Font.Color`, Excel `Font.Color` / `Interior.Color`, PowerPoint and Publisher
/// `ColorFormat.RGB` — which is [`Color::bgr`]; Visio takes a formula, [`Color::visio_formula`].
/// Serialises as `"#RRGGBB"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    r: u8,
    g: u8,
    b: u8,
}

/// The colour names accepted besides hex, with their value and synonyms (Chinese names too).
/// The values are Office's "standard colours" where Office has one of that name.
const NAMED_COLORS: &[(&str, [u8; 3], &[&str])] = &[
    ("black", [0x00, 0x00, 0x00], &["黑", "黑色"]),
    ("white", [0xFF, 0xFF, 0xFF], &["白", "白色"]),
    ("gray", [0x80, 0x80, 0x80], &["grey", "灰", "灰色"]),
    (
        "dark_red",
        [0xC0, 0x00, 0x00],
        &["深红", "深红色", "暗红", "暗红色"],
    ),
    ("red", [0xFF, 0x00, 0x00], &["红", "红色"]),
    ("orange", [0xFF, 0xC0, 0x00], &["橙", "橙色"]),
    ("yellow", [0xFF, 0xFF, 0x00], &["黄", "黄色"]),
    ("light_green", [0x92, 0xD0, 0x50], &["浅绿", "浅绿色"]),
    ("green", [0x00, 0xB0, 0x50], &["绿", "绿色"]),
    ("dark_green", [0x00, 0x61, 0x00], &["深绿", "深绿色"]),
    (
        "light_blue",
        [0x00, 0xB0, 0xF0],
        &["浅蓝", "浅蓝色", "天蓝", "天蓝色"],
    ),
    ("blue", [0x00, 0x70, 0xC0], &["蓝", "蓝色"]),
    (
        "dark_blue",
        [0x00, 0x20, 0x60],
        &["深蓝", "深蓝色", "navy", "藏青", "藏青色"],
    ),
    ("purple", [0x70, 0x30, 0xA0], &["violet", "紫", "紫色"]),
    ("pink", [0xFF, 0x66, 0xCC], &["粉", "粉色", "粉红", "粉红色"]),
    ("brown", [0x99, 0x66, 0x33], &["棕", "棕色", "褐色"]),
];

impl Color {
    /// A colour from its red, green and blue parts.
    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b }
    }

    /// Read a colour: `#RRGGBB`, `RRGGBB`, `#RGB`, or one of [`Color::names`].
    pub fn parse(raw: &str) -> Result<Color, String> {
        let text = raw.trim();
        if let Some(hex) = text.strip_prefix('#') {
            if let Some(c) = from_hex(hex) {
                return Ok(c);
            }
        } else if text.len() == 6
            && let Some(c) = from_hex(text)
        {
            return Ok(c);
        }
        let key = normalize_name(text);
        let key = key
            .strip_suffix('色')
            .filter(|k| !k.is_empty())
            .map_or(key.as_str(), |k| k);
        for (name, [r, g, b], synonyms) in NAMED_COLORS {
            let hit = normalize_name(name) == key
                || synonyms.iter().any(|s| {
                    let s = normalize_name(s);
                    s == key || s.strip_suffix('色') == Some(key)
                });
            if hit {
                return Ok(Color::from_rgb(*r, *g, *b));
            }
        }
        Err(format!(
            "colour “{text}” must be #RRGGBB (e.g. #1F4E79), #RGB, or a colour name: {}",
            Color::names()
        ))
    }

    /// The colour names accepted (English canonical names; Chinese names such as 红, 深蓝 work too).
    pub fn names() -> String {
        NAMED_COLORS
            .iter()
            .map(|(n, _, _)| *n)
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Red, green and blue.
    pub const fn rgb(self) -> (u8, u8, u8) {
        (self.r, self.g, self.b)
    }

    /// The Windows `COLORREF` (`0x00BBGGRR`): what Word, Excel, PowerPoint and Publisher store.
    pub fn bgr(self) -> i32 {
        i32::from(self.r) | (i32::from(self.g) << 8) | (i32::from(self.b) << 16)
    }

    /// `#RRGGBB`, upper-case.
    pub fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Visio's cell formula for this colour, `RGB(r,g,b)`.
    pub fn visio_formula(self) -> String {
        format!("RGB({},{},{})", self.r, self.g, self.b)
    }

    /// The colour a Windows `COLORREF` stands for (the inverse of [`Color::bgr`]); `None` for
    /// values outside 24 bits (Office's "automatic" and "mixed" markers).
    pub fn from_bgr(value: i64) -> Option<Color> {
        if !(0..=0x00FF_FFFF).contains(&value) {
            return None;
        }
        let byte = |shift: u32| u8::try_from((value >> shift) & 0xFF).unwrap_or(0);
        Some(Color::from_rgb(byte(0), byte(8), byte(16)))
    }
}

/// Six or three hex digits (no `#`).
fn from_hex(hex: &str) -> Option<Color> {
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok();
    match hex.len() {
        6 => {
            let part = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            Some(Color::from_rgb(part(0)?, part(2)?, part(4)?))
        }
        3 => Some(Color::from_rgb(digit(0)? * 17, digit(1)? * 17, digit(2)? * 17)),
        _ => None,
    }
}

impl FromStr for Color {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        Color::parse(s)
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.hex())
    }
}

impl Serialize for Color {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.hex())
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Color::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl schemars::JsonSchema for Color {
    fn schema_name() -> Cow<'static, str> {
        "Color".into()
    }
    fn schema_id() -> Cow<'static, str> {
        concat!(module_path!(), "::Color").into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "Colour: \"#RRGGBB\" or a name (red, dark_blue, 深蓝 …).\n\n\"#RRGGBB\" (e.g. \"#C00000\"), \"#RGB\", or a name: black, white, gray, dark_red, red, orange, yellow, light_green, green, dark_green, light_blue, blue, dark_blue, purple, pink, brown (Chinese names such as 红, 深蓝 also work).",
            "examples": ["#C00000", "red"]
        })
    }
}

// ---------------------------------------------------------------------------
// Positions
// ---------------------------------------------------------------------------

/// A 1-based position, or the explicit end: `3` or `"end"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Position {
    /// 1-based position.
    Index(u32),
    /// After the last item.
    End,
}

impl Serialize for Position {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Position::Index(n) => s.serialize_u32(*n),
            Position::End => s.serialize_str("end"),
        }
    }
}

impl<'de> Deserialize<'de> for Position {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(u32),
            Text(String),
        }
        match Raw::deserialize(d)
            .map_err(|_| serde::de::Error::custom("a position must be a number (1 = first) or \"end\""))?
        {
            Raw::Number(n) => Ok(Position::Index(n)),
            // Not `normalize_name`: it would read the minus of "-1" as a separator.
            Raw::Text(t) => match t.trim().to_lowercase().as_str() {
                "end" | "last" | "末尾" | "最后" => Ok(Position::End),
                other => other.parse::<u32>().map(Position::Index).map_err(|_| {
                    serde::de::Error::custom(format!(
                        "“{t}” is not a position; give a number (1 = first) or \"end\""
                    ))
                }),
            },
        }
    }
}

impl schemars::JsonSchema for Position {
    fn schema_name() -> Cow<'static, str> {
        "Position".into()
    }
    fn schema_id() -> Cow<'static, str> {
        concat!(module_path!(), "::Position").into()
    }
    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "description": "A 1-based position, or \"end\".",
            "anyOf": [
                { "type": "integer", "minimum": 0 },
                { "type": "string", "enum": ["end"] }
            ]
        })
    }
}

// ---------------------------------------------------------------------------
// Formatting value sets
// ---------------------------------------------------------------------------

lenient_enum! {
    /// Horizontal alignment of a paragraph (or of a cell's text in Excel).
    pub enum Alignment {
        /// Flush left (ragged right).
        Left = "left" ["左", "左对齐", "靠左"],
        /// Centred.
        Center = "center" ["centre", "centered", "centred", "居中", "中间", "居中对齐"],
        /// Flush right.
        Right = "right" ["右", "右对齐", "靠右"],
        /// Both edges flush (the last line left).
        Justify = "justify" ["justified", "both", "两端对齐", "两端"],
        /// Both edges flush, every line including the last (分散对齐).
        Distribute = "distribute" ["distributed", "分散对齐", "分散"],
    }
}

lenient_enum! {
    /// Underline style.
    pub enum UnderlineStyle {
        /// No underline.
        None = "none" ["false", "off", "无", "无下划线"],
        /// One thin line.
        Single = "single" ["true", "on", "yes", "underline", "单线", "单下划线"],
        /// Two thin lines.
        Double = "double" ["双线", "双下划线"],
        /// One thick line.
        Thick = "thick" ["粗线"],
        /// Dotted line.
        Dotted = "dotted" ["dot", "点线", "点状"],
        /// Dashed line.
        Dash = "dash" ["dashed", "虚线"],
        /// Wavy line.
        Wavy = "wavy" ["wave", "波浪线"],
        /// Words only, not the spaces between them.
        Words = "words" ["words_only", "字下加线"],
    }
}

/// `underline`: `true` / `false` (a single line or none, as before) or a style name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Underline {
    /// `true` = single, `false` = none.
    On(bool),
    /// A named style.
    Style(UnderlineStyle),
}

impl Underline {
    /// The style this stands for: `true` is single, `false` is none.
    pub fn style(self) -> UnderlineStyle {
        match self {
            Underline::On(true) => UnderlineStyle::Single,
            Underline::On(false) => UnderlineStyle::None,
            Underline::Style(s) => s,
        }
    }
}

impl From<bool> for Underline {
    fn from(on: bool) -> Self {
        Underline::On(on)
    }
}

impl Serialize for Underline {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Underline::On(b) => s.serialize_bool(*b),
            Underline::Style(style) => style.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Underline {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Flag(bool),
            Text(String),
        }
        match Raw::deserialize(d).map_err(|_| {
            serde::de::Error::custom(format!(
                "underline must be true, false or a style: {}",
                UnderlineStyle::names()
            ))
        })? {
            Raw::Flag(b) => Ok(Underline::On(b)),
            Raw::Text(t) => UnderlineStyle::parse(&t)
                .map(Underline::Style)
                .map_err(serde::de::Error::custom),
        }
    }
}

impl schemars::JsonSchema for Underline {
    fn schema_name() -> Cow<'static, str> {
        "Underline".into()
    }
    fn schema_id() -> Cow<'static, str> {
        concat!(module_path!(), "::Underline").into()
    }
    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let style = generator.subschema_for::<UnderlineStyle>();
        schemars::json_schema!({
            "description": "true (single line), false (none), or a style.",
            "anyOf": [ { "type": "boolean" }, style ]
        })
    }
}

lenient_enum! {
    /// Capital letters.
    pub enum Caps {
        /// As typed.
        None = "none" ["normal", "off"],
        /// Small capitals.
        Small = "small" ["small_caps", "smallcaps", "小型大写字母"],
        /// All capitals.
        All = "all" ["all_caps", "allcaps", "upper", "uppercase", "全部大写"],
    }
}

lenient_enum! {
    /// East Asian emphasis marks (着重号).
    pub enum Emphasis {
        /// No mark.
        None = "none" ["无"],
        /// A dot above each character.
        Dot = "dot" ["着重号", "点"],
        /// A small circle above each character.
        Circle = "circle" ["圈", "圆圈"],
        /// A comma-shaped mark above each character.
        Comma = "comma" ["逗号"],
        /// A dot below each character.
        UnderDot = "under_dot" ["dot_below", "下点"],
    }
}

lenient_enum! {
    /// How `line_spacing_pt` is applied.
    pub enum LineRule {
        /// Exactly this many points, whatever the font size.
        Exact = "exact" ["exactly", "固定值"],
        /// At least this many points; larger text grows the line.
        AtLeast = "at_least" ["minimum", "最小值"],
    }
}

lenient_enum! {
    /// Highlighter colours (Word's marker pen, `WdColorIndex`).
    pub enum Highlight {
        /// Remove the highlight.
        None = "none" ["no_highlight", "无"],
        Yellow = "yellow" ["黄", "黄色"],
        BrightGreen = "bright_green" ["green", "鲜绿", "鲜绿色", "绿", "绿色"],
        Turquoise = "turquoise" ["cyan", "青绿", "青绿色"],
        Pink = "pink" ["magenta", "粉红", "粉红色"],
        Blue = "blue" ["蓝", "蓝色"],
        Red = "red" ["红", "红色"],
        DarkBlue = "dark_blue" ["深蓝", "深蓝色"],
        Teal = "teal" ["青色"],
        DarkGreen = "dark_green" ["深绿", "深绿色"],
        Violet = "violet" ["紫", "紫色"],
        DarkRed = "dark_red" ["深红", "深红色"],
        DarkYellow = "dark_yellow" ["深黄", "深黄色"],
        Gray50 = "gray50" ["gray", "grey", "gray_50", "灰色", "灰"],
        Gray25 = "gray25" ["gray_25", "light_gray", "浅灰", "浅灰色"],
        Black = "black" ["黑", "黑色"],
        White = "white" ["白", "白色"],
    }
}

lenient_enum! {
    /// Page or slide orientation.
    pub enum Orientation {
        /// Taller than wide.
        Portrait = "portrait" ["vertical", "纵向", "竖向"],
        /// Wider than tall.
        Landscape = "landscape" ["horizontal", "横向"],
    }
}

lenient_enum! {
    /// Border of Excel cells.
    pub enum BorderWeight {
        /// The thinnest line.
        Hairline = "hairline" ["极细"],
        /// Thin lines (Excel's default border).
        Thin = "thin" ["细", "细线"],
        /// Medium lines.
        Medium = "medium" ["中", "中等"],
        /// Thick lines.
        Thick = "thick" ["粗", "粗线"],
        /// No border: removes the borders of the range.
        None = "none" ["无", "无边框"],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_normalize_case_spaces_and_hyphens() {
        assert_eq!(normalize_name("  Title Slide "), "title_slide");
        assert_eq!(normalize_name("title-slide"), "title_slide");
        assert_eq!(normalize_name("TITLE__SLIDE"), "title_slide");
        assert_eq!(normalize_name("居中"), "居中");
    }

    #[test]
    fn hex_colours_convert_to_colorref_byte_order() {
        let red = Color::parse("#FF0000").unwrap();
        assert_eq!(red.bgr(), 0x0000_00FF, "red lives in the low byte");
        assert_eq!(Color::parse("#0000FF").unwrap().bgr(), 0x00FF_0000);
        assert_eq!(Color::parse("00FF00").unwrap().bgr(), 0x0000_FF00);
        assert_eq!(Color::parse("#FFC7CE").unwrap().bgr(), 0x00CE_C7FF);
        assert_eq!(Color::parse(" #c00000 ").unwrap().hex(), "#C00000");
        assert_eq!(Color::parse("#f00").unwrap(), red, "#RGB doubles each digit");
        assert_eq!(Color::parse("#1F4E79").unwrap().rgb(), (0x1F, 0x4E, 0x79));
        assert_eq!(
            Color::parse("#FFFFFF").unwrap().visio_formula(),
            "RGB(255,255,255)"
        );
    }

    #[test]
    fn colour_names_and_chinese_names_are_accepted() {
        assert_eq!(Color::parse("red").unwrap().hex(), "#FF0000");
        assert_eq!(Color::parse("Red").unwrap().hex(), "#FF0000");
        assert_eq!(Color::parse("红").unwrap().hex(), "#FF0000");
        assert_eq!(Color::parse("红色").unwrap().hex(), "#FF0000");
        assert_eq!(Color::parse("深蓝").unwrap().hex(), "#002060");
        assert_eq!(Color::parse("dark blue").unwrap().hex(), "#002060");
        assert_eq!(Color::parse("Dark-Red").unwrap().hex(), "#C00000");
        assert_eq!(Color::parse("grey").unwrap(), Color::parse("灰").unwrap());
        for name in ["绿", "蓝", "黑", "白", "黄", "橙", "紫", "深红"] {
            assert!(Color::parse(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn malformed_colours_are_refused_with_the_accepted_forms() {
        for bad in ["#12345", "reddish", "", "#GGGGGG", "fff", "rgb(1,2,3)"] {
            let e = Color::parse(bad).unwrap_err();
            assert!(e.contains("#RRGGBB"), "{bad}: {e}");
            assert!(e.contains("dark_blue"), "the names are listed: {e}");
        }
    }

    #[test]
    fn colours_serialize_as_hex_and_deserialize_leniently() {
        let c: Color = serde_json::from_value(serde_json::json!("深红")).unwrap();
        assert_eq!(serde_json::to_value(c).unwrap(), serde_json::json!("#C00000"));
        let e = serde_json::from_value::<Color>(serde_json::json!("notacolor")).unwrap_err();
        assert!(e.to_string().contains("must be #RRGGBB"), "{e}");
        assert_eq!(Color::from_bgr(0x0000_00FF), Some(Color::from_rgb(255, 0, 0)));
        assert_eq!(Color::from_bgr(9_999_999 * 10), None);
        assert_eq!(Color::from_bgr(-1), None);
    }

    #[test]
    fn lenient_enums_accept_spellings_and_refuse_unknown_names() {
        assert_eq!(Alignment::parse("Center").unwrap(), Alignment::Center);
        assert_eq!(Alignment::parse("centre").unwrap(), Alignment::Center);
        assert_eq!(Alignment::parse("both").unwrap(), Alignment::Justify);
        assert_eq!(Alignment::parse("居中").unwrap(), Alignment::Center);
        assert_eq!(Alignment::parse("分散对齐").unwrap(), Alignment::Distribute);
        let e = Alignment::parse("middle").unwrap_err();
        assert!(e.contains("middle"), "{e}");
        assert!(
            e.contains("left, center, right, justify, distribute"),
            "the canonical names are listed: {e}"
        );
        assert!(e.contains("alignment"), "the kind is named: {e}");
        assert_eq!(BorderWeight::parse("THICK").unwrap(), BorderWeight::Thick);
        assert!(BorderWeight::parse("thick-dashed").is_err());
        assert_eq!(Orientation::parse("横向").unwrap(), Orientation::Landscape);
        assert!(Orientation::parse("diagonal").is_err());
        assert_eq!(Highlight::parse("green").unwrap(), Highlight::BrightGreen);
        assert_eq!(Highlight::parse("gray").unwrap(), Highlight::Gray50);
    }

    #[test]
    fn lenient_enums_serialize_canonically_and_show_the_names_in_the_schema() {
        let a: Alignment = serde_json::from_value(serde_json::json!("Justified")).unwrap();
        assert_eq!(serde_json::to_value(a).unwrap(), serde_json::json!("justify"));
        let schema = serde_json::to_value(schemars::schema_for!(Alignment)).unwrap();
        assert_eq!(
            schema["enum"],
            serde_json::json!(["left", "center", "right", "justify", "distribute"])
        );
        let e = serde_json::from_value::<Alignment>(serde_json::json!("middle")).unwrap_err();
        assert!(e.to_string().contains("use one of"), "{e}");
    }

    #[test]
    fn underline_takes_the_old_booleans_and_the_new_styles() {
        let on: Underline = serde_json::from_value(serde_json::json!(true)).unwrap();
        assert_eq!(on.style(), UnderlineStyle::Single);
        let off: Underline = serde_json::from_value(serde_json::json!(false)).unwrap();
        assert_eq!(off.style(), UnderlineStyle::None);
        let wavy: Underline = serde_json::from_value(serde_json::json!("Wavy")).unwrap();
        assert_eq!(wavy, Underline::Style(UnderlineStyle::Wavy));
        let quoted: Underline = serde_json::from_value(serde_json::json!("true")).unwrap();
        assert_eq!(
            quoted.style(),
            UnderlineStyle::Single,
            "a quoted flag still works"
        );
        assert_eq!(serde_json::to_value(on).unwrap(), serde_json::json!(true));
        let e = serde_json::from_value::<Underline>(serde_json::json!("zigzag")).unwrap_err();
        assert!(e.to_string().contains("wavy"), "{e}");
        let e = serde_json::from_value::<Underline>(serde_json::json!(3)).unwrap_err();
        assert!(e.to_string().contains("true, false or a style"), "{e}");
    }

    #[test]
    fn positions_are_numbers_or_the_end() {
        let p: Position = serde_json::from_value(serde_json::json!(3)).unwrap();
        assert_eq!(p, Position::Index(3));
        let p: Position = serde_json::from_value(serde_json::json!("end")).unwrap();
        assert_eq!(p, Position::End);
        let p: Position = serde_json::from_value(serde_json::json!("End")).unwrap();
        assert_eq!(p, Position::End);
        let p: Position = serde_json::from_value(serde_json::json!("4")).unwrap();
        assert_eq!(p, Position::Index(4), "a quoted number is still a number");
        assert!(serde_json::from_value::<Position>(serde_json::json!("middle")).is_err());
        assert!(serde_json::from_value::<Position>(serde_json::json!("-1")).is_err());
        assert!(serde_json::from_value::<Position>(serde_json::json!(-1)).is_err());
        assert_eq!(
            serde_json::to_value(Position::End).unwrap(),
            serde_json::json!("end")
        );
    }

    #[test]
    fn type_names_read_as_words() {
        assert_eq!(label_of("ChartType"), "chart type");
        assert_eq!(label_of("Alignment"), "alignment");
    }
}
