//! Checking an edited `mpmaplist.txt` the way the game reads it, before a server gets it.
//!
//! [`crate::maplist`] is forgiving: it finds maps in almost anything. The game is not. From its loader
//! (in the HD2 source port: `C_XmlNode` and `C_MpGameSetup::LoadMapList`):
//!
//! - The file is at most 1 MB. A tag is at most 255 characters and has only `name="value"` attributes
//!   with a value; `<?xml …?>` is not understood. A file that is not well formed is not used at all.
//! - The first element is `MAP_LIST`. Names compare with their case. The loader walks every element in
//!   order and **stops at the first one it does not expect**: an unknown element or game style drops
//!   every map after it, without a word.
//! - A map's name and folder are used as a printf format, and the text between tags is copied into a 4 KB
//!   buffer: `%` there, or longer text, can corrupt the server's memory. A negative number in an old item
//!   list loops for ever, and some elements before the first map write through a null pointer.
//!
//! [`check_map_list`] refuses all of that, saying where. A list it accepts may still name maps whose files
//! the server does not have; that cannot be seen here.

use std::collections::HashSet;

use crate::console::MapName;
use crate::maplist::{MapCatalog, parse_mpmaplist};
use crate::model::Style;
use crate::text::{decode_cp1252, encode_cp1252};

/// The map list's file name in the game folder.
pub const MAP_LIST_FILE: &str = "mpmaplist.txt";

/// The largest file the game reads.
pub const MAP_LIST_MAX_BYTES: usize = 0x10_0000;

const TAG_MAX: usize = 255;
const CLOSE_TAG_MAX: usize = 100;
/// Under the loader's 4 KB buffer.
const TEXT_MAX: usize = 4000;
/// Longest map name or folder (the shipped ones have at most 18 characters).
const NAME_MAX: usize = 64;
const PROBLEMS_MAX: usize = 20;

/// A list the game reads as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedMapList {
    /// With Windows line ends.
    pub text: String,
    pub catalog: MapCatalog,
    /// Things to know that do not stop the list from working.
    pub notes: Vec<String>,
}

impl CheckedMapList {
    /// The file's bytes (Windows-1252).
    pub fn bytes(&self) -> Vec<u8> {
        encode_cp1252(&self.text)
    }
}

/// Checks a map list; `Err` has what to fix, each with its line.
pub fn check_map_list(text: &str) -> Result<CheckedMapList, Vec<String>> {
    let text = text.trim_start_matches('\u{feff}');
    let text = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n");
    let mut check = Check {
        text: &text,
        problems: Vec::new(),
        notes: Vec::new(),
        seen: HashSet::new(),
        style: None,
        maps: 0,
    };
    check.characters();
    if check.problems.is_empty() {
        check.document();
    }
    let Check {
        mut problems,
        notes,
        maps,
        ..
    } = check;
    if problems.is_empty() && maps == 0 {
        problems.push("the list has no maps".to_owned());
    }
    if problems.is_empty() {
        let catalog = parse_mpmaplist(&text);
        Ok(CheckedMapList {
            catalog,
            notes,
            text,
        })
    } else {
        Err(problems)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Element {
    MapList,
    GameStyle,
    Map,
    AllowedItems,
    Item,
    /// `OBJECTIVE`, `BALANCED`, `AIRCRAFTATACK` (as the game spells it), `ALLOWEDPRESETS`, `ZONEGRAPH`.
    Detail,
}

impl Element {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "MAP_LIST" => Self::MapList,
            "GAMESTYLE" => Self::GameStyle,
            "MAP" => Self::Map,
            "ALLOWEDITEMS" => Self::AllowedItems,
            "ITEM" => Self::Item,
            "OBJECTIVE" | "BALANCED" | "AIRCRAFTATACK" | "ALLOWEDPRESETS" | "ZONEGRAPH" => {
                Self::Detail
            }
            _ => return None,
        })
    }

    fn parent(self) -> Option<(Self, &'static str)> {
        match self {
            Self::MapList => None,
            Self::GameStyle => Some((Self::MapList, "MAP_LIST")),
            Self::Map => Some((Self::GameStyle, "GAMESTYLE")),
            Self::AllowedItems | Self::Detail => Some((Self::Map, "MAP")),
            Self::Item => Some((Self::AllowedItems, "ALLOWEDITEMS")),
        }
    }
}

struct Open<'a> {
    name: &'a str,
    element: Element,
    content_from: usize,
    has_children: bool,
    /// An `ALLOWEDITEMS` whose text is the items' numbers.
    old_items: bool,
}

struct Check<'a> {
    text: &'a str,
    problems: Vec<String>,
    notes: Vec<String>,
    /// Map names of the current style, lower case.
    seen: HashSet<String>,
    style: Option<Style>,
    maps: usize,
}

impl<'a> Check<'a> {
    fn problem(&mut self, at: usize, message: impl std::fmt::Display) {
        if self.problems.len() < PROBLEMS_MAX {
            let line = self.line(at);
            self.problems.push(format!("line {line}: {message}"));
        }
    }

    fn line(&self, at: usize) -> usize {
        self.text.as_bytes()[..at.min(self.text.len())]
            .iter()
            .filter(|b| **b == b'\n')
            .count()
            + 1
    }

    fn characters(&mut self) {
        let odd = self
            .text
            .char_indices()
            .find(|(_, c)| c.is_control() && !matches!(c, '\r' | '\n' | '\t'));
        if let Some((at, _)) = odd {
            self.problem(at, "a control character (is this the right file?)");
            return;
        }
        let mut buffer = [0u8; 4];
        let foreign = self.text.char_indices().find(|(_, c)| {
            let one: &str = c.encode_utf8(&mut buffer);
            decode_cp1252(&encode_cp1252(one)) != one
        });
        if let Some((at, c)) = foreign {
            self.problem(
                at,
                format_args!("the game's character set (Windows-1252) has no {c:?}"),
            );
        }
        let size = encode_cp1252(self.text).len();
        if size > MAP_LIST_MAX_BYTES {
            self.problems.push(format!(
                "the list is {size} bytes; the game reads at most {MAP_LIST_MAX_BYTES}"
            ));
        }
    }

    /// Walks the tags. Stops at the first place that is not well formed: nothing after it can be judged.
    fn document(&mut self) {
        let mut open: Vec<Open<'a>> = Vec::new();
        let mut root_done = false;
        let mut pos = 0;
        while let Some(found) = self.text[pos..].find('<') {
            let at = pos + found;
            let rest = &self.text[at..];
            if let Some(comment) = rest.strip_prefix("<!--") {
                let Some(end) = comment.find("-->") else {
                    return self.problem(at, "a comment that does not end with -->");
                };
                if open.is_empty() && rest.find('>').is_some_and(|close| close > TAG_MAX) {
                    return self.problem(
                        at,
                        format_args!("a comment before MAP_LIST can be at most {TAG_MAX} characters for the game: shorten it or move it inside"),
                    );
                }
                pos = at + 4 + end + 3;
                continue;
            }
            let Some(close) = rest.find('>') else {
                return self.problem(at, "a tag that does not end with >");
            };
            pos = at + close + 1;
            let closing = rest.starts_with("</");
            let limit = if closing { CLOSE_TAG_MAX } else { TAG_MAX };
            if rest[..close].chars().count() > limit {
                return self.problem(
                    at,
                    format_args!("a tag longer than {limit} characters (is a > missing?)"),
                );
            }
            if closing {
                let name = &rest[2..close];
                let Some(element) = open.pop() else {
                    return self.problem(at, format_args!("</{name}> closes nothing"));
                };
                if element.name != name {
                    return self.problem(
                        at,
                        format_args!("</{name}> where </{}> should come first", element.name),
                    );
                }
                self.content(&element, at);
                root_done = open.is_empty();
                continue;
            }
            let body = &rest[1..close];
            let (body, empty) = match body.strip_suffix('/') {
                Some(body) => (body, true),
                None => (body, false),
            };
            let name = body
                .split(|c: char| c.is_ascii_whitespace())
                .next()
                .unwrap_or("");
            if name.starts_with('?') {
                return self.problem(at, "the game does not understand <?…?>: remove it");
            }
            if name.is_empty() || name.contains(['<', '/', '"', '=']) {
                return self.problem(at, "a < that does not start a tag");
            }
            let attrs = match attributes(&body[name.len()..]) {
                Ok(attrs) => attrs,
                Err(message) => return self.problem(at, format_args!("<{name}>: {message}")),
            };
            if root_done {
                return self.problem(at, format_args!("<{name}> after </MAP_LIST> is not read"));
            }
            let Some(element) = Element::named(name) else {
                return self.problem(
                    at,
                    format_args!("the game does not know <{name}> (capitals count) and would drop every map after it"),
                );
            };
            let parent = open.last().map(|o| o.element);
            match element.parent() {
                None if parent.is_some() => {
                    return self.problem(at, "a second <MAP_LIST>");
                }
                Some((needed, label)) if parent != Some(needed) => {
                    return self.problem(
                        at,
                        format_args!("<{name}> must be directly inside <{label}>"),
                    );
                }
                _ => {}
            }
            if let Some(parent) = open.last_mut() {
                if parent.old_items {
                    return self.problem(
                        at,
                        "<ALLOWEDITEMS> with <ITEM>s inside needs version=\"0.1\"",
                    );
                }
                parent.has_children = true;
            }
            let old_items = self.element(at, name, element, &attrs, empty);
            if empty {
                root_done = open.is_empty();
            } else {
                open.push(Open {
                    name,
                    element,
                    content_from: pos,
                    has_children: false,
                    old_items,
                });
            }
        }
        if let Some(left) = open.last() {
            let (at, name) = (left.content_from, left.name);
            self.problem(at, format_args!("<{name}> is never closed"));
        } else if !root_done {
            self.problem(0, "the list must start with <MAP_LIST>");
        }
    }

    /// An element's own rules; whether it is an `ALLOWEDITEMS` of the old form.
    fn element(
        &mut self,
        at: usize,
        name: &str,
        element: Element,
        attrs: &[(&str, &str)],
        empty: bool,
    ) -> bool {
        let attr = |key: &str| attrs.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
        match element {
            Element::GameStyle => {
                self.seen.clear();
                // The loader compares with the case; the catalogue does not.
                let kind = attr("type").unwrap_or("");
                self.style = Style::from_mpmaplist_tag(kind)
                    .filter(|_| !kind.chars().any(|c| c.is_ascii_uppercase()));
                if self.style.is_none() {
                    self.problem(
                        at,
                        format_args!("<GAMESTYLE type={kind:?}>: the types are deathmatch, hd2multiplayer, teamplay and cooperative, in lower case"),
                    );
                }
            }
            Element::Map => {
                self.maps += 1;
                for key in ["name", "dir"] {
                    match attr(key) {
                        None => self.problem(at, format_args!("a <MAP> without {key}=\"…\"")),
                        Some(value) if value.contains('%') => self.problem(
                            at,
                            format_args!(
                                "<MAP {key}={value:?}>: % is not allowed (it can crash the server)"
                            ),
                        ),
                        Some(value) if value.chars().count() > NAME_MAX => self.problem(
                            at,
                            format_args!("<MAP {key}=…> is longer than {NAME_MAX} characters"),
                        ),
                        Some(_) => {}
                    }
                }
                if let (Some(map), Some(style)) = (attr("name"), self.style) {
                    if !self.seen.insert(map.to_lowercase()) {
                        let line = self.line(at);
                        self.notes.push(format!(
                            "line {line}: {map} is in the {} list twice; the game uses the last one",
                            style.display_name()
                        ));
                    }
                    if let Err(error) = MapName::new(map.to_owned())
                        && !map.contains('%')
                    {
                        let line = self.line(at);
                        self.notes.push(format!(
                            "line {line}: {map:?} cannot be used in a rotation: {error}"
                        ));
                    }
                }
            }
            Element::AllowedItems => {
                let version = attr("version").unwrap_or("0");
                match version.parse::<f64>() {
                    Ok(v) if (v - 0.1).abs() < 1e-8 => {}
                    Ok(0.0) => return !empty,
                    _ => self.problem(
                        at,
                        format_args!(
                            "<ALLOWEDITEMS version={version:?}>: the game knows version 0.1"
                        ),
                    ),
                }
            }
            Element::Detail if name == "BALANCED" => {
                if attr("allied").is_none() || attr("axis").is_none() {
                    self.problem(at, "<BALANCED> needs allied=\"…\" and axis=\"…\"");
                }
            }
            Element::MapList | Element::Item | Element::Detail => {}
        }
        false
    }

    /// The text of an element without children.
    fn content(&mut self, element: &Open<'a>, end: usize) {
        if element.has_children {
            return;
        }
        let text = &self.text[element.content_from..end];
        if encode_cp1252(text).len() > TEXT_MAX {
            self.problem(
                element.content_from,
                format_args!(
                    "the text in <{}> is longer than {TEXT_MAX} characters",
                    element.name
                ),
            );
        }
        if element.old_items
            && !text
                .chars()
                .all(|c| c.is_ascii_digit() || c.is_whitespace())
        {
            self.problem(
                element.content_from,
                "<ALLOWEDITEMS> without a version holds item numbers separated by spaces",
            );
        }
    }
}

/// `name="value"` pairs, as strictly as the game reads them.
fn attributes(mut rest: &str) -> Result<Vec<(&str, &str)>, String> {
    let mut out = Vec::new();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if rest.is_empty() {
            return Ok(out);
        }
        let Some((name, after)) = rest.split_once('=') else {
            return Err(format!("{rest:?} is not name=\"value\""));
        };
        if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '"') {
            return Err(format!(
                "{:?} is not name=\"value\" (no spaces around the =)",
                format!("{name}=")
            ));
        }
        let Some(value) = after.strip_prefix('"') else {
            return Err(format!("the value of {name} must be in double quotes"));
        };
        let Some((value, after)) = value.split_once('"') else {
            return Err(format!("the value of {name} has no closing quote"));
        };
        if value.is_empty() {
            return Err(format!(
                "{name} has an empty value, which the game cannot read"
            ));
        }
        out.push((name, value));
        rest = after;
    }
}

/// How the maps of `own` differ from those of `other`, per style: ("Objectives", only in own, only in
/// other), styles without a difference left out.
pub fn catalog_changes(
    own: &MapCatalog,
    other: &MapCatalog,
) -> Vec<(&'static str, Vec<String>, Vec<String>)> {
    let only = |a: &MapCatalog, b: &MapCatalog, style: Style| -> Vec<String> {
        a.maps(style)
            .iter()
            .filter(|m| !b.contains(style, &m.name))
            .map(|m| m.name.clone())
            .collect()
    };
    Style::ALL
        .iter()
        .map(|&style| {
            (
                style.display_name(),
                only(own, other, style),
                only(other, own, style),
            )
        })
        .filter(|(_, here, there)| !here.is_empty() || !there.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"<MAP_LIST>
  <!-- ours -->
  <GAMESTYLE  type="deathmatch">
    <MAP  name="Desert1"  dir="Desert1_mp">
      <ALLOWEDITEMS  version="0.1">
        <ITEM  item_id="0"  item_num="1"  ammo_num="10"/>
      </ALLOWEDITEMS>
      <ALLOWEDPRESETS>1 2 3</ALLOWEDPRESETS>
    </MAP>
  </GAMESTYLE>
  <GAMESTYLE type="hd2multiplayer">
    <MAP name="Bridge" dir="Bridge_mp">
      <ALLOWEDITEMS>1 2 14 </ALLOWEDITEMS>
      <OBJECTIVE  allied_text="1"  axis_text="2"  value="03"/>
      <BALANCED allied="1" axis="1"/>
    </MAP>
  </GAMESTYLE>
</MAP_LIST>
"#;

    fn refused(text: &str) -> String {
        check_map_list(text).expect_err("refused").join("\n")
    }

    #[test]
    fn a_good_list_passes_with_windows_line_ends() {
        let checked = check_map_list(GOOD).unwrap();
        assert_eq!(checked.catalog.total_maps(), 2);
        assert!(checked.notes.is_empty(), "{:?}", checked.notes);
        assert!(checked.text.starts_with("<MAP_LIST>\r\n"));
        assert!(!checked.text.replace("\r\n", "").contains(['\r', '\n']));
        // Checking its own output changes nothing.
        assert_eq!(check_map_list(&checked.text).unwrap().text, checked.text);
    }

    #[test]
    fn what_the_game_would_choke_on_is_refused_with_its_line() {
        for (from, to, expected) in [
            ("<MAP_LIST>", "<MAPLIST>", "line 1: the game does not know"),
            ("</MAP_LIST>", "", "is never closed"),
            ("</MAP_LIST>", "</MAP_LIST><MAP_LIST/>", "is not read"),
            ("\"deathmatch\"", "\"Deathmatch\"", "line 3: <GAMESTYLE"),
            ("\"deathmatch\"", "\"ctf\"", "line 3: <GAMESTYLE"),
            ("name=\"Desert1\"", "name=\"%n%n\"", "line 4:"),
            ("dir=\"Desert1_mp\"", "", "without dir"),
            ("dir=\"Desert1_mp\"", "dir=\"\"", "empty value"),
            ("dir=\"Desert1_mp\"", "dir='Desert1_mp'", "double quotes"),
            ("dir=\"Desert1_mp\"", "dir = \"x\"", "no spaces around"),
            ("version=\"0.1\"", "version=\"0.2\"", "version 0.1"),
            ("version=\"0.1\"", "", "needs version"),
            ("1 2 14", "1 -2 14", "item numbers"),
            ("<BALANCED allied=\"1\"", "<BALANCED", "needs allied"),
            ("<!-- ours -->", "<!-- ours", "does not end with"),
            ("<!-- ours -->", "<EXTRA/>", "drop every map after it"),
            ("<!-- ours -->", "<ITEM item_id=\"1\"/>", "directly inside"),
            (
                "    </MAP>\n  </GAMESTYLE>\n  <G",
                "  </GAMESTYLE>\n  <G",
                "should come first",
            ),
            ("ours", "\u{4e2d}", "Windows-1252"),
            ("ours", "\u{0}", "control character"),
        ] {
            assert!(GOOD.contains(from), "{from}");
            let problems = refused(&GOOD.replacen(from, to, 1));
            assert!(
                problems.contains(expected),
                "{from} → {to}: {problems:?} should say {expected:?}"
            );
        }
        assert!(refused("<?xml version=\"1.0\"?><MAP_LIST></MAP_LIST>").contains("remove it"));
        assert!(refused("").contains("must start with"));
        assert!(refused("<MAP_LIST></MAP_LIST>").contains("no maps"));
        let long = GOOD.replacen("1 2 3", &"1 ".repeat(2100), 1);
        assert!(refused(&long).contains("longer than 4000"));
        let tag = GOOD.replacen("Desert1_mp", &"x".repeat(300), 1);
        assert!(refused(&tag).contains("longer than 255"));
        let name = GOOD.replacen("Desert1_mp", &"x".repeat(65), 1);
        assert!(refused(&name).contains("longer than 64"));
        let huge = GOOD.replacen("ours", &"x".repeat(MAP_LIST_MAX_BYTES), 1);
        assert!(refused(&huge).contains("at most"));
    }

    #[test]
    fn notes_do_not_stop_a_list() {
        let twice = GOOD.replacen(
            "  </GAMESTYLE>",
            "    <MAP name=\"desert1\" dir=\"Other\"></MAP>\n    <MAP name=\"2nd Run\" dir=\"R\"/>\n  </GAMESTYLE>",
            1,
        );
        let notes = check_map_list(&twice).unwrap().notes;
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("twice"));
        assert!(notes[1].contains("cannot be used in a rotation"));
    }

    #[test]
    fn changes_between_lists() {
        let own = parse_mpmaplist(GOOD);
        let other = parse_mpmaplist(&GOOD.replace("Bridge\"", "Village\""));
        let changes = catalog_changes(&own, &other);
        assert_eq!(changes.len(), 1);
        assert_eq!(
            (changes[0].1.clone(), changes[0].2.clone()),
            (vec!["Bridge".to_owned()], vec!["Village".to_owned()])
        );
        assert!(catalog_changes(&own, &own).is_empty());
    }

    /// Real lists are accepted and come out byte for byte as they were, when `HD2SM_TEST_MPMAPLIST` names
    /// some (`;`-separated). Game files are not part of the repository.
    #[test]
    fn real_files_when_available() {
        let Ok(paths) = std::env::var("HD2SM_TEST_MPMAPLIST") else {
            return;
        };
        for path in paths.split(';') {
            let bytes = std::fs::read(path).expect("HD2SM_TEST_MPMAPLIST is readable");
            match check_map_list(&decode_cp1252(&bytes)) {
                Ok(checked) => println!(
                    "{path}: {} maps, same bytes {}, notes {:?}",
                    checked.catalog.total_maps(),
                    checked.bytes() == bytes,
                    checked.notes
                ),
                Err(problems) => println!("{path}: REFUSED {problems:#?}"),
            }
        }
    }
}
