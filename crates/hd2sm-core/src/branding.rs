//! The public site's own look (white label): a logo, colours, a tagline and footer links for the whole
//! site, and a banner and accent colour per server. Pure parts: the settings and their checks, the image
//! check, colour contrast, and the stylesheet the public site serves from them.
//!
//! Nothing here becomes markup or inline style. Images are files hd2sm stored after [`inspect_image`]
//! (PNG, JPEG or WebP, read from their bytes; never SVG, which can carry scripts), named by their SHA-256
//! ([`is_image_name`]). Colours are `#rrggbb` only, so the stylesheet cannot carry anything else.

use serde::{Deserialize, Serialize};

/// The largest image accepted.
pub const IMAGE_MAX_BYTES: usize = 512 * 1024;
/// The largest width or height accepted.
pub const IMAGE_MAX_SIDE: u32 = 4096;
pub const TAGLINE_MAX: usize = 120;
pub const FOOTER_MAX: usize = 300;
pub const LINKS_MAX: usize = 4;
pub const LINK_LABEL_MAX: usize = 40;
/// Text against its background below this contrast is refused (WCAG's minimum for large text).
pub const CONTRAST_MIN: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    Jpeg,
    Webp,
}

impl ImageKind {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }

    pub fn from_extension(extension: &str) -> Option<Self> {
        match extension {
            "png" => Some(Self::Png),
            "jpg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageInfo {
    pub kind: ImageKind,
    pub width: u32,
    pub height: u32,
}

fn be16(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes([
        *b.get(at)?,
        *b.get(at + 1)?,
    ])))
}

fn le16(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes([
        *b.get(at)?,
        *b.get(at + 1)?,
    ])))
}

fn le24(b: &[u8], at: usize) -> Option<u32> {
    Some(
        u32::from(*b.get(at)?) | u32::from(*b.get(at + 1)?) << 8 | u32::from(*b.get(at + 2)?) << 16,
    )
}

fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.get(12..16)? != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(b.get(16..20)?.try_into().ok()?);
    let h = u32::from_be_bytes(b.get(20..24)?.try_into().ok()?);
    Some((w, h))
}

fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        while *b.get(at)? == 0xFF && *b.get(at + 1)? == 0xFF {
            at += 1;
        }
        if *b.get(at)? != 0xFF {
            return None;
        }
        let marker = *b.get(at + 1)?;
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            at += 2;
            continue;
        }
        let len = be16(b, at + 2)? as usize;
        if len < 2 {
            return None;
        }
        let frame = (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if frame {
            return Some((be16(b, at + 7)?, be16(b, at + 5)?));
        }
        at += 2 + len;
    }
}

fn webp_size(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8 " => {
            if b.get(23..26)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            Some((le16(b, 26)? & 0x3FFF, le16(b, 28)? & 0x3FFF))
        }
        b"VP8L" => {
            if *b.get(20)? != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes(b.get(21..25)?.try_into().ok()?);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => Some((le24(b, 24)? + 1, le24(b, 27)? + 1)),
        _ => None,
    }
}

/// What an uploaded image is, read from its bytes: PNG, JPEG or WebP within the size limits.
pub fn inspect_image(bytes: &[u8]) -> Result<ImageInfo, String> {
    if bytes.len() > IMAGE_MAX_BYTES {
        return Err(format!("an image is at most {} KB", IMAGE_MAX_BYTES / 1024));
    }
    let (kind, size) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        (ImageKind::Png, png_size(bytes))
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        (ImageKind::Jpeg, jpeg_size(bytes))
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        (ImageKind::Webp, webp_size(bytes))
    } else {
        return Err("only PNG, JPEG or WebP images (not SVG or others)".to_owned());
    };
    let Some((width, height)) = size else {
        return Err(format!(
            "that {} image could not be read",
            kind.extension().to_uppercase()
        ));
    };
    if width == 0 || height == 0 || width > IMAGE_MAX_SIDE || height > IMAGE_MAX_SIDE {
        return Err(format!(
            "an image is at most {IMAGE_MAX_SIDE}×{IMAGE_MAX_SIDE} pixels (this one is {width}×{height})"
        ));
    }
    Ok(ImageInfo {
        kind,
        width,
        height,
    })
}

/// The name a stored image has: 64 lower-case hex digits (its SHA-256) and its extension.
pub fn is_image_name(name: &str) -> bool {
    match name.split_once('.') {
        Some((hash, extension)) => {
            hash.len() == 64
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && ImageKind::from_extension(extension).is_some()
        }
        None => false,
    }
}

/// A colour as `#rrggbb` (lower case).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Color(String);

impl Color {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim().to_ascii_lowercase();
        let ok = text.len() == 7
            && text.starts_with('#')
            && text[1..].bytes().all(|b| b.is_ascii_hexdigit());
        if ok {
            Ok(Self(text))
        } else {
            Err(format!("{text:?} is not a colour like #2f5d8a"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn channels(&self) -> [f64; 3] {
        let v =
            |i: usize| f64::from(u8::from_str_radix(&self.0[i..i + 2], 16).unwrap_or(0)) / 255.0;
        [v(1), v(3), v(5)]
    }

    /// Relative luminance (WCAG 2).
    pub fn luminance(&self) -> f64 {
        let linear = |c: f64| {
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let [r, g, b] = self.channels().map(linear);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// Contrast ratio with another colour, 1 to 21 (WCAG 2).
    pub fn contrast(&self, other: &Color) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

impl TryFrom<String> for Color {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        Self::parse(&value)
    }
}

impl From<Color> for String {
    fn from(color: Color) -> String {
        color.0
    }
}

/// The site's colours; each left out keeps hd2sm's own (which follow the visitor's light or dark mode).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Theme {
    /// Links, highlights and borders of hovered cards.
    pub accent: Option<Color>,
    /// The page.
    pub background: Option<Color>,
    /// The header, cards and tables.
    pub panel: Option<Color>,
    pub text: Option<Color>,
    /// Hints and secondary text.
    pub muted: Option<Color>,
}

impl Theme {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FooterLink {
    pub label: String,
    pub url: String,
}

/// The whole public site's look.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteBranding {
    /// A stored image ([`is_image_name`]), shown in the header and as the tab icon.
    pub logo: Option<String>,
    /// A line under the title.
    pub tagline: String,
    /// A line in the footer, in place of "Run with hd2sm".
    pub footer: String,
    pub links: Vec<FooterLink>,
    pub theme: Theme,
}

fn one_line(text: &str, max: usize, what: &str) -> Result<String, String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > max {
        return Err(format!("the {what} is at most {max} characters"));
    }
    Ok(text)
}

fn check_contrast(theme: &Theme) -> Result<(), String> {
    let pairs = [
        (&theme.text, &theme.background, "the text on the background"),
        (&theme.text, &theme.panel, "the text on panels"),
        (&theme.accent, &theme.background, "links on the background"),
        (
            &theme.muted,
            &theme.background,
            "secondary text on the background",
        ),
    ];
    for (front, back, what) in pairs {
        if let (Some(front), Some(back)) = (front, back) {
            let ratio = front.contrast(back);
            if ratio < CONTRAST_MIN {
                return Err(format!(
                    "{what} would be hard to read (contrast {ratio:.1}:1; at least {CONTRAST_MIN}:1, better 4.5:1)"
                ));
            }
        }
    }
    Ok(())
}

impl SiteBranding {
    /// Tidies the texts and checks lengths, links, the logo's name and the colours' contrast.
    pub fn checked(mut self) -> Result<Self, String> {
        self.tagline = one_line(&self.tagline, TAGLINE_MAX, "tagline")?;
        self.footer = one_line(&self.footer, FOOTER_MAX, "footer line")?;
        if self.links.len() > LINKS_MAX {
            return Err(format!("at most {LINKS_MAX} footer links"));
        }
        for link in &mut self.links {
            link.label = one_line(&link.label, LINK_LABEL_MAX, "link's label")?;
            link.url = link.url.trim().to_owned();
            if link.label.is_empty() {
                return Err("each footer link needs a label".to_owned());
            }
            crate::mods::check_https_url(&link.url)?;
        }
        if let Some(logo) = &self.logo
            && !is_image_name(logo)
        {
            return Err("that is not an uploaded image".to_owned());
        }
        check_contrast(&self.theme)?;
        Ok(self)
    }
}

/// A server page's own look; each part left out uses the site's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerBranding {
    /// A stored image shown at the top of its page.
    pub banner: Option<String>,
    pub accent: Option<Color>,
}

impl ServerBranding {
    pub fn checked(self, site: &Theme) -> Result<Self, String> {
        if let Some(banner) = &self.banner
            && !is_image_name(banner)
        {
            return Err("that is not an uploaded image".to_owned());
        }
        if let (Some(accent), Some(background)) = (&self.accent, &site.background) {
            check_contrast(&Theme {
                accent: Some(accent.clone()),
                background: Some(background.clone()),
                ..Theme::default()
            })?;
        }
        Ok(self)
    }
}

fn variables(theme: &Theme) -> String {
    let mut out = String::new();
    for (name, value) in [
        ("--accent", &theme.accent),
        ("--bg", &theme.background),
        ("--panel", &theme.panel),
        ("--text", &theme.text),
        ("--muted", &theme.muted),
    ] {
        if let Some(value) = value {
            out.push_str(&format!(" {name}: {};", value.as_str()));
        }
    }
    if let Some(background) = &theme.background {
        let scheme = if background.luminance() > 0.4 {
            "light"
        } else {
            "dark"
        };
        out.push_str(&format!(" color-scheme: {scheme};"));
    }
    out
}

/// The stylesheet for the site's colours (and a server's accent), loaded after hd2sm's own. The colours
/// apply in the visitor's light and dark mode alike.
pub fn theme_css(site: &Theme, server: Option<&ServerBranding>) -> String {
    let mut theme = site.clone();
    if let Some(accent) = server.and_then(|s| s.accent.clone()) {
        theme.accent = Some(accent);
    }
    let mut css = String::from("/* The site's own colours (hd2sm public site settings). */\n");
    if !theme.is_empty() {
        let vars = variables(&theme);
        css.push_str(&format!(":root {{{vars} }}\n"));
        css.push_str(&format!(
            "@media (prefers-color-scheme: dark) {{ :root {{{vars} }} }}\n"
        ));
    }
    css
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn png(width: u32, height: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend(width.to_be_bytes());
        b.extend(height.to_be_bytes());
        b.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
        b
    }

    #[test]
    fn images_are_read_from_their_bytes() {
        let info = inspect_image(&png(200, 80)).unwrap();
        assert_eq!(
            (info.kind, info.width, info.height),
            (ImageKind::Png, 200, 80)
        );

        // JPEG: an APP0 segment, then the frame header.
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00];
        jpeg.extend([0xFF, 0xC0, 0x00, 0x11, 0x08, 0x01, 0x2C, 0x02, 0x58, 0x03]);
        let info = inspect_image(&jpeg).unwrap();
        assert_eq!(
            (info.kind, info.width, info.height),
            (ImageKind::Jpeg, 600, 300)
        );

        let mut lossless = b"RIFF\0\0\0\0WEBPVP8L\0\0\0\0\x2f".to_vec();
        let bits: u32 = (64 - 1) | ((32 - 1) << 14);
        lossless.extend(bits.to_le_bytes());
        assert_eq!(inspect_image(&lossless).unwrap().width, 64);
        let mut lossy = b"RIFF\0\0\0\0WEBPVP8 \0\0\0\0\0\0\0\x9d\x01\x2a".to_vec();
        lossy.extend(100u16.to_le_bytes());
        lossy.extend(50u16.to_le_bytes());
        assert_eq!(inspect_image(&lossy).unwrap().height, 50);
        let mut extended = b"RIFF\0\0\0\0WEBPVP8X\0\0\0\0\0\0\0\0".to_vec();
        extended.extend([0x1F, 0x00, 0x00, 0x0F, 0x00, 0x00]);
        assert_eq!(inspect_image(&extended).unwrap().width, 32);

        for refused in [
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script/></svg>".to_vec(),
            b"GIF89a".to_vec(),
            png(5000, 10),
            png(0, 10),
            b"\x89PNG\r\n\x1a\n".to_vec(),
            vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x00],
            vec![0u8; IMAGE_MAX_BYTES + 1],
        ] {
            assert!(
                inspect_image(&refused).is_err(),
                "{:?}",
                &refused[..refused.len().min(12)]
            );
        }
    }

    #[test]
    fn image_names() {
        let hash = "a".repeat(64);
        assert!(is_image_name(&format!("{hash}.png")));
        assert!(is_image_name(&format!("{hash}.webp")));
        for bad in [
            format!("{hash}.svg"),
            format!("{}.png", "A".repeat(64)),
            format!("{}.png", "a".repeat(63)),
            "../x.png".to_owned(),
            format!("{hash}.png.exe"),
            hash.clone(),
        ] {
            assert!(!is_image_name(&bad), "{bad}");
        }
    }

    #[test]
    fn colours_and_contrast() {
        let black = Color::parse("#000000").unwrap();
        let white = Color::parse(" #FFFFFF ").unwrap();
        assert_eq!(white.as_str(), "#ffffff");
        assert!((black.contrast(&white) - 21.0).abs() < 0.01);
        assert!((white.contrast(&white) - 1.0).abs() < 0.01);
        for bad in ["red", "#fff", "#12345g", "#1234567", "url(x)", "#000000;}"] {
            assert!(Color::parse(bad).is_err(), "{bad}");
        }
        let unreadable = SiteBranding {
            theme: Theme {
                text: Some(Color::parse("#777777").unwrap()),
                background: Some(Color::parse("#888888").unwrap()),
                ..Theme::default()
            },
            ..SiteBranding::default()
        };
        let error = unreadable.checked().unwrap_err();
        assert!(error.contains("hard to read"), "{error}");
    }

    #[test]
    fn site_settings_are_checked() {
        let site = SiteBranding {
            tagline: "  Clan   servers ".to_owned(),
            links: vec![FooterLink {
                label: "Discord".to_owned(),
                url: " https://example.org/discord ".to_owned(),
            }],
            ..SiteBranding::default()
        }
        .checked()
        .unwrap();
        assert_eq!(site.tagline, "Clan servers");
        assert_eq!(site.links[0].url, "https://example.org/discord");
        let refused = |site: SiteBranding| site.checked().is_err();
        assert!(refused(SiteBranding {
            links: vec![FooterLink {
                label: "x".into(),
                url: "javascript:alert(1)".into()
            }],
            ..SiteBranding::default()
        }));
        assert!(refused(SiteBranding {
            logo: Some("../../secret.png".into()),
            ..SiteBranding::default()
        }));
        assert!(refused(SiteBranding {
            tagline: "x".repeat(TAGLINE_MAX + 1),
            ..SiteBranding::default()
        }));
        assert!(refused(SiteBranding {
            links: vec![
                FooterLink {
                    label: "a".into(),
                    url: "https://example.org".into()
                };
                LINKS_MAX + 1
            ],
            ..SiteBranding::default()
        }));
    }

    #[test]
    fn the_stylesheet() {
        assert!(!theme_css(&Theme::default(), None).contains(":root"));
        let theme = Theme {
            accent: Some(Color::parse("#cc0000").unwrap()),
            background: Some(Color::parse("#101010").unwrap()),
            ..Theme::default()
        };
        let css = theme_css(&theme, None);
        assert!(
            css.contains(":root { --accent: #cc0000; --bg: #101010; color-scheme: dark; }"),
            "{css}"
        );
        assert!(css.contains("@media (prefers-color-scheme: dark)"));
        let server = ServerBranding {
            accent: Some(Color::parse("#00aa55").unwrap()),
            banner: None,
        };
        let css = theme_css(&theme, Some(&server));
        assert!(
            css.contains("--accent: #00aa55;") && !css.contains("#cc0000"),
            "{css}"
        );
    }
}
