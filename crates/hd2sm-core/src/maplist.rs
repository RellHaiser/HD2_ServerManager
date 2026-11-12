//! The map catalogue of an instance, read from its `mpmaplist.txt` (`docs/02-plan.md` §8.2).
//!
//! The file is XML-like: `<GAMESTYLE type="…">` sections holding `<MAP name="…" dir="…">` entries, with
//! nested `ALLOWEDITEMS`/`ITEM` and other elements in between. Hand-edited copies are often not
//! well-formed, so this is a forgiving tag scanner, not an XML parser: it reads tags in document order,
//! regardless of line breaks, quoting style or letter case, and attaches each `MAP` to the most recent
//! `GAMESTYLE`. Callers decode the file with [`crate::text::decode_cp1252`] first.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::console::{MapName, ValueError};
use crate::model::Style;

/// One `<MAP>` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogMap {
    pub name: String,
    pub dir: Option<String>,
}

impl CatalogMap {
    /// The name as a rotation entry, or why the console cannot take it.
    pub fn map_name(&self) -> Result<MapName, ValueError> {
        MapName::new(self.name.clone())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapCatalog {
    styles: BTreeMap<Style, Vec<CatalogMap>>,
    /// `GAMESTYLE` types the game's four styles do not cover.
    unknown_styles: Vec<String>,
}

impl MapCatalog {
    pub fn maps(&self, style: Style) -> &[CatalogMap] {
        self.styles.get(&style).map_or(&[], Vec::as_slice)
    }

    /// Map names are compared without regard to case (they name folders on Windows).
    pub fn contains(&self, style: Style, name: &str) -> bool {
        self.maps(style)
            .iter()
            .any(|map| map.name.eq_ignore_ascii_case(name))
    }

    /// Rotation entries that the catalogue does not list for `style`.
    pub fn missing<'a>(&self, style: Style, rotation: &'a [MapName]) -> Vec<&'a MapName> {
        rotation
            .iter()
            .filter(|map| !self.contains(style, map.as_str()))
            .collect()
    }

    pub fn unknown_styles(&self) -> &[String] {
        &self.unknown_styles
    }

    pub fn total_maps(&self) -> usize {
        self.styles.values().map(Vec::len).sum()
    }
}

enum Section {
    Known(Style),
    Unknown,
}

pub fn parse_mpmaplist(text: &str) -> MapCatalog {
    let mut catalog = MapCatalog::default();
    let mut section: Option<Section> = None;
    for tag in Tags::new(text) {
        if tag.name.eq_ignore_ascii_case("gamestyle") {
            if tag.closing {
                section = None;
                continue;
            }
            let kind = tag.attr("type").unwrap_or("");
            section = Some(match Style::from_mpmaplist_tag(kind) {
                Some(style) => Section::Known(style),
                None => {
                    if !catalog.unknown_styles.iter().any(|s| s == kind) {
                        catalog.unknown_styles.push(kind.to_owned());
                    }
                    Section::Unknown
                }
            });
        } else if tag.name.eq_ignore_ascii_case("map") && !tag.closing {
            let (Some(Section::Known(style)), Some(name)) = (&section, tag.attr("name")) else {
                continue;
            };
            if name.is_empty() || catalog.contains(*style, name) {
                continue;
            }
            catalog.styles.entry(*style).or_default().push(CatalogMap {
                name: name.to_owned(),
                dir: tag.attr("dir").filter(|d| !d.is_empty()).map(str::to_owned),
            });
        }
    }
    catalog
}

struct Tag<'a> {
    name: &'a str,
    closing: bool,
    attrs: Vec<(&'a str, &'a str)>,
}

impl<'a> Tag<'a> {
    fn attr(&self, key: &str) -> Option<&'a str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| *v)
    }
}

/// Iterates over the tags of a document. Only ASCII bytes are compared, so slicing at the positions
/// found always lands on character boundaries.
struct Tags<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> Tags<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, pos: 0 }
    }
}

impl<'a> Iterator for Tags<'a> {
    type Item = Tag<'a>;

    fn next(&mut self) -> Option<Tag<'a>> {
        loop {
            let open = self.pos + self.text[self.pos..].find('<')?;
            let mut start = open + 1;
            let rest = &self.text[start..];
            if rest.starts_with("!--") {
                self.pos = rest
                    .find("-->")
                    .map_or(self.text.len(), |end| start + end + 3);
                continue;
            }
            let closing = rest.starts_with('/');
            if closing {
                start += 1;
            }
            let name_len = self.text[start..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(self.text.len() - start);
            if name_len == 0 {
                // `<?xml`, `< ` or stray text: not a tag we read.
                self.pos = start;
                continue;
            }
            let name = &self.text[start..start + name_len];
            let (attrs, end) = read_attrs(self.text, start + name_len);
            self.pos = end;
            return Some(Tag {
                name,
                closing,
                attrs,
            });
        }
    }
}

/// Reads `key="value"` pairs up to the end of the tag; returns them and the position after the tag.
fn read_attrs(text: &str, mut i: usize) -> (Vec<(&str, &str)>, usize) {
    let bytes = text.as_bytes();
    let mut attrs = Vec::new();
    let skip_space = |i: &mut usize| {
        while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    loop {
        skip_space(&mut i);
        match bytes.get(i) {
            None => return (attrs, i),
            Some(b'>') => return (attrs, i + 1),
            // A new tag before this one closed: leave it for the next call.
            Some(b'<') => return (attrs, i),
            Some(b'/') => {
                i += 1;
                continue;
            }
            Some(_) => {}
        }
        let key_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'>' | b'/' | b'<')
        {
            i += 1;
        }
        let key = &text[key_start..i];
        skip_space(&mut i);
        if bytes.get(i) != Some(&b'=') {
            if key.is_empty() {
                i += 1;
            } else {
                attrs.push((key, ""));
            }
            continue;
        }
        i += 1;
        skip_space(&mut i);
        let value = match bytes.get(i) {
            Some(&quote @ (b'"' | b'\'')) => {
                let value_start = i + 1;
                i = value_start;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let value = &text[value_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                value
            }
            _ => {
                let value_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                &text[value_start..i]
            }
        };
        attrs.push((key, value.trim()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<MAP_LIST>
    <!-- a <MAP name="Commented"> entry -->
    <MAP name="Orphan" dir="Orphan_mp">
    <GAMESTYLE  type="deathmatch">
        <MAP  name="Desert1"  dir="Desert1_mp">
            <ALLOWEDITEMS  version="0.1">
                <ITEM  item_id="0"  item_num="1"  ammo_num="10"/>
            </ALLOWEDITEMS>
        </MAP>
        <map name='Harbour' dir='Harbour_mp'></map><MAP name="Forest2"
             dir="Forest2_mp">
        <MAP name="desert1" dir="Duplicate_mp">
    </GAMESTYLE>
    <GAMESTYLE type="teamplay"><MAP name="Village" dir="Village_mp"></MAP></GAMESTYLE>
    <GAMESTYLE type="hd2multiplayer">
        <MAP name="Bridge(Night)" dir="Bridge_n"><OBJECTIVE text="x > y"/></MAP>
    </GAMESTYLE>
    <GAMESTYLE type="capture">
        <MAP name="Flags" dir="Flags_mp">
    </GAMESTYLE>
    <GAMESTYLE type="cooperative">
        <MAP name="2ndRun" dir="Run2">
        <MAP name="Canyon" dir="">
    </GAMESTYLE>
</MAP_LIST>
"#;

    fn names(catalog: &MapCatalog, style: Style) -> Vec<&str> {
        catalog
            .maps(style)
            .iter()
            .map(|m| m.name.as_str())
            .collect()
    }

    #[test]
    fn reads_every_style() {
        let catalog = parse_mpmaplist(SAMPLE);
        assert_eq!(
            names(&catalog, Style::Deathmatch),
            ["Desert1", "Harbour", "Forest2"]
        );
        assert_eq!(names(&catalog, Style::Occupation), ["Village"]);
        assert_eq!(names(&catalog, Style::Objectives), ["Bridge(Night)"]);
        assert_eq!(names(&catalog, Style::Cooperative), ["2ndRun", "Canyon"]);
        assert_eq!(catalog.unknown_styles(), ["capture"]);
        assert_eq!(catalog.total_maps(), 7);
        assert_eq!(
            catalog.maps(Style::Deathmatch)[2].dir.as_deref(),
            Some("Forest2_mp")
        );
        assert_eq!(catalog.maps(Style::Cooperative)[1].dir, None);
    }

    #[test]
    fn rotation_checks() {
        let catalog = parse_mpmaplist(SAMPLE);
        assert!(catalog.contains(Style::Deathmatch, "HARBOUR"));
        assert!(!catalog.contains(Style::Occupation, "Harbour"));
        let rotation = [
            MapName::new("Harbour").unwrap(),
            MapName::new("Village").unwrap(),
        ];
        let missing: Vec<_> = catalog
            .missing(Style::Deathmatch, &rotation)
            .iter()
            .map(|m| m.as_str())
            .collect();
        assert_eq!(missing, ["Village"]);
        assert!(catalog.maps(Style::Cooperative)[0].map_name().is_err());
        assert!(catalog.maps(Style::Cooperative)[1].map_name().is_ok());
    }

    #[test]
    fn survives_garbage() {
        for text in [
            "",
            "<",
            "<<<>>>",
            "<MAP name=",
            "<GAMESTYLE type=\"deathmatch\"><MAP name=\"A",
            "</",
            "<!--",
        ] {
            let _ = parse_mpmaplist(text);
        }
        let catalog = parse_mpmaplist("<GAMESTYLE type=deathmatch><MAP name=Plain>");
        assert_eq!(names(&catalog, Style::Deathmatch), ["Plain"]);
    }

    /// Parses a real `mpmaplist.txt` when `HD2SM_TEST_MPMAPLIST` points at one. Game files are not
    /// part of the repository. (The original HD2 list has no cooperative section; Sabre Squadron's has
    /// all four styles.)
    #[test]
    fn real_file_when_available() {
        let Ok(path) = std::env::var("HD2SM_TEST_MPMAPLIST") else {
            return;
        };
        let bytes = std::fs::read(&path).expect("HD2SM_TEST_MPMAPLIST is readable");
        let text = crate::text::decode_cp1252(&bytes);
        let catalog = parse_mpmaplist(&text);
        let map_tags = text.to_ascii_lowercase().matches("<map ").count();
        let counts: Vec<_> = Style::ALL
            .iter()
            .map(|&style| (style, catalog.maps(style).len()))
            .collect();
        println!("{path}: {counts:?}");
        assert!(catalog.total_maps() > 0, "no maps in {path}");
        assert!(
            catalog.unknown_styles().is_empty(),
            "{:?}",
            catalog.unknown_styles()
        );
        assert_eq!(
            catalog.total_maps(),
            map_tags,
            "every <MAP> lands in a style"
        );
    }
}
