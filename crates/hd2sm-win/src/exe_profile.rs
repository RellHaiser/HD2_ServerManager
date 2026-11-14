//! Which dedicated server builds hd2sm recognises, and where their player table is
//! (`docs/02-plan.md` §5.4, findings in `docs/03-spike-s4-player-table.md`).
//!
//! A build is identified by the SHA-256 of its exe. Only a recognised build gets its memory read, so an
//! unknown or patched exe never has guessed addresses applied to it. The built-in list holds the builds
//! examined in spike S4; a host can add profiles from a TOML file:
//!
//! ```toml
//! [[profile]]
//! name = "HD2DS_SabreSquadron (example)"
//! kind = "sabre_squadron"
//! sha256 = "<64 hex digits>"
//! writes = []                    # files the server writes (instances copy them instead of linking)
//!
//! [profile.players]
//! pointer_rva = 0x5D6A50         # where the pointer to the first record lives, relative to the exe's base
//! end_pointer_rva = 0x5D6A54     # where the pointer past the last record lives (omit for a fixed array)
//! pointer_size = 4
//! slots = 32                     # most records there can be
//! stride = 196
//! id_offset = 0                  # a record counts while this 32-bit value is non-zero (omit to skip)
//! in_game_offset = 0x3C          # non-zero once the player is in the game, 0 while loading (omit: unknown)
//! ip_offset = 4
//! name_offset = 8
//! name_len = 52
//! ```

#![forbid(unsafe_code)]

use std::fs::File;
use std::io::{self, Read};
use std::net::Ipv4Addr;
use std::path::Path;

use hd2sm_core::host::SlotPlayer;
use hd2sm_core::model::ExeKind;
use hd2sm_core::text::decode_cp1252;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub type Sha256Hash = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProfileError {
    #[error("cannot read {path}: {message}")]
    Io { path: String, message: String },
    #[error("invalid exe profile file: {0}")]
    Toml(String),
    #[error("profile {name:?}: {reason}")]
    BadLayout { name: String, reason: String },
    #[error("two profiles have the SHA-256 {0}")]
    DuplicateHash(String),
}

/// Where the player table is. A pointer variable inside the exe image points to records of `stride` bytes;
/// each record holds the IPv4 address at `ip_offset` and the NUL-terminated name at `name_offset`.
///
/// The real server keeps the records in a growable array (a C++ `std::vector`): a second pointer marks its
/// end, only that many records exist, and a record is in use while its player id is non-zero. Its own
/// `listplayers` and `kickplayer <n>` number players by their position in that array, which is the slot
/// hd2sm reports. A layout without `end_pointer_rva` describes a fixed array of `slots` records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayerLayout {
    /// Address of the pointer to the first record, relative to the exe's load address, so the layout
    /// holds wherever Windows loads the exe.
    pub pointer_rva: u64,
    /// Address of the pointer just past the last record, relative to the exe's load address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_pointer_rva: Option<u64>,
    /// 4 for the 32-bit dedicated server, 8 for a 64-bit test double.
    pub pointer_size: u8,
    /// The most records there can be (the whole table without `end_pointer_rva`).
    pub slots: u8,
    pub stride: u32,
    /// A record is in use only while the 32-bit value here is non-zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_offset: Option<u32>,
    /// The player is in the game (not loading) while the 32-bit value here is non-zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_game_offset: Option<u32>,
    pub ip_offset: u32,
    pub name_offset: u32,
    pub name_len: u32,
}

impl PlayerLayout {
    /// The player table of the 2004-10-18 `HD2DS_SabreSquadron.exe` and `HD2DS.exe` builds (spike S4,
    /// `docs/03-spike-s4-player-table.md`): the global player manager at `0x009D6870` keeps a
    /// `std::vector` of 196-byte records at `+0x1DC`, so the first-record pointer is at `0x009D6A50`
    /// (what both reference managers read as `0x009D6A4C + 4`) and the end pointer follows it. The
    /// server accepts at most 32 records. Each holds the DirectPlay player id at +0 (0 when free), the
    /// IPv4 address in address order at +4, and the name in a 52-byte field at +8. The dword at +0x3C is
    /// 0 while the player loads and non-zero once they are in the game (live check,
    /// `docs/04-live-check.md`).
    pub const DEDICATED_SERVER: Self = Self {
        pointer_rva: 0x009D_6A50 - 0x0040_0000,
        end_pointer_rva: Some(0x009D_6A54 - 0x0040_0000),
        pointer_size: 4,
        slots: 32,
        stride: 196,
        id_offset: Some(0),
        in_game_offset: Some(0x3C),
        ip_offset: 4,
        name_offset: 8,
        name_len: 52,
    };

    /// Bytes in a full table (`slots` records).
    pub fn table_len(&self) -> usize {
        usize::from(self.slots) * self.stride as usize
    }

    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.pointer_size, 4 | 8) {
            return Err("pointer_size must be 4 or 8".into());
        }
        if self.slots == 0 || self.slots > 64 {
            return Err("slots must be 1–64".into());
        }
        if self.stride == 0 {
            return Err("stride must be at least 1".into());
        }
        if self.name_len == 0 {
            return Err("name_len must be at least 1".into());
        }
        if self.end_pointer_rva == Some(self.pointer_rva) {
            return Err("end_pointer_rva must differ from pointer_rva".into());
        }
        let stride = u64::from(self.stride);
        let name_end = u64::from(self.name_offset) + u64::from(self.name_len);
        let ip_end = u64::from(self.ip_offset) + 4;
        let id_end = self.id_offset.map_or(0, |o| u64::from(o) + 4);
        let in_game_end = self.in_game_offset.map_or(0, |o| u64::from(o) + 4);
        if [name_end, ip_end, id_end, in_game_end]
            .iter()
            .any(|&end| end > stride)
        {
            return Err("the fields must fit inside one record (stride)".into());
        }
        Ok(())
    }

    /// How many records an array from `begin` to `end` holds, if that is a believable size for this
    /// layout: not negative, whole records, at most `slots`.
    pub fn record_count(&self, begin: u64, end: u64) -> Option<usize> {
        let bytes = end.checked_sub(begin)?;
        let stride = u64::from(self.stride);
        let count = bytes / stride;
        (bytes % stride == 0 && count <= u64::from(self.slots)).then_some(count as usize)
    }

    /// Players in a copy of the table (all of it, or the records that exist). A record is free when its
    /// id is 0 (if the layout has one) or its name is empty; `0.0.0.0` is an unknown address.
    pub fn parse_slots(&self, table: &[u8]) -> Vec<SlotPlayer> {
        let stride = self.stride as usize;
        let mut players = Vec::new();
        for slot in 0..self.slots {
            let base = usize::from(slot) * stride;
            let Some(record) = table.get(base..base + stride) else {
                break;
            };
            let dword = |offset: u32| {
                let at = offset as usize;
                u32::from_le_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]])
            };
            if self.id_offset.is_some_and(|offset| dword(offset) == 0) {
                continue;
            }
            let name_start = self.name_offset as usize;
            let name_bytes = &record[name_start..name_start + self.name_len as usize];
            let name_end = name_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(name_bytes.len());
            let name = decode_cp1252(&name_bytes[..name_end]).trim().to_owned();
            if name.is_empty() {
                continue;
            }
            let ip_start = self.ip_offset as usize;
            let ip = Ipv4Addr::new(
                record[ip_start],
                record[ip_start + 1],
                record[ip_start + 2],
                record[ip_start + 3],
            );
            players.push(SlotPlayer {
                slot,
                name,
                ip: (!ip.is_unspecified()).then_some(ip),
                in_game: self.in_game_offset.is_none_or(|offset| dword(offset) != 0),
            });
        }
        players
    }
}

pub use hd2sm_core::host::is_plausible;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExeProfile {
    pub name: String,
    pub kind: ExeKind,
    #[serde(with = "hex_hash")]
    pub sha256: Sha256Hash,
    /// `None`: the build is known but its player table is not.
    pub players: Option<PlayerLayout>,
    /// Files, relative to the game folder, that the server writes; instances copy them instead of linking.
    #[serde(default)]
    pub writes: Vec<String>,
    /// The code changes that lift the co-op player limit (empty: not known for this build). Only the
    /// built-in profiles have them: a profile file cannot say what hd2sm writes into a server.
    #[serde(skip)]
    pub coop_patch: Vec<CodePatch>,
    /// The code changes that make the server accept a join without a valid CD key (empty: not known for
    /// this build). Built-in only, for the same reason as `coop_patch`.
    #[serde(skip)]
    pub cdkey_patch: Vec<CodePatch>,
    /// The code changes that make the server accept a connection with no CD-key check at all, so LAN-mode
    /// clients coming through a LAN relay are let in (empty: not known for this build). Built-in only, for
    /// the same reason as `coop_patch`.
    #[serde(skip)]
    pub relay_patch: Vec<CodePatch>,
}

/// Bytes changed in a server's code before it runs: at `address` (the build has a fixed load address),
/// `original` becomes `patched`. Applied only where all of a patch's `original` bytes are found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodePatch {
    pub address: u32,
    pub original: &'static [u8],
    pub patched: &'static [u8],
}

/// Lifting the co-op limit (the same code in both 2004 builds, at different addresses). When `maxclients`
/// is set, the server cuts it to 32 and then, in a cooperative game, to 6:
/// `cmp eax, 6` / `jle` / `mov eax, 6`. Both 6s become 32 ([`hd2sm_core::host::COOP_PLAYERS_LIFTED`]): no
/// more, since the player table has 32 records. ServerManager wrote 64 here.
const fn coop_patch(cmp: u32) -> [CodePatch; 2] {
    [
        CodePatch {
            address: cmp,
            original: &[0x83, 0xF8, 0x06],
            patched: &[0x83, 0xF8, 0x20],
        },
        CodePatch {
            address: cmp + 9,
            original: &[0xB8, 0x06, 0x00, 0x00, 0x00],
            patched: &[0xB8, 0x20, 0x00, 0x00, 0x00],
        },
    ]
}

/// `HD2DS_SabreSquadron.exe` (2004-10-18, also the large-address-aware copy).
const COOP_SABRE: [CodePatch; 2] = coop_patch(0x007A_2A0A);
/// `HD2DS.exe` (2004-10-18).
const COOP_HD2: [CodePatch; 2] = coop_patch(0x007A_25E0);

/// Accepting a join without a valid CD key (the same code in both 2004 builds, at different addresses).
/// `OnKeyChecked` is the server's verdict on a key query: `test eax, eax` / `jz` then `mov [query], 4`
/// (KEY_GOOD) on the fall-through, with the jump leading to KEY_IN_USE / KEY_BAD. Turning the `jz 74 16`
/// into two `nop`s makes every verdict KEY_GOOD, so a bad key, the shared GOG/Steam key rejected as "in
/// use", or a validation timeout all pass. CD keys are no longer distributed, and only fan-run GameSpy
/// master lists make internet play work at all; without this a second player on the shared key cannot join.
const fn cdkey_patch(jz: u32) -> [CodePatch; 1] {
    [CodePatch {
        address: jz,
        original: &[0x74, 0x16],
        patched: &[0x90, 0x90],
    }]
}

/// `HD2DS_SabreSquadron.exe` (2004-10-18, also the large-address-aware copy): the `jz` in `OnKeyChecked`.
const CDKEY_SABRE: [CodePatch; 1] = cdkey_patch(0x0078_BB06);
/// `HD2DS.exe` (2004-10-18): the `jz` in `OnKeyChecked`.
const CDKEY_HD2: [CodePatch; 1] = cdkey_patch(0x0078_B6D6);

/// Accepting a connection with no CD-key check (the same code in both 2004 builds, at different addresses).
/// In the server's connect handler (`HandleServerMessage`'s INDICATE_CONNECT case) a LAN-domain server
/// accepts a join with no key (`settings.unknown174 != 1` → set `keyQuery = -1`, reply the slot), while an
/// internet-domain server runs the key-query loop and refuses a keyless join with "CD key not valid!". A
/// LAN-relay client always joins as a LAN game and so never runs a key exchange, so an internet server
/// behind a relay refuses it. The gate is `cmp [settings+0x174], 1` / `jnz accept`; turning the `jnz 0f 85`
/// into a `nop` + unconditional `jmp` (`90 e9`, same displacement) takes the keyless-accept branch always.
/// Needed only with a LAN relay (see `docs/09-lan-relay.md`); pairs with [`cdkey_patch`], which keeps the
/// internet-mode key exchange answering "good" so ordinary internet clients still join.
const fn relay_patch(jnz: u32) -> [CodePatch; 1] {
    [CodePatch {
        address: jnz,
        original: &[0x0F, 0x85],
        patched: &[0x90, 0xE9],
    }]
}

/// `HD2DS_SabreSquadron.exe` (2004-10-18, also the large-address-aware copy): the `jnz` in INDICATE_CONNECT.
const RELAY_SABRE: [CodePatch; 1] = relay_patch(0x0077_E7C6);
/// `HD2DS.exe` (2004-10-18): the `jnz` in INDICATE_CONNECT.
const RELAY_HD2: [CodePatch; 1] = relay_patch(0x0077_E396);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExeProfiles {
    #[serde(default, rename = "profile")]
    pub profiles: Vec<ExeProfile>,
}

/// A built-in build: name, exe, SHA-256, co-op patch, CD-key patch, relay patch.
type Builtin = (
    &'static str,
    ExeKind,
    &'static str,
    &'static [CodePatch],
    &'static [CodePatch],
    &'static [CodePatch],
);

/// The builds examined in spike S4: the dedicated servers dated 2004-10-18 (PE timestamps), the same in the
/// GOG release and every mod install checked, plus a copy of the Sabre Squadron server with only the
/// large-address-aware flag set (one header byte differs, so the code and addresses are the same).
const BUILTIN: [Builtin; 3] = [
    (
        "HD2DS_SabreSquadron.exe (2004-10-18)",
        ExeKind::SabreSquadron,
        "276567d57ba5fee6a613901a3bccc995b3200dd3cc376353e814eeff98d31a6e",
        &COOP_SABRE,
        &CDKEY_SABRE,
        &RELAY_SABRE,
    ),
    (
        "HD2DS_SabreSquadron.exe (2004-10-18, large-address-aware)",
        ExeKind::SabreSquadron,
        "d73e3f640ab71f31636249f48e40666d55c564e705e928a4f27a67ef43861c0c",
        &COOP_SABRE,
        &CDKEY_SABRE,
        &RELAY_SABRE,
    ),
    (
        "HD2DS.exe (2004-10-18)",
        ExeKind::Hd2,
        "48ba25814ab429fed4418d8610b2eca5aaeb594d83a29a0ca6b99fa152f1c152",
        &COOP_HD2,
        &CDKEY_HD2,
        &RELAY_HD2,
    ),
];

impl ExeProfiles {
    /// The builds hd2sm ships knowledge of (spike S4). The files they write are not known yet (spike S2).
    pub fn builtin() -> Self {
        Self {
            profiles: BUILTIN
                .iter()
                .map(|&(name, kind, sha256, coop, cdkey, relay)| ExeProfile {
                    name: name.to_owned(),
                    kind,
                    sha256: parse_hex(sha256).expect("built-in hashes are valid"),
                    players: Some(PlayerLayout::DEDICATED_SERVER),
                    writes: Vec::new(),
                    coop_patch: coop.to_vec(),
                    cdkey_patch: cdkey.to_vec(),
                    relay_patch: relay.to_vec(),
                })
                .collect(),
        }
    }

    pub fn from_toml(text: &str) -> Result<Self, ProfileError> {
        let profiles: Self = toml::from_str(text).map_err(|e| ProfileError::Toml(e.to_string()))?;
        profiles.validate()?;
        Ok(profiles)
    }

    pub fn load(path: &Path) -> Result<Self, ProfileError> {
        let text = std::fs::read_to_string(path).map_err(|e| ProfileError::Io {
            path: path.display().to_string(),
            message: e.to_string(),
        })?;
        Self::from_toml(&text)
    }

    /// These profiles plus `other`'s; a profile in `other` replaces one with the same hash.
    pub fn merged(mut self, other: Self) -> Self {
        for profile in other.profiles {
            self.profiles.retain(|p| p.sha256 != profile.sha256);
            self.profiles.push(profile);
        }
        self
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        for (index, profile) in self.profiles.iter().enumerate() {
            if let Some(layout) = &profile.players {
                layout
                    .validate()
                    .map_err(|reason| ProfileError::BadLayout {
                        name: profile.name.clone(),
                        reason,
                    })?;
            }
            if self.profiles[..index]
                .iter()
                .any(|p| p.sha256 == profile.sha256)
            {
                return Err(ProfileError::DuplicateHash(to_hex(&profile.sha256)));
            }
        }
        Ok(())
    }

    pub fn identify(&self, sha256: &Sha256Hash) -> Option<&ExeProfile> {
        self.profiles.iter().find(|p| &p.sha256 == sha256)
    }
}

pub fn sha256_file(path: &Path) -> io::Result<Sha256Hash> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&hasher.finalize());
    Ok(hash)
}

pub fn to_hex(hash: &Sha256Hash) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn parse_hex(text: &str) -> Option<Sha256Hash> {
    let text = text.trim();
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut hash = [0u8; 32];
    for (byte, pair) in hash.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(hash)
}

mod hex_hash {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    use super::{Sha256Hash, parse_hex, to_hex};

    pub fn serialize<S: Serializer>(hash: &Sha256Hash, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&to_hex(hash))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Sha256Hash, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_hex(&text).ok_or_else(|| D::Error::custom("sha256 must be 64 hex digits"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: PlayerLayout = PlayerLayout::DEDICATED_SERVER;

    /// A table with records `(slot, player id, name, IP)`.
    /// A table with records `(slot, player id, name, IP)`, every player in the game (see `loading`).
    fn table(layout: &PlayerLayout, entries: &[(u8, u32, &[u8], [u8; 4])]) -> Vec<u8> {
        let mut data = vec![0u8; layout.table_len()];
        for (slot, id, name, ip) in entries {
            let base = usize::from(*slot) * layout.stride as usize;
            if let Some(id_offset) = layout.id_offset {
                let at = base + id_offset as usize;
                data[at..at + 4].copy_from_slice(&id.to_le_bytes());
            }
            if let Some(in_game) = layout.in_game_offset {
                let at = base + in_game as usize;
                data[at..at + 4].copy_from_slice(&0x02B6_9F40u32.to_le_bytes());
            }
            let ip_at = base + layout.ip_offset as usize;
            data[ip_at..ip_at + 4].copy_from_slice(ip);
            let name_at = base + layout.name_offset as usize;
            data[name_at..name_at + name.len()].copy_from_slice(name);
        }
        data
    }

    /// Marks the player in `slot` as still loading.
    fn loading(layout: &PlayerLayout, data: &mut [u8], slot: u8) {
        let at =
            usize::from(slot) * layout.stride as usize + layout.in_game_offset.unwrap() as usize;
        data[at..at + 4].fill(0);
    }

    #[test]
    fn dedicated_server_layout() {
        // The address both reference managers read, and the vector's end pointer right after it.
        assert_eq!(SERVER.pointer_rva + 0x0040_0000, 0x009D_6A4C + 4);
        assert_eq!(SERVER.end_pointer_rva, Some(SERVER.pointer_rva + 4));
        assert_eq!(SERVER.table_len(), 32 * 196);
        assert_eq!(SERVER.validate(), Ok(()));
    }

    #[test]
    fn record_counts() {
        let begin = 0x0100_0000;
        assert_eq!(SERVER.record_count(begin, begin), Some(0));
        assert_eq!(SERVER.record_count(begin, begin + 3 * 196), Some(3));
        assert_eq!(SERVER.record_count(begin, begin + 32 * 196), Some(32));
        assert_eq!(
            SERVER.record_count(begin, begin + 33 * 196),
            None,
            "more than the server allows"
        );
        assert_eq!(
            SERVER.record_count(begin, begin + 100),
            None,
            "not whole records"
        );
        assert_eq!(
            SERVER.record_count(begin, begin - 196),
            None,
            "end before begin"
        );
    }

    #[test]
    fn parses_occupied_slots() {
        let layout = SERVER;
        let mut data = table(
            &layout,
            &[
                (0, 0x1001, b"Alpha", [192, 0, 2, 10]),
                (2, 0, b"Gone", [192, 0, 2, 11]),
                (3, 0xFFFF_FFFF, b"", [192, 0, 2, 12]),
                (5, 0x1002, b"\x8Avejk  ", [198, 51, 100, 7]),
                (31, 0x1003, b"NoIp", [0, 0, 0, 0]),
            ],
        );
        loading(&layout, &mut data, 5);
        let players = layout.parse_slots(&data);
        assert_eq!(
            players,
            [
                SlotPlayer {
                    slot: 0,
                    name: "Alpha".into(),
                    ip: Some(Ipv4Addr::new(192, 0, 2, 10)),
                    in_game: true,
                },
                SlotPlayer {
                    slot: 5,
                    name: "\u{160}vejk".into(),
                    ip: Some(Ipv4Addr::new(198, 51, 100, 7)),
                    in_game: false,
                },
                SlotPlayer {
                    slot: 31,
                    name: "NoIp".into(),
                    ip: None,
                    in_game: true,
                },
            ]
        );
        assert!(is_plausible(&players));
        assert_eq!(
            layout.parse_slots(&data[..196 * 3]).len(),
            1,
            "short reads stop early"
        );
    }

    #[test]
    fn a_name_filling_its_field_is_kept_whole() {
        let layout = SERVER;
        let mut long = vec![b'x'; layout.name_len as usize];
        long.extend_from_slice(b"stats");
        let data = table(&layout, &[(1, 7, long.as_slice(), [192, 0, 2, 1])]);
        assert_eq!(
            layout.parse_slots(&data)[0].name,
            "x".repeat(layout.name_len as usize),
            "stops at the end of the name field"
        );
    }

    #[test]
    fn fixed_tables_without_ids() {
        let layout = PlayerLayout {
            end_pointer_rva: None,
            id_offset: None,
            in_game_offset: None,
            ..SERVER
        };
        let data = table(&layout, &[(4, 0, b"Bravo", [192, 0, 2, 4])]);
        let players = layout.parse_slots(&data);
        assert_eq!(players.len(), 1, "no id field: the name alone decides");
        assert_eq!(players[0].slot, 4);
        assert!(players[0].in_game, "no in-game field: assumed in the game");
    }

    #[test]
    fn implausible_reads() {
        let garbage = [SlotPlayer {
            slot: 0,
            name: "\u{1}\u{2}".into(),
            ip: None,
            in_game: true,
        }];
        assert!(!is_plausible(&garbage));
    }

    #[test]
    fn layout_validation() {
        let bad = |change: fn(&mut PlayerLayout)| {
            let mut layout = SERVER;
            change(&mut layout);
            layout.validate().is_err()
        };
        assert!(bad(|l| l.pointer_size = 2));
        assert!(bad(|l| l.slots = 0));
        assert!(bad(|l| l.stride = 0));
        assert!(bad(|l| l.name_len = 189));
        assert!(bad(|l| l.ip_offset = 193));
        assert!(bad(|l| l.id_offset = Some(193)));
        assert!(bad(|l| l.in_game_offset = Some(193)));
        assert!(bad(|l| l.name_len = 0));
        assert!(bad(|l| l.end_pointer_rva = Some(l.pointer_rva)));
    }

    #[test]
    fn builtin_profiles() {
        let builtin = ExeProfiles::builtin();
        assert_eq!(builtin.validate(), Ok(()));
        assert_eq!(builtin.profiles.len(), 3);
        assert!(builtin.profiles.iter().all(|p| p.players == Some(SERVER)));
        assert!(builtin.profiles.iter().all(|p| p.coop_patch.len() == 2));
        assert!(builtin.profiles.iter().all(|p| p.cdkey_patch.len() == 1));
        assert!(builtin.profiles.iter().all(|p| p.relay_patch.len() == 1));
        for patch in COOP_SABRE
            .iter()
            .chain(&COOP_HD2)
            .chain(&RELAY_SABRE)
            .chain(&RELAY_HD2)
            .chain(&CDKEY_SABRE)
            .chain(&CDKEY_HD2)
        {
            assert_eq!(patch.original.len(), patch.patched.len());
            assert_ne!(patch.original, patch.patched);
        }
        // A profile file cannot carry a patch.
        let text = "[[profile]]\nname = \"x\"\nkind = \"hd2\"\nsha256 = \"{}\"\ncoop_patch = []\n";
        assert!(ExeProfiles::from_toml(&text.replace("{}", &"ab".repeat(32))).is_err());
    }

    /// The built-in hashes against real server exes, when a game folder is given:
    /// `HD2SM_TEST_DS_DIR=H:\HD2_Unmodified cargo test -p hd2sm-win builtin_profiles_match`.
    #[test]
    fn builtin_profiles_match_real_exes() {
        let Some(dir) = std::env::var_os("HD2SM_TEST_DS_DIR") else {
            return;
        };
        let builtin = ExeProfiles::builtin();
        for (file, kind) in [
            ("HD2DS_SabreSquadron.exe", ExeKind::SabreSquadron),
            ("HD2DS.exe", ExeKind::Hd2),
        ] {
            let path = Path::new(&dir).join(file);
            let hash = sha256_file(&path).unwrap();
            let profile = builtin
                .identify(&hash)
                .unwrap_or_else(|| panic!("{file} ({}) is not a built-in build", to_hex(&hash)));
            assert_eq!(profile.kind, kind);

            // The `original` bytes of each patch really sit at its address in the shipped exe.
            let bytes = std::fs::read(&path).unwrap();
            for patch in profile
                .coop_patch
                .iter()
                .chain(&profile.cdkey_patch)
                .chain(&profile.relay_patch)
            {
                let offset = va_to_file_offset(&bytes, patch.address).unwrap_or_else(|| {
                    panic!("{file}: address {:#x} not in any section", patch.address)
                });
                assert_eq!(
                    &bytes[offset..offset + patch.original.len()],
                    patch.original,
                    "{file}: bytes at {:#x} are not the patch's `original`",
                    patch.address
                );
            }
        }
    }

    /// The file offset of a virtual address in a PE, or `None` when it is in no section.
    fn va_to_file_offset(pe: &[u8], va: u32) -> Option<usize> {
        let at = |o: usize| u32::from_le_bytes(pe[o..o + 4].try_into().unwrap());
        let at16 = |o: usize| u16::from_le_bytes(pe[o..o + 2].try_into().unwrap());
        let coff = at(0x3c) as usize;
        let base = at(coff + 24 + 28);
        let sections = at16(coff + 6) as usize;
        let opt = at16(coff + 20) as usize;
        let rva = va.checked_sub(base)?;
        for i in 0..sections {
            let s = coff + 24 + opt + 40 * i;
            let vaddr = at(s + 12);
            let vsize = at(s + 8);
            let raw = at(s + 20);
            if rva >= vaddr && rva < vaddr + vsize {
                return Some((raw + (rva - vaddr)) as usize);
            }
        }
        None
    }

    const HASH: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn profiles_from_toml() {
        let text = format!(
            r#"
            [[profile]]
            name = "test build"
            kind = "sabre_squadron"
            sha256 = "{HASH}"
            writes = ["log.txt"]

            [profile.players]
            pointer_rva = 0x5D6A50
            end_pointer_rva = 0x5D6A54
            pointer_size = 4
            slots = 32
            stride = 196
            id_offset = 0
            in_game_offset = 0x3C
            ip_offset = 4
            name_offset = 8
            name_len = 52

            [[profile]]
            name = "known, no table"
            kind = "hd2"
            sha256 = "{}"

            [[profile]]
            name = "fixed array"
            kind = "hd2"
            sha256 = "{}"

            [profile.players]
            pointer_rva = 0x1000
            pointer_size = 8
            slots = 4
            stride = 64
            ip_offset = 0
            name_offset = 4
            name_len = 32
            "#,
            "ff".repeat(32),
            "ee".repeat(32)
        );
        let profiles = ExeProfiles::from_toml(&text).unwrap();
        let hash = parse_hex(HASH).unwrap();
        let profile = profiles.identify(&hash).unwrap();
        assert_eq!(profile.players, Some(SERVER));
        assert_eq!(profile.writes, ["log.txt"]);
        assert_eq!(profiles.identify(&[0xff; 32]).unwrap().players, None);
        let fixed = profiles.identify(&[0xee; 32]).unwrap().players.unwrap();
        assert_eq!(
            (fixed.end_pointer_rva, fixed.id_offset, fixed.in_game_offset),
            (None, None, None)
        );
        assert!(profiles.identify(&[0; 32]).is_none());
        let back = ExeProfiles::from_toml(&toml::to_string(&profiles).unwrap()).unwrap();
        assert_eq!(back, profiles);
    }

    #[test]
    fn bad_profile_files() {
        let one = format!("[[profile]]\nname = \"a\"\nkind = \"hd2\"\nsha256 = \"{HASH}\"\n");
        assert!(matches!(
            ExeProfiles::from_toml(&format!("{one}{one}")),
            Err(ProfileError::DuplicateHash(_))
        ));
        assert!(matches!(
            ExeProfiles::from_toml(&one.replace(HASH, "abc")),
            Err(ProfileError::Toml(_))
        ));
        let bad_layout = format!(
            "{one}[profile.players]\npointer_rva = 1\npointer_size = 3\nslots = 1\nstride = 196\nip_offset = 4\nname_offset = 8\nname_len = 8\n"
        );
        assert!(matches!(
            ExeProfiles::from_toml(&bad_layout),
            Err(ProfileError::BadLayout { .. })
        ));
        assert!(matches!(
            ExeProfiles::from_toml(&format!("{one}colour = \"red\"\n")),
            Err(ProfileError::Toml(_))
        ));
    }

    #[test]
    fn merging_replaces_by_hash() {
        let profile = |name: &str, byte: u8| ExeProfile {
            name: name.into(),
            kind: ExeKind::SabreSquadron,
            sha256: [byte; 32],
            players: None,
            writes: Vec::new(),
            coop_patch: Vec::new(),
            cdkey_patch: Vec::new(),
            relay_patch: Vec::new(),
        };
        let base = ExeProfiles {
            profiles: vec![profile("a", 1), profile("b", 2)],
        };
        let local = ExeProfiles {
            profiles: vec![profile("b2", 2), profile("c", 3)],
        };
        let names: Vec<_> = base
            .merged(local)
            .profiles
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["a", "b2", "c"]);
    }

    #[test]
    fn hashing_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.bin");
        std::fs::write(&path, b"abc").unwrap();
        assert_eq!(
            to_hex(&sha256_file(&path).unwrap()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(parse_hex("xyz"), None);
        assert_eq!(parse_hex(&"g".repeat(64)), None);
    }
}
