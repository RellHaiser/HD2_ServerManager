//! The query's wire format, as ServerManager's `DSDataReader` reads it (`docs/01-reference-analysis.md`
//! §1.7). Not yet checked against captured replies from a real server (spike S8).
//!
//! Request (10 bytes): `FE FD 00`, a 4-byte request id, `FF FF FF` (server info, players and teams).
//!
//! Reply:
//!
//! ```text
//! 00 <id:4>
//! key \0 value \0 ... \0          server info, ended by an empty key
//! 00 <count:1> field \0 ... \0    player table: count, field names ended by an empty name,
//!    value \0 ... (count × fields)  then the values row by row
//! 00 <count:1> field \0 ... \0    team table, same layout
//!    value \0 ...
//! ```
//!
//! Text is Windows-1252. A reply may stop after the server info or after the player table.

use hd2sm_core::text::{decode_cp1252, encode_cp1252};
use thiserror::Error;

pub const REQUEST_LEN: usize = 10;
const REQUEST_PREFIX: [u8; 3] = [0xFE, 0xFD, 0x00];
const REQUEST_SUFFIX: [u8; 3] = [0xFF, 0xFF, 0xFF];

pub type RequestId = [u8; 4];

pub fn encode_request(id: RequestId) -> [u8; REQUEST_LEN] {
    let mut request = [0u8; REQUEST_LEN];
    request[..3].copy_from_slice(&REQUEST_PREFIX);
    request[3..7].copy_from_slice(&id);
    request[7..].copy_from_slice(&REQUEST_SUFFIX);
    request
}

/// The request id of a status request, for the fake responder.
pub fn parse_request(data: &[u8]) -> Option<RequestId> {
    if data.len() < 7 || data[..3] != REQUEST_PREFIX {
        return None;
    }
    data[3..7].try_into().ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Header,
    Info,
    Players,
    Teams,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ParseError {
    #[error("the reply does not start with a status reply header")]
    NotAReply,
    #[error("the {0:?} section is cut short")]
    Truncated(Section),
    #[error("the {0:?} section does not start with a 0 byte")]
    BadSectionStart(Section),
    #[error("the {0:?} section has rows but no field names")]
    NoFields(Section),
}

/// A table section (players or teams): field names and rows of values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    pub fields: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Table {
    /// Index of a field, ignoring case.
    pub fn column(&self, name: &str) -> Option<usize> {
        self.fields
            .iter()
            .position(|f| f.eq_ignore_ascii_case(name))
    }
}

/// A reply as sent, before interpretation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawReply {
    pub request_id: RequestId,
    pub info: Vec<(String, String)>,
    pub players: Option<Table>,
    pub teams: Option<Table>,
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn byte(&mut self) -> Option<u8> {
        let byte = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(byte)
    }

    /// A NUL-terminated string; `None` if the data ends first.
    fn string(&mut self) -> Option<&'a [u8]> {
        let rest = self.data.get(self.pos..)?;
        let end = rest.iter().position(|&b| b == 0)?;
        self.pos += end + 1;
        Some(&rest[..end])
    }

    fn at_end(&self) -> bool {
        self.pos >= self.data.len()
    }
}

pub fn parse_reply(data: &[u8]) -> Result<RawReply, ParseError> {
    let mut cursor = Cursor { data, pos: 0 };
    if cursor.byte() != Some(0) {
        return Err(ParseError::NotAReply);
    }
    let request_id: RequestId = data
        .get(1..5)
        .and_then(|id| id.try_into().ok())
        .ok_or(ParseError::Truncated(Section::Header))?;
    cursor.pos = 5;

    let mut info = Vec::new();
    loop {
        let key = cursor
            .string()
            .ok_or(ParseError::Truncated(Section::Info))?;
        if key.is_empty() {
            break;
        }
        let value = cursor
            .string()
            .ok_or(ParseError::Truncated(Section::Info))?;
        info.push((decode_cp1252(key), decode_cp1252(value)));
    }

    let players = read_table(&mut cursor, Section::Players)?;
    let teams = match players {
        Some(_) => read_table(&mut cursor, Section::Teams)?,
        None => None,
    };
    Ok(RawReply {
        request_id,
        info,
        players,
        teams,
    })
}

fn read_table(cursor: &mut Cursor<'_>, section: Section) -> Result<Option<Table>, ParseError> {
    if cursor.at_end() {
        return Ok(None);
    }
    if cursor.byte() != Some(0) {
        return Err(ParseError::BadSectionStart(section));
    }
    let count = cursor.byte().ok_or(ParseError::Truncated(section))?;
    let mut table = Table::default();
    loop {
        let field = cursor.string().ok_or(ParseError::Truncated(section))?;
        if field.is_empty() {
            break;
        }
        table.fields.push(decode_cp1252(field));
    }
    if count > 0 && table.fields.is_empty() {
        return Err(ParseError::NoFields(section));
    }
    for _ in 0..count {
        let row = table
            .fields
            .iter()
            .map(|_| cursor.string().map(decode_cp1252))
            .collect::<Option<Vec<_>>>()
            .ok_or(ParseError::Truncated(section))?;
        table.rows.push(row);
    }
    Ok(Some(table))
}

/// Builds a reply in the same format (for the fake responder and tests). NUL characters are dropped
/// from text and tables are capped at 255 rows.
pub fn encode_reply(reply: &RawReply) -> Vec<u8> {
    let mut out = vec![0];
    out.extend_from_slice(&reply.request_id);
    for (key, value) in &reply.info {
        push_string(&mut out, key);
        push_string(&mut out, value);
    }
    out.push(0);
    for table in [&reply.players, &reply.teams] {
        let Some(table) = table else { break };
        out.push(0);
        let rows = &table.rows[..table.rows.len().min(255)];
        out.push(u8::try_from(rows.len()).unwrap_or(u8::MAX));
        for field in &table.fields {
            push_string(&mut out, field);
        }
        out.push(0);
        for row in rows {
            for index in 0..table.fields.len() {
                push_string(&mut out, row.get(index).map_or("", String::as_str));
            }
        }
    }
    out
}

fn push_string(out: &mut Vec<u8>, text: &str) {
    out.extend(encode_cp1252(text).into_iter().filter(|&b| b != 0));
    out.push(0);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A reply laid out by hand from the documented format (not produced by `encode_reply`).
    pub(crate) fn fixture() -> Vec<u8> {
        let mut data = vec![0x00, b'h', b'd', b'2', b's'];
        let strings = |data: &mut Vec<u8>, items: &[&[u8]]| {
            for item in items {
                data.extend_from_slice(item);
                data.push(0);
            }
        };
        strings(
            &mut data,
            &[
                b"hostname",
                b"Coop #1",
                b"gamever",
                b"1.1",
                b"mapname",
                b"Libya1",
                b"numplayers",
                b"2",
                b"maxplayers",
                b"6",
                b"gamemode",
                b"0",
                b"gametype",
                b"cooperative",
                b"isdedicated",
                b"1",
                b"password",
                b"0",
                b"voicechat",
                b"0",
                b"expansion",
                b"1",
            ],
        );
        data.push(0); // end of server info
        data.extend_from_slice(&[0x00, 2]);
        strings(
            &mut data,
            &[b"player_", b"score_", b"deaths_", b"ping_", b"team_", b""],
        );
        strings(&mut data, &[b"Alpha", b"5", b"1", b"45", b"0"]);
        strings(&mut data, &[b"\x8Avejk", b"0", b"3", b"120", b"1"]);
        data.extend_from_slice(&[0x00, 2]);
        strings(&mut data, &[b"team_t", b"score_t", b""]);
        strings(&mut data, &[b"Axis", b"5", b"Allied", b"2"]);
        data
    }

    #[test]
    fn request_bytes() {
        let request = encode_request(*b"CORY");
        assert_eq!(
            request,
            [0xFE, 0xFD, 0x00, b'C', b'O', b'R', b'Y', 0xFF, 0xFF, 0xFF]
        );
        assert_eq!(parse_request(&request), Some(*b"CORY"));
        assert_eq!(parse_request(&request[..6]), None);
        assert_eq!(parse_request(b"\\status\\"), None);
    }

    #[test]
    fn parses_the_fixture() {
        let reply = parse_reply(&fixture()).unwrap();
        assert_eq!(reply.request_id, *b"hd2s");
        assert_eq!(reply.info.len(), 11);
        assert_eq!(reply.info[0], ("hostname".into(), "Coop #1".into()));
        let players = reply.players.as_ref().unwrap();
        assert_eq!(
            players.fields,
            ["player_", "score_", "deaths_", "ping_", "team_"]
        );
        assert_eq!(players.rows[1], ["\u{160}vejk", "0", "3", "120", "1"]);
        assert_eq!(players.column("PING_"), Some(3));
        let teams = reply.teams.as_ref().unwrap();
        assert_eq!(teams.rows, [vec!["Axis", "5"], vec!["Allied", "2"]]);
    }

    #[test]
    fn info_only_and_empty_tables() {
        let mut info_only = vec![0, 1, 2, 3, 4];
        info_only.extend_from_slice(b"hostname\0x\0\0");
        let reply = parse_reply(&info_only).unwrap();
        assert_eq!(reply.players, None);
        assert_eq!(reply.teams, None);

        let mut empty = info_only.clone();
        empty.extend_from_slice(b"\0\0player_\0score_\0\0");
        let reply = parse_reply(&empty).unwrap();
        let players = reply.players.unwrap();
        assert_eq!(players.fields.len(), 2);
        assert!(players.rows.is_empty());
        assert_eq!(reply.teams, None);
    }

    #[test]
    fn rejects_broken_replies() {
        assert_eq!(parse_reply(&[]), Err(ParseError::NotAReply));
        assert_eq!(parse_reply(b"\xFE\xFD"), Err(ParseError::NotAReply));
        assert_eq!(
            parse_reply(&[0, 1, 2]),
            Err(ParseError::Truncated(Section::Header))
        );
        assert_eq!(
            parse_reply(b"\0abcdhostname\0x"),
            Err(ParseError::Truncated(Section::Info))
        );
        assert_eq!(
            parse_reply(b"\0abcdhostname\0x\0\0\x07"),
            Err(ParseError::BadSectionStart(Section::Players))
        );
        assert_eq!(
            parse_reply(b"\0abcd\0\0\x01\0"),
            Err(ParseError::NoFields(Section::Players))
        );
        assert_eq!(
            parse_reply(b"\0abcd\0\0\x02player_\0\0Alpha\0"),
            Err(ParseError::Truncated(Section::Players))
        );
    }

    #[test]
    fn every_truncation_is_handled() {
        let data = fixture();
        for len in 0..data.len() {
            let _ = parse_reply(&data[..len]);
        }
    }

    #[test]
    fn mutated_replies_never_panic() {
        // Small xorshift so the test is deterministic without a dependency.
        let mut state: u32 = 0x2545_F491;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let original = fixture();
        for _ in 0..20_000 {
            let mut data = original.clone();
            for _ in 0..(next() % 6 + 1) {
                let at = next() as usize % data.len();
                match next() % 3 {
                    0 => data[at] = next() as u8,
                    1 => {
                        data.remove(at);
                    }
                    _ => data.insert(at, next() as u8),
                }
            }
            let _ = parse_reply(&data);
        }
    }

    #[test]
    fn encoding_round_trips() {
        let reply = parse_reply(&fixture()).unwrap();
        let encoded = encode_reply(&reply);
        assert_eq!(encoded, fixture());
        assert_eq!(parse_reply(&encoded).unwrap(), reply);
    }
}
