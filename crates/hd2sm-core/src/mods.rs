//! The mod library (`docs/02-plan.md` §8.3, Phase 4c): mods, their versions, and the rules a mod package
//! must pass before any of it is written to disk.
//!
//! A **mod** has a URL name (`slug`), a display name, a description, an author and a homepage. Each
//! **version** holds the files that go into a server's game folder, kept extracted and read-only under
//! `<data>\mods\<mod>\<version>\files` so instances can hard-link them (Phase 4d), and says what players
//! need ([`ClientPackage`]).
//!
//! Package entries are checked by [`check_entry_path`] (relative, no `..`, no `:` alternate streams, no
//! Windows device names, length limits) and [`is_executable`]; mods with executable content can only be
//! added at the host (`hd2sm mod add`), never uploaded through the web: a replaced DLL in a game folder is
//! code running on the host.
//!
//! A version can also be a single **`.dta` archive** instead of a zip: it becomes the version's only file,
//! `Mods\<name>.dta` ([`dta_mod_path`]). Only an `rw_data.dll` that exports `dtaModsMounted`
//! ([`crate::pe::DTA_MODS_EXPORT`]) mounts archives from the game's `Mods` folder, so instances check for
//! one before they take such a file ([`is_mod_archive`]).

use std::collections::HashMap;
use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::instance::FileEntry;

pub const MOD_SLUG_MAX: usize = 40;
pub const MOD_NAME_MAX: usize = 64;
pub const MOD_VERSION_MAX: usize = 32;
pub const MOD_DESCRIPTION_MAX: usize = 4000;
pub const MOD_AUTHOR_MAX: usize = 64;
pub const MOD_NOTES_MAX: usize = 2000;
pub const MOD_URL_MAX: usize = 300;
/// Longest path inside a package. Instances live a few folders deep and the 2004 server has no long-path
/// support (260 characters in all), so mod paths stay well below that.
pub const MOD_PATH_MAX: usize = 160;
/// Longest single file or folder name.
pub const MOD_NAME_PART_MAX: usize = 120;

/// A version's folder layout: `<data>\mods\<mod>\<version>\` holds these.
pub const MOD_FILES_DIR: &str = "files";
pub const MOD_MANIFEST_FILE: &str = "mod.json";
/// The server files as a zip, kept when players download the same files.
pub const SERVER_ZIP: &str = "server.zip";
/// A separate package for players.
pub const CLIENT_ZIP: &str = "client.zip";
pub const MOD_MANIFEST_FORMAT: u32 = 1;

/// The game folder's folder of mod archives, as a `rw_data.dll` that mounts mods reads it.
pub const DTA_MODS_DIR: &str = "Mods";

/// Whether a file starts like a `.dta` archive (`ISD0` or `ISD1`).
pub fn is_dta_archive(first_bytes: &[u8]) -> bool {
    first_bytes.starts_with(b"ISD0") || first_bytes.starts_with(b"ISD1")
}

/// Checks the file name a `.dta` mod gets in the `Mods` folder (a single name ending in `.dta`, as
/// `Mods\load_order.txt` refers to it) and returns its path in the game folder, `Mods/<name>`.
pub fn dta_mod_path(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.contains(['/', '\\']) {
        return Err("the archive's name cannot contain a folder".into());
    }
    if !name.to_ascii_lowercase().ends_with(".dta") || name.len() <= 4 {
        return Err("the archive's name must end in .dta".into());
    }
    let path = format!("{DTA_MODS_DIR}/{name}");
    check_entry_path(&path).map_err(|problem| format!("the archive's name has {problem}"))
}

/// A mod archive in the game's `Mods` folder (`Mods/<name>.dta`, any case): only an `rw_data.dll`
/// that mounts mods reads it.
pub fn is_mod_archive(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower
        .strip_prefix("mods/")
        .is_some_and(|name| !name.contains('/') && name.ends_with(".dta"))
}

/// File types refused from web uploads (plan §8.3), besides any file starting with `MZ` (every Windows
/// program and library, whatever its name). Not `.scr`: the game's mission scripts use it (18,334 of the
/// CMP mod's files); a real screensaver starts with `MZ` and is caught by that.
pub const EXECUTABLE_EXTENSIONS: &[&str] = &[
    "exe", "dll", "asi", "bat", "cmd", "com", "cpl", "ocx", "sys", "drv", "msi", "ps1", "psm1",
    "vbs", "vbe", "js", "jse", "wsf", "hta", "lnk",
];

/// How big a package may be once unpacked: the zip-bomb guard. Counted from the bytes actually written,
/// not from what the zip claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackageLimits {
    pub max_files: usize,
    pub max_bytes: u64,
}

impl Default for PackageLimits {
    fn default() -> Self {
        Self {
            max_files: 100_000,
            max_bytes: 8 * 1024 * 1024 * 1024,
        }
    }
}

/// Checks a mod's URL name: 1–40 lower-case letters, digits and dashes, not starting or ending with a dash.
pub fn check_mod_slug(slug: &str) -> Result<(), String> {
    let ok = !slug.is_empty()
        && slug.len() <= MOD_SLUG_MAX
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !is_device_name(slug);
    if ok {
        Ok(())
    } else {
        Err(format!(
            "the mod's URL name must be 1–{MOD_SLUG_MAX} lower-case letters, digits or dashes"
        ))
    }
}

/// Checks a version: 1–32 letters, digits, `.`, `-`, `_` or `+` (it is part of download links).
pub fn check_mod_version(version: &str) -> Result<(), String> {
    let ok = !version.is_empty()
        && version.len() <= MOD_VERSION_MAX
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        && !version.starts_with('.')
        // Windows drops a trailing dot: `1.0.` would be the folder of `1.0` (security review C1).
        && !version.ends_with('.')
        && !is_device_name(version);
    if ok {
        Ok(())
    } else {
        Err(format!(
            "the version must be 1–{MOD_VERSION_MAX} letters, digits, dots, dashes, underscores or plus signs"
        ))
    }
}

/// An `https://` link of reasonable length without spaces or control characters.
pub fn check_https_url(url: &str) -> Result<(), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "links must start with https://".to_owned())?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.contains('@') {
        return Err("the link has no host".into());
    }
    if url.len() > MOD_URL_MAX {
        return Err(format!("links are at most {MOD_URL_MAX} characters"));
    }
    if url
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '<' || c == '>')
    {
        return Err("the link contains spaces or characters links cannot have".into());
    }
    Ok(())
}

/// What the library shows about a mod.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModInfo {
    pub name: String,
    /// Markdown (shown sanitised on the public site).
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub homepage: Option<String>,
}

impl ModInfo {
    /// Trims the fields and checks their lengths and the homepage link.
    pub fn checked(self) -> Result<Self, String> {
        let name = self.name.trim().to_owned();
        if name.is_empty() || name.chars().count() > MOD_NAME_MAX {
            return Err(format!(
                "the mod's name must be 1–{MOD_NAME_MAX} characters"
            ));
        }
        let description = self.description.trim().to_owned();
        if description.chars().count() > MOD_DESCRIPTION_MAX {
            return Err(format!(
                "the description is at most {MOD_DESCRIPTION_MAX} characters"
            ));
        }
        let author = self.author.trim().to_owned();
        if author.chars().count() > MOD_AUTHOR_MAX {
            return Err(format!("the author is at most {MOD_AUTHOR_MAX} characters"));
        }
        let homepage = match self.homepage.map(|h| h.trim().to_owned()) {
            Some(h) if h.is_empty() => None,
            Some(h) => {
                check_https_url(&h).map_err(|e| format!("homepage: {e}"))?;
                Some(h)
            }
            None => None,
        };
        if [&name, &author]
            .iter()
            .any(|text| text.chars().any(char::is_control))
        {
            return Err("names cannot contain control characters".into());
        }
        Ok(Self {
            name,
            description,
            author,
            homepage,
        })
    }
}

/// What players need for a mod version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientPackage {
    /// Nothing: the mod only changes the server.
    None,
    /// The same files as the server: `server.zip`.
    Server { size: u64, sha256: String },
    /// A package of its own: `client.zip`.
    Zip { size: u64, sha256: String },
    /// Hosted elsewhere.
    Url { url: String },
}

impl ClientPackage {
    pub fn label(&self) -> String {
        match self {
            Self::None => "not needed by players".into(),
            Self::Server { size, .. } => format!("the server files ({})", mib(*size)),
            Self::Zip { size, .. } => format!("its own package ({})", mib(*size)),
            Self::Url { url } => format!("from {url}"),
        }
    }
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
}

/// `mod.json` in a version's folder: what was added, from where, and every server file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModManifest {
    pub format: u32,
    pub slug: String,
    pub version: String,
    pub added_at: Timestamp,
    /// Who added it: a user name, or "host" for `hd2sm mod add`.
    pub added_by: String,
    /// Files that would be refused from a web upload (only possible from the host).
    pub executable: Vec<String>,
    pub client: ClientPackage,
    pub files: Vec<FileEntry>,
}

/// Why a path in a package is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathProblem {
    Empty,
    Absolute,
    /// `:` (a drive or an alternate data stream).
    Colon,
    /// `.` or `..`.
    DotPart,
    /// Characters Windows does not allow in names, or control characters.
    BadCharacter(char),
    /// `CON`, `NUL`, `COM1` and the like, with or without an extension.
    DeviceName(String),
    /// Windows drops a trailing dot or space, so two names could become one.
    TrailingDotOrSpace,
    PartTooLong,
    TooLong,
}

impl fmt::Display for PathProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "an empty name"),
            Self::Absolute => write!(f, "an absolute path"),
            Self::Colon => write!(f, "a ':' (drive or alternate data stream)"),
            Self::DotPart => write!(f, "a '.' or '..' part"),
            Self::BadCharacter(c) if c.is_control() => write!(f, "a control character"),
            Self::BadCharacter(c) => write!(f, "the character {c:?}"),
            Self::DeviceName(name) => write!(f, "the Windows device name {name}"),
            Self::TrailingDotOrSpace => write!(f, "a name ending in a dot or a space"),
            Self::PartTooLong => write!(f, "a name longer than {MOD_NAME_PART_MAX} characters"),
            Self::TooLong => write!(f, "a path longer than {MOD_PATH_MAX} characters"),
        }
    }
}

const DEVICE_NAMES: &[&str] = &["con", "prn", "aux", "nul", "conin$", "conout$", "clock$"];

/// Whether Windows may take a file or folder name as a device (`con`, `nul.txt`, `COM1`, `lpt¹`, also
/// `COM0` / `LPT0`): the part before the first dot, trailing spaces ignored, any case.
pub fn is_device_name(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or(part)
        .trim_end()
        .to_lowercase();
    let mut chars = stem.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    let rest: Vec<char> = chars.collect();
    DEVICE_NAMES.contains(&stem.as_str())
        || ((prefix == "com" || prefix == "lpt")
            && rest.len() == 1
            && matches!(rest[0], '0'..='9' | '¹' | '²' | '³'))
}

/// Checks one path from a package and returns it with `/` separators. A trailing `/` (a folder entry)
/// is allowed and dropped.
pub fn check_entry_path(raw: &str) -> Result<String, PathProblem> {
    let path = raw.replace('\\', "/");
    let path = path.strip_suffix('/').unwrap_or(&path);
    if path.is_empty() {
        return Err(PathProblem::Empty);
    }
    if path.starts_with('/') {
        return Err(PathProblem::Absolute);
    }
    if path.contains(':') {
        return Err(PathProblem::Colon);
    }
    for part in path.split('/') {
        if part.is_empty() {
            return Err(PathProblem::Empty);
        }
        if part == "." || part == ".." {
            return Err(PathProblem::DotPart);
        }
        if let Some(c) = part
            .chars()
            .find(|c| c.is_control() || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return Err(PathProblem::BadCharacter(c));
        }
        if part.ends_with('.') || part.ends_with(' ') {
            return Err(PathProblem::TrailingDotOrSpace);
        }
        if is_device_name(part) {
            return Err(PathProblem::DeviceName(part.to_owned()));
        }
        if part.chars().count() > MOD_NAME_PART_MAX {
            return Err(PathProblem::PartTooLong);
        }
    }
    if path.chars().count() > MOD_PATH_MAX {
        return Err(PathProblem::TooLong);
    }
    Ok(path.to_owned())
}

/// A file that runs code: by its extension, or by starting with `MZ` (any Windows program or library).
pub fn is_executable(path: &str, first_bytes: &[u8]) -> bool {
    let extension = path
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase());
    extension.is_some_and(|ext| EXECUTABLE_EXTENSIONS.contains(&ext.as_str()))
        || first_bytes.starts_with(b"MZ")
}

/// Remembers the paths seen so far and reports two that Windows would treat as one (case ignored).
#[derive(Debug, Default)]
pub struct SeenPaths {
    seen: HashMap<String, String>,
}

impl SeenPaths {
    /// `Err` with the earlier path when this one clashes with it.
    pub fn add(&mut self, path: &str) -> Result<(), String> {
        let key = path.to_lowercase();
        if let Some(earlier) = self.seen.get(&key) {
            return Err(earlier.clone());
        }
        self.seen.insert(key, path.to_owned());
        Ok(())
    }

    /// How many paths were added. (A folder entry clashing with a file is not tracked here: writing the
    /// files finds that.)
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

/// The first part of each path, with how many files are under it ("maps" → 120), sorted: what a
/// package puts where, at a glance.
pub fn top_level(files: &[FileEntry]) -> Vec<(String, usize)> {
    let mut counts: std::collections::BTreeMap<String, (String, usize)> = Default::default();
    for file in files {
        let (first, nested) = match file.path.split_once('/') {
            Some((first, _)) => (first, true),
            None => (file.path.as_str(), false),
        };
        let shown = if nested {
            format!("{first}/")
        } else {
            first.to_owned()
        };
        counts
            .entry(shown.to_lowercase())
            .or_insert_with(|| (shown, 0))
            .1 += 1;
    }
    counts.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_paths() {
        assert_eq!(
            check_entry_path("maps\\Alps3.dta").unwrap(),
            "maps/Alps3.dta"
        );
        assert_eq!(check_entry_path("Models/").unwrap(), "Models");
        assert_eq!(check_entry_path("mpmaplist.txt").unwrap(), "mpmaplist.txt");
        assert_eq!(
            check_entry_path("a/b c/d-e_f.(1).txt").unwrap(),
            "a/b c/d-e_f.(1).txt"
        );
        for (path, problem) in [
            ("", PathProblem::Empty),
            ("a//b", PathProblem::Empty),
            ("/etc/passwd", PathProblem::Absolute),
            ("\\Windows\\x.dll", PathProblem::Absolute),
            ("C:/x.txt", PathProblem::Colon),
            ("file.txt:stream", PathProblem::Colon),
            ("../x.txt", PathProblem::DotPart),
            ("maps/../../x", PathProblem::DotPart),
            ("./x", PathProblem::DotPart),
            ("a?b", PathProblem::BadCharacter('?')),
            ("tab\there", PathProblem::BadCharacter('\t')),
            ("name.", PathProblem::TrailingDotOrSpace),
            ("maps /x", PathProblem::TrailingDotOrSpace),
            ("nul", PathProblem::DeviceName("nul".into())),
            ("maps/CON.txt", PathProblem::DeviceName("CON.txt".into())),
            ("com1.dta", PathProblem::DeviceName("com1.dta".into())),
            ("LPT9", PathProblem::DeviceName("LPT9".into())),
        ] {
            assert_eq!(check_entry_path(path), Err(problem), "{path:?}");
        }
        assert!(check_entry_path("com10.txt").is_ok());
        assert!(check_entry_path("console.txt").is_ok());
        assert_eq!(
            check_entry_path(&"x".repeat(MOD_NAME_PART_MAX + 1)),
            Err(PathProblem::PartTooLong)
        );
        assert_eq!(
            check_entry_path(&"abcdefghi/".repeat(17)),
            Err(PathProblem::TooLong)
        );
        assert_eq!(
            PathProblem::Colon.to_string(),
            "a ':' (drive or alternate data stream)"
        );
    }

    #[test]
    fn executables_and_collisions() {
        assert!(is_executable("d3d8.DLL", b""));
        assert!(is_executable("tools/run.bat", b"@echo off"));
        assert!(is_executable("maps/innocent.dta", b"MZ\x90\x00"));
        assert!(!is_executable("maps/Alps3.dta", b"\x00\x01"));
        assert!(!is_executable("readme", b"Hello"));
        assert!(!is_executable("dll/readme.txt", b"text"));
        assert!(
            !is_executable("Scripts/AFRICA1/AF1_01.scr", b"// mission"),
            "the game's own scripts"
        );
        assert!(
            is_executable("screensaver.scr", b"MZ"),
            "a real screensaver"
        );

        let mut seen = SeenPaths::default();
        seen.add("Maps/Alps3.dta").unwrap();
        seen.add("maps/Alps4.dta").unwrap();
        assert_eq!(seen.add("MAPS/alps3.DTA"), Err("Maps/Alps3.dta".into()));
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn names_versions_links_and_info() {
        assert!(check_mod_slug("cmp-2").is_ok());
        for bad in ["", "CMP", "-x", "x-", "a b", &"x".repeat(41)] {
            assert!(check_mod_slug(bad).is_err(), "{bad:?}");
        }
        for good in ["2.4.8", "v1", "beta-3", "1.0+fix_2"] {
            assert!(check_mod_version(good).is_ok(), "{good}");
        }
        for bad in ["", ".hidden", "1 0", "a/b", &"1".repeat(33)] {
            assert!(check_mod_version(bad).is_err(), "{bad:?}");
        }
        assert!(check_https_url("https://example.org/mods/cmp.zip").is_ok());
        for bad in [
            "http://example.org/x",
            "https://",
            "https://user@example.org/",
            "https://example.org/a b",
            "javascript:alert(1)",
        ] {
            assert!(check_https_url(bad).is_err(), "{bad}");
        }
        let info = ModInfo {
            name: "  Combined Mod Pack ".into(),
            description: " Maps and weapons. ".into(),
            author: "".into(),
            homepage: Some(" ".into()),
        }
        .checked()
        .unwrap();
        assert_eq!(info.name, "Combined Mod Pack");
        assert_eq!(info.description, "Maps and weapons.");
        assert_eq!(info.homepage, None);
        let bad = ModInfo {
            name: "x".into(),
            description: String::new(),
            author: String::new(),
            homepage: Some("http://example.org".into()),
        };
        assert!(bad.checked().unwrap_err().starts_with("homepage:"));
    }

    #[test]
    fn top_level_summary_and_client_labels() {
        let file = |path: &str| FileEntry {
            path: path.into(),
            size: 1,
            sha256: "00".into(),
        };
        let files = [
            file("maps/a.dta"),
            file("Maps/b.dta"),
            file("mpmaplist.txt"),
            file("models/x.4ds"),
        ];
        assert_eq!(
            top_level(&files),
            [
                ("maps/".to_owned(), 2),
                ("models/".to_owned(), 1),
                ("mpmaplist.txt".to_owned(), 1)
            ]
        );
        assert_eq!(ClientPackage::None.label(), "not needed by players");
        assert_eq!(
            ClientPackage::Zip {
                size: 3 * 1024 * 1024,
                sha256: "aa".into()
            }
            .label(),
            "its own package (3.0 MB)"
        );
        let json = serde_json::to_string(&ClientPackage::Url {
            url: "https://example.org/x.zip".into(),
        })
        .unwrap();
        assert_eq!(json, r#"{"kind":"url","url":"https://example.org/x.zip"}"#);
    }

    #[test]
    fn dta_archives() {
        assert!(is_dta_archive(b"ISD1\x00\x01"));
        assert!(is_dta_archive(b"ISD0"));
        assert!(!is_dta_archive(b"ISD"));
        assert!(!is_dta_archive(b"PK\x03\x04"));
        assert_eq!(dta_mod_path("MyMod.dta").unwrap(), "Mods/MyMod.dta");
        assert_eq!(dta_mod_path(" Big Guns.DTA ").unwrap(), "Mods/Big Guns.DTA");
        for bad in [
            "", ".dta", "mod.zip", "a/b.dta", "a\\b.dta", "nul.dta", "x?.dta",
        ] {
            assert!(dta_mod_path(bad).is_err(), "{bad:?}");
        }
        assert!(is_mod_archive("Mods/MyMod.dta"));
        assert!(is_mod_archive("mods/x.DTA"));
        assert!(!is_mod_archive("Mods/load_order.txt"));
        assert!(!is_mod_archive("Mods/deep/x.dta"));
        assert!(!is_mod_archive("maps/x.dta"));
        assert!(!is_mod_archive("Patch.dta"));
    }

    #[test]
    fn device_names_and_versions_from_the_review() {
        for name in [
            "con",
            "NUL.txt",
            "com1",
            "COM\u{b9}",
            "lpt\u{b3}.dat",
            "com0",
            "LPT0",
            "aux ",
        ] {
            assert!(is_device_name(name), "{name}");
        }
        for name in ["com", "com10", "comx", "console", "lpt", "data"] {
            assert!(!is_device_name(name), "{name}");
        }
        assert!(check_mod_version("1.0.").is_err(), "the folder of 1.0");
        assert!(check_mod_version("con").is_err());
        assert!(check_mod_version("1.0").is_ok());
        assert!(check_mod_slug("nul").is_err());
        assert!(check_mod_slug("com1").is_err());
        assert!(check_mod_slug("cmp").is_ok());
    }
}
