//! The names a Windows library exports, read from its bytes (portable; nothing is loaded or run).
//!
//! Used to tell whether a base install's `rw_data.dll` mounts mod archives from a `Mods` folder: such a
//! build exports `dtaModsMounted` ([`DTA_MODS_EXPORT`]). The 32-bit DLL exports decorated `__stdcall`
//! names (`_dtaModsMounted@0`), so names are compared without the leading `_` and the `@N` suffix
//! ([`undecorated`]).

/// The export of an `rw_data.dll` that mounts `.dta` archives from the `Mods` folder.
pub const DTA_MODS_EXPORT: &str = "dtaModsMounted";

/// The game's data library, in the game folder.
pub const RW_DATA_DLL: &str = "rw_data.dll";

/// Most export names read from one library: a guard against a damaged file.
const MAX_NAMES: u32 = 65_536;
/// Longest export name read.
const MAX_NAME: usize = 1024;

fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    let raw = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([raw[0], raw[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    let raw = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

/// One section: where its bytes are in memory (RVA) and in the file.
struct Section {
    rva: u32,
    size: u32,
    file_offset: u32,
}

/// The file offset of an address in memory (RVA), when a section holds it.
fn file_offset(sections: &[Section], rva: u32) -> Option<usize> {
    sections.iter().find_map(|s| {
        let inside = rva >= s.rva && rva - s.rva < s.size;
        inside.then(|| (s.file_offset as usize).checked_add((rva - s.rva) as usize))?
    })
}

/// The names a PE file (a Windows exe or DLL, 32- or 64-bit) exports, in the file's order. A library
/// that exports nothing gives an empty list; a file that is not a PE file, or is cut short, an error.
pub fn export_names(bytes: &[u8]) -> Result<Vec<String>, String> {
    let bad = |what: &str| format!("not a Windows library ({what})");
    if !bytes.starts_with(b"MZ") {
        return Err(bad("no MZ header"));
    }
    let pe = u32_at(bytes, 0x3C).ok_or_else(|| bad("cut short"))? as usize;
    if bytes.get(pe..pe.checked_add(4).ok_or_else(|| bad("cut short"))?) != Some(b"PE\0\0") {
        return Err(bad("no PE header"));
    }
    let coff = pe + 4;
    let sections_count = u16_at(bytes, coff + 2).ok_or_else(|| bad("cut short"))?;
    let optional_size = u16_at(bytes, coff + 16).ok_or_else(|| bad("cut short"))? as usize;
    let optional = coff + 20;
    // The export table's directory entry and the count of directory entries, by format.
    let (count_at, exports_at) = match u16_at(bytes, optional).ok_or_else(|| bad("cut short"))? {
        0x10B => (92, 96),
        0x20B => (108, 112),
        other => return Err(bad(&format!("optional header {other:#x}"))),
    };
    let directories = u32_at(bytes, optional + count_at).ok_or_else(|| bad("cut short"))?;
    if directories == 0 || optional_size < exports_at + 8 {
        return Ok(Vec::new());
    }
    let exports_rva = u32_at(bytes, optional + exports_at).ok_or_else(|| bad("cut short"))?;
    if exports_rva == 0 {
        return Ok(Vec::new());
    }
    let table = optional + optional_size;
    let sections: Vec<Section> = (0..usize::from(sections_count))
        .map(|i| {
            let at = table + i * 40;
            let virtual_size = u32_at(bytes, at + 8)?;
            let raw_size = u32_at(bytes, at + 16)?;
            Some(Section {
                rva: u32_at(bytes, at + 12)?,
                size: virtual_size.max(raw_size),
                file_offset: u32_at(bytes, at + 20)?,
            })
        })
        .collect::<Option<_>>()
        .ok_or_else(|| bad("section table cut short"))?;
    let directory = file_offset(&sections, exports_rva)
        .ok_or_else(|| bad("export table outside every section"))?;
    let count = u32_at(bytes, directory + 24).ok_or_else(|| bad("cut short"))?;
    if count > MAX_NAMES {
        return Err(bad("too many export names"));
    }
    let names_rva = u32_at(bytes, directory + 32).ok_or_else(|| bad("cut short"))?;
    let mut names = Vec::with_capacity(count as usize);
    if count == 0 {
        return Ok(names);
    }
    let names_at =
        file_offset(&sections, names_rva).ok_or_else(|| bad("name table outside every section"))?;
    for index in 0..count as usize {
        let name_rva =
            u32_at(bytes, names_at + index * 4).ok_or_else(|| bad("name table cut short"))?;
        let start =
            file_offset(&sections, name_rva).ok_or_else(|| bad("a name outside every section"))?;
        let rest = bytes.get(start..).ok_or_else(|| bad("a name cut short"))?;
        let end = rest
            .iter()
            .take(MAX_NAME)
            .position(|&b| b == 0)
            .ok_or_else(|| bad("a name without an end"))?;
        names.push(String::from_utf8_lossy(&rest[..end]).into_owned());
    }
    Ok(names)
}

/// An export name without `__stdcall` decoration: `_dtaOpen@8` → `dtaOpen`. Other names are kept.
pub fn undecorated(name: &str) -> &str {
    let Some(stripped) = name.strip_prefix('_') else {
        return name;
    };
    match stripped.rsplit_once('@') {
        Some((base, digits))
            if !base.is_empty()
                && !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit()) =>
        {
            base
        }
        _ => name,
    }
}

/// Whether a library exports a function of this (undecorated) name.
pub fn exports(bytes: &[u8], function: &str) -> Result<bool, String> {
    Ok(export_names(bytes)?
        .iter()
        .any(|name| undecorated(name) == function))
}

/// Building test libraries, for this crate's and other crates' tests.
#[doc(hidden)]
pub mod testing {
    /// A minimal 32-bit PE file with one section holding an export table of these names.
    pub fn library(names: &[&str]) -> Vec<u8> {
        let mut file = vec![0u8; 0x400];
        file[0..2].copy_from_slice(b"MZ");
        file[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        file[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        file[coff..coff + 2].copy_from_slice(&0x14Cu16.to_le_bytes());
        file[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        file[coff + 16..coff + 18].copy_from_slice(&0xE0u16.to_le_bytes());
        let optional = coff + 20;
        file[optional..optional + 2].copy_from_slice(&0x10Bu16.to_le_bytes());
        file[optional + 92..optional + 96].copy_from_slice(&16u32.to_le_bytes());
        // The section: RVA 0x1000, in the file at 0x200.
        let (rva, raw) = (0x1000u32, 0x200usize);
        file[optional + 96..optional + 100].copy_from_slice(&rva.to_le_bytes());
        let section = optional + 0xE0;
        file[section..section + 5].copy_from_slice(b".edat");
        file[section + 8..section + 12].copy_from_slice(&0x200u32.to_le_bytes());
        file[section + 12..section + 16].copy_from_slice(&rva.to_le_bytes());
        file[section + 16..section + 20].copy_from_slice(&0x200u32.to_le_bytes());
        file[section + 20..section + 24].copy_from_slice(&(raw as u32).to_le_bytes());
        // The export directory at the section's start, the name pointers at +0x40, the names at +0x80.
        let count = names.len() as u32;
        file[raw + 24..raw + 28].copy_from_slice(&count.to_le_bytes());
        file[raw + 32..raw + 36].copy_from_slice(&(rva + 0x40).to_le_bytes());
        let mut name_at = 0x80usize;
        for (i, name) in names.iter().enumerate() {
            let pointer = raw + 0x40 + i * 4;
            file[pointer..pointer + 4].copy_from_slice(&(rva + name_at as u32).to_le_bytes());
            file[raw + name_at..raw + name_at + name.len()].copy_from_slice(name.as_bytes());
            name_at += name.len() + 1;
        }
        file
    }
}

#[cfg(test)]
mod tests {
    use super::testing::library;
    use super::*;

    #[test]
    fn reads_export_names() {
        let dll = library(&["_dtaCreate@4", "_dtaModsMounted@0", "_dtaOpen@8"]);
        assert_eq!(
            export_names(&dll).unwrap(),
            ["_dtaCreate@4", "_dtaModsMounted@0", "_dtaOpen@8"]
        );
        assert!(exports(&dll, DTA_MODS_EXPORT).unwrap());
        assert!(exports(&dll, "dtaOpen").unwrap());
        let original = library(&["_dtaCreate@4", "_dtaOpen@8"]);
        assert!(!exports(&original, DTA_MODS_EXPORT).unwrap());
        assert!(exports(&library(&["dtaModsMounted"]), DTA_MODS_EXPORT).unwrap());
        assert_eq!(export_names(&library(&[])).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn refuses_what_is_not_a_library() {
        assert!(export_names(b"").is_err());
        assert!(export_names(b"ISD1 not a dll").is_err());
        assert!(export_names(b"MZ").is_err());
        let dll = library(&["_dtaModsMounted@0"]);
        assert!(export_names(&dll[..0x210]).is_err(), "cut short");
        let mut broken = dll.clone();
        broken[0x3C..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(export_names(&broken).is_err());
    }

    #[test]
    fn undecorates_stdcall_names() {
        assert_eq!(undecorated("_dtaModsMounted@0"), "dtaModsMounted");
        assert_eq!(undecorated("_dtaOpen@8"), "dtaOpen");
        assert_eq!(undecorated("dtaOpen"), "dtaOpen");
        assert_eq!(undecorated("_private"), "_private");
        assert_eq!(undecorated("_x@y"), "_x@y");
        assert_eq!(undecorated("_@4"), "_@4");
    }

    /// Reads a real `rw_data.dll` named by `HD2SM_RW_DATA_DLL`, and `HD2SM_RW_DATA_DLL_ORIGINAL` for
    /// one without the export: `cargo test -p hd2sm-core -- --ignored rw_data`.
    #[test]
    #[ignore = "needs real rw_data.dll files"]
    fn rw_data_real_files() {
        if let Ok(path) = std::env::var("HD2SM_RW_DATA_DLL") {
            let bytes = std::fs::read(&path).unwrap();
            assert!(exports(&bytes, DTA_MODS_EXPORT).unwrap(), "{path}");
        }
        if let Ok(path) = std::env::var("HD2SM_RW_DATA_DLL_ORIGINAL") {
            let bytes = std::fs::read(&path).unwrap();
            let names = export_names(&bytes).unwrap();
            assert!(
                names.iter().any(|n| undecorated(n) == "dtaOpen"),
                "{names:?}"
            );
            assert!(!exports(&bytes, DTA_MODS_EXPORT).unwrap(), "{path}");
        }
    }
}
