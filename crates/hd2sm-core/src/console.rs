//! The dedicated server's console: its keywords, how it reads a line, and the only ways hd2sm builds one.
//!
//! How the server reads a line comes from the HD2 source port's command processor
//! (`src/net/net_console_commands.cpp`, a port of the client exe; `docs/01-reference-analysis.md` §3).
//! Spike S6 checked the points marked *(S6)* on the real dedicated server (`docs/05-spikes.md`). The
//! rules that matter here:
//!
//! - *(S6)* One line can hold several commands: the processor keeps reading keywords until the line
//!   ends (`maxping 100 maxfreq 30` sets both).
//! - A quoted value ends at the next `"`; there is no escape.
//! - *(S6)* A token that starts with a digit or `-` is a number, quoted or not (`maxping 007` sets 7).
//!   Names and passwords that start that way cannot be set: the command sees a number and only prints
//!   the current value.
//! - *(S6)* Negative numbers can be typed (`maxping -5` sets -5); the source port's "a `-` before a digit
//!   is skipped" does not hold for the server. A `-` before a letter and a `>` before a token are skipped
//!   (source port, not re-checked).
//! - *(S6)* **A typed line is cut to its first 49 characters**, silently. Everything hd2sm types must fit
//!   [`MAX_TYPED_LINE_LEN`].
//! - *(S6)* `exec` (the start script) reads whole lines: 100 and 120 characters arrived whole, but a line
//!   of about 108 or more **overflows a stack buffer and crashes the server**. Start-script lines stay
//!   within [`MAX_SCRIPT_LINE_LEN`].
//! - *(S6)* cp1252 characters arrive intact (`asay café Šárka`); hd2sm still types printable ASCII only.
//!
//! hd2sm therefore only types lines built from [`ConsoleCmd`], whose values are validated types, or admin
//! lines that pass [`vet_admin_line`]. Runtime lines assume a server that is hosting a session (server
//! role, not local); the start script runs before hosting, while everything is still local.

use std::borrow::Cow;
use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::{Domain, GamePort, Style, VoiceCodec};
use crate::rules::NumericSetting;
use crate::text::is_console_char;

/// Longest start-script line hd2sm writes. The server's `exec` crashed on a line of about 108 characters
/// (spike S6); 99 is the limit the source port shows.
pub const MAX_SCRIPT_LINE_LEN: usize = 99;
/// Longest line hd2sm types into the console: the server keeps only the first 49 characters (spike S6).
pub const MAX_TYPED_LINE_LEN: usize = 49;
/// Longest `asay` text in one line: `asay ` plus this fits [`MAX_TYPED_LINE_LEN`] (players saw 44
/// characters in the live check, the most a typed line carries).
pub const ASAY_MAX_LEN: usize = 43;

/// The processor's keyword table, in its order. The table index is the keyword's id, except the empty
/// keyword at index 14, whose id is 0 (so `""` acts as `maxclients`). The last seven are OpenHD2's own: an
/// official server does not know them.
const KEYWORDS: [&str; 73] = [
    "maxclients",
    "pointlimit",
    "roundlimit",
    "roundcount",
    "warmup",
    "respawntime",
    "allowrespawn",
    "friendlyfire",
    "autoteambalance",
    "3rdpersonview",
    "spawnprotection",
    "inversedamage",
    "fallingdmg",
    "floodprotect",
    "",
    "allowvehicles",
    "autorestart",
    "coopdifficulty",
    "cooplives",
    "allowcrosshair",
    "spawnonstart",
    "teamlives",
    "mapname",
    "removemap",
    "style",
    "deathmatch",
    "occupation",
    "objectives",
    "cooperative",
    "domain",
    "local",
    "internet",
    "sessionname",
    "help",
    "exec",
    "server",
    "dedicated",
    "join",
    "vote",
    "voteyes",
    "listplayers",
    "kickplayer",
    "nextmap",
    "restart",
    "port",
    "password",
    "quit",
    "voicechat",
    "listmaps",
    "adminpass",
    "adminlogin",
    "svcmd",
    "maxping",
    "maxfreq",
    "asay",
    "maxinactivity",
    "listobjectives",
    "vr12",
    "sc03",
    "sc06",
    "truespeech",
    "gsm",
    "adpcm",
    "pcm",
    "none",
    "dumpentity",
    "compass",
    "knifetakedowns",
    "carrybodies",
    "coopdisguise",
    "simulationfixes",
    "climbvehicles",
    "checktables",
];
const EMPTY_KEYWORD_INDEX: usize = 14;

/// A console keyword, by its id in the processor.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Keyword(u8);

impl Keyword {
    pub const MAX_CLIENTS: Self = Self(0);
    pub const POINT_LIMIT: Self = Self(1);
    pub const ROUND_LIMIT: Self = Self(2);
    pub const ROUND_COUNT: Self = Self(3);
    pub const WARMUP: Self = Self(4);
    pub const RESPAWN_TIME: Self = Self(5);
    pub const ALLOW_RESPAWN: Self = Self(6);
    pub const FRIENDLY_FIRE: Self = Self(7);
    pub const AUTO_TEAM_BALANCE: Self = Self(8);
    pub const THIRD_PERSON_VIEW: Self = Self(9);
    pub const SPAWN_PROTECTION: Self = Self(10);
    pub const INVERSE_DAMAGE: Self = Self(11);
    pub const FALLING_DAMAGE: Self = Self(12);
    pub const FLOOD_PROTECT: Self = Self(13);
    pub const ALLOW_VEHICLES: Self = Self(15);
    pub const AUTO_RESTART: Self = Self(16);
    pub const COOP_DIFFICULTY: Self = Self(17);
    pub const COOP_LIVES: Self = Self(18);
    pub const ALLOW_CROSSHAIR: Self = Self(19);
    pub const SPAWN_ON_START: Self = Self(20);
    pub const TEAM_LIVES: Self = Self(21);
    pub const MAP_NAME: Self = Self(22);
    pub const REMOVE_MAP: Self = Self(23);
    pub const STYLE: Self = Self(24);
    pub const DOMAIN: Self = Self(29);
    pub const SESSION_NAME: Self = Self(32);
    pub const HELP: Self = Self(33);
    pub const EXEC: Self = Self(34);
    pub const SERVER: Self = Self(35);
    pub const DEDICATED: Self = Self(36);
    pub const JOIN: Self = Self(37);
    pub const VOTE: Self = Self(38);
    pub const VOTE_YES: Self = Self(39);
    pub const LIST_PLAYERS: Self = Self(40);
    pub const KICK_PLAYER: Self = Self(41);
    pub const NEXT_MAP: Self = Self(42);
    pub const RESTART: Self = Self(43);
    pub const PORT: Self = Self(44);
    pub const PASSWORD: Self = Self(45);
    pub const QUIT: Self = Self(46);
    pub const VOICE_CHAT: Self = Self(47);
    pub const LIST_MAPS: Self = Self(48);
    pub const ADMIN_PASS: Self = Self(49);
    pub const ADMIN_LOGIN: Self = Self(50);
    pub const SV_CMD: Self = Self(51);
    pub const MAX_PING: Self = Self(52);
    pub const MAX_FREQ: Self = Self(53);
    pub const ASAY: Self = Self(54);
    pub const MAX_INACTIVITY: Self = Self(55);
    pub const LIST_OBJECTIVES: Self = Self(56);
    // OpenHD2's own. On a hosting server all but the compass, climbing and the tables' check only show
    // their value.
    pub const COMPASS: Self = Self(66);
    pub const KNIFE_TAKEDOWNS: Self = Self(67);
    pub const CARRY_BODIES: Self = Self(68);
    pub const COOP_DISGUISE: Self = Self(69);
    pub const SIMULATION_FIXES: Self = Self(70);
    pub const CLIMB_VEHICLES: Self = Self(71);
    pub const CHECK_TABLES: Self = Self(72);

    /// Ids up to here are session rules stored as plain numbers.
    const LAST_RULE: u8 = 21;

    pub fn id(self) -> u8 {
        self.0
    }

    pub fn name(self) -> &'static str {
        KEYWORDS[usize::from(self.0)]
    }

    /// Looks a word up the way the processor does: lower-cased, exact match.
    pub fn lookup(word: &str) -> Option<Keyword> {
        let lower = word.to_ascii_lowercase();
        KEYWORDS.iter().position(|k| *k == lower).map(|index| {
            let id = if index == EMPTY_KEYWORD_INDEX {
                0
            } else {
                index
            };
            Self(u8::try_from(id).expect("the table has 73 entries"))
        })
    }

    pub fn is_rule(self) -> bool {
        self.0 <= Self::LAST_RULE
    }

    /// Keywords an admin may type into the web console (with `server.console`). Everything that would
    /// run files, change hosting, quit, change secrets or desynchronise the profile is left out.
    pub fn allowed_in_admin_console(self) -> bool {
        match self {
            Self::FLOOD_PROTECT | Self::AUTO_RESTART | Self::SPAWN_ON_START => false,
            k if k.is_rule() => true,
            Self::MAP_NAME
            | Self::REMOVE_MAP
            | Self::HELP
            | Self::LIST_PLAYERS
            | Self::KICK_PLAYER
            | Self::NEXT_MAP
            | Self::RESTART
            | Self::LIST_MAPS
            | Self::MAX_PING
            | Self::MAX_FREQ
            | Self::ASAY
            | Self::MAX_INACTIVITY
            | Self::LIST_OBJECTIVES
            | Self::COMPASS
            | Self::KNIFE_TAKEDOWNS
            | Self::CARRY_BODIES
            | Self::COOP_DISGUISE
            | Self::SIMULATION_FIXES
            | Self::CLIMB_VEHICLES
            | Self::CHECK_TABLES => true,
            _ => false,
        }
    }
}

impl fmt::Debug for Keyword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Keyword({})", self.name())
    }
}

/// One token as the processor reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Keyword(Keyword),
    Word(String),
    Number(i32),
    End,
}

/// Reads a line token by token, like the processor's `ReadConsoleToken`.
#[derive(Debug, Clone)]
pub struct LineReader<'a> {
    line: &'a [u8],
    pos: usize,
    unterminated_quote: bool,
}

impl<'a> LineReader<'a> {
    pub fn new(line: &'a str) -> Self {
        Self {
            line: line.as_bytes(),
            pos: 0,
            unterminated_quote: false,
        }
    }

    fn peek(&self, offset: usize) -> Option<u8> {
        self.line.get(self.pos + offset).copied()
    }

    /// The next token; `keywords` says whether words are looked up in the keyword table.
    pub fn next_token(&mut self, keywords: bool) -> Token {
        loop {
            match self.peek(0) {
                Some(b' ' | b'\t' | b'>') => self.pos += 1,
                // Before a digit the `-` is a sign: the server takes `maxping -5` as -5 (spike S6).
                Some(b'-') if self.peek(1).is_some_and(|c| c.is_ascii_alphabetic()) => {
                    self.pos += 1
                }
                _ => break,
            }
        }
        let Some(first) = self.peek(0) else {
            return Token::End;
        };
        let text = if first == b'"' {
            self.pos += 1;
            let start = self.pos;
            while self.peek(0).is_some_and(|c| c != b'"') {
                self.pos += 1;
            }
            let text = &self.line[start..self.pos];
            if self.peek(0) == Some(b'"') {
                self.pos += 1;
            } else {
                // The original steps past the end of its buffer here.
                self.unterminated_quote = true;
            }
            text
        } else {
            let start = self.pos;
            while self.peek(0).is_some_and(|c| c != b' ' && c != b'\t') {
                self.pos += 1;
            }
            &self.line[start..self.pos]
        };
        let text = String::from_utf8_lossy(text).into_owned();
        if keywords && let Some(keyword) = Keyword::lookup(&text) {
            return Token::Keyword(keyword);
        }
        match text.as_bytes().first() {
            Some(c) if c.is_ascii_digit() || *c == b'-' => Token::Number(atoi(&text)),
            _ => Token::Word(text),
        }
    }

    /// `SkipSeparators`: spaces, tabs, `>` and `-` between commands.
    fn skip_separators(&mut self) {
        while matches!(self.peek(0), Some(b' ' | b'\t' | b'>' | b'-')) {
            self.pos += 1;
        }
    }

    fn rest(&mut self) -> String {
        let rest = String::from_utf8_lossy(&self.line[self.pos..]).into_owned();
        self.pos = self.line.len();
        rest
    }

    fn at_end(&self) -> bool {
        self.pos >= self.line.len()
    }
}

/// C `atoi`: optional sign, leading digits, the rest ignored.
fn atoi(text: &str) -> i32 {
    let bytes = text.as_bytes();
    let (negative, digits) = match bytes.first() {
        Some(b'-') => (true, &bytes[1..]),
        Some(b'+') => (false, &bytes[1..]),
        _ => (false, bytes),
    };
    let mut value: i64 = 0;
    for digit in digits.iter().take_while(|c| c.is_ascii_digit()) {
        value = (value * 10 + i64::from(digit - b'0')).min(i64::from(i32::MAX) + 1);
    }
    let value = if negative { -value } else { value };
    i32::try_from(value).unwrap_or(if negative { i32::MIN } else { i32::MAX })
}

/// How many tokens a command takes from the line while the server is hosting.
enum Args {
    None,
    One {
        keywords: bool,
    },
    /// The rest of the line is the argument (`asay` text, `exec` file name).
    RestOfLine {
        skip_separators: bool,
    },
    /// The command returns and the rest of the line is ignored.
    EndsLine,
    Vote,
}

fn hosting_args(keyword: Keyword) -> Args {
    match keyword {
        k if k.is_rule() => Args::One { keywords: false },
        Keyword::MAP_NAME
        | Keyword::REMOVE_MAP
        | Keyword::SESSION_NAME
        | Keyword::DEDICATED
        | Keyword::KICK_PLAYER
        | Keyword::NEXT_MAP
        | Keyword::PORT
        | Keyword::PASSWORD
        | Keyword::ADMIN_PASS
        | Keyword::ADMIN_LOGIN
        | Keyword::MAX_PING
        | Keyword::MAX_FREQ
        | Keyword::MAX_INACTIVITY
        | Keyword::COMPASS
        | Keyword::KNIFE_TAKEDOWNS
        | Keyword::CARRY_BODIES
        | Keyword::COOP_DISGUISE
        | Keyword::SIMULATION_FIXES
        | Keyword::CLIMB_VEHICLES
        | Keyword::CHECK_TABLES => Args::One { keywords: false },
        Keyword::STYLE | Keyword::DOMAIN | Keyword::VOICE_CHAT => Args::One { keywords: true },
        Keyword::EXEC => Args::RestOfLine {
            skip_separators: true,
        },
        Keyword::ASAY => Args::RestOfLine {
            skip_separators: false,
        },
        Keyword::SERVER | Keyword::JOIN => Args::EndsLine,
        Keyword::VOTE => Args::Vote,
        // help, voteyes, listplayers, restart, quit, listmaps, svcmd (which reads on), listobjectives,
        // and the keywords that are only values (style names, domains, codecs, dumpentity).
        _ => Args::None,
    }
}

/// One command as the processor would run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub keyword: Keyword,
    pub args: Vec<Token>,
    /// The rest of the line, for commands that take it.
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseError {
    #[error("{0:?} is not a console keyword")]
    UnknownKeyword(String),
    #[error("a quoted value is not closed")]
    UnterminatedQuote,
}

/// Splits a line into the commands a hosting server would run, in order. On an unknown keyword the
/// server runs the commands before it and stops; this returns an error instead.
pub fn parse_hosting_line(line: &str) -> Result<Vec<ParsedCommand>, ParseError> {
    let mut reader = LineReader::new(line);
    let mut commands = Vec::new();
    loop {
        let keyword = match reader.next_token(true) {
            Token::Keyword(keyword) => keyword,
            Token::Word(text) => return Err(ParseError::UnknownKeyword(text)),
            Token::Number(n) => return Err(ParseError::UnknownKeyword(n.to_string())),
            Token::End => return Err(ParseError::UnknownKeyword(String::new())),
        };
        let mut args = Vec::new();
        let mut text = None;
        let mut stop = false;
        let mut skip_separators = true;
        match hosting_args(keyword) {
            Args::None => {}
            Args::One { keywords } => {
                let token = reader.next_token(keywords);
                // autorestart after hosting leaves the separators in place.
                if keyword == Keyword::AUTO_RESTART && matches!(token, Token::Number(_)) {
                    skip_separators = false;
                }
                if token != Token::End {
                    args.push(token);
                }
            }
            Args::RestOfLine {
                skip_separators: skip,
            } => {
                if skip {
                    reader.skip_separators();
                }
                text = Some(reader.rest());
                stop = true;
            }
            Args::EndsLine => stop = true,
            Args::Vote => {
                let kind = reader.next_token(true);
                let takes_value = matches!(
                    kind,
                    Token::Keyword(k) if (Keyword::KICK_PLAYER.0..=Keyword::RESTART.0).contains(&k.0)
                );
                if kind != Token::End {
                    args.push(kind);
                }
                if takes_value {
                    let value = reader.next_token(false);
                    if value != Token::End {
                        args.push(value);
                    }
                }
            }
        }
        if reader.unterminated_quote {
            return Err(ParseError::UnterminatedQuote);
        }
        commands.push(ParsedCommand {
            keyword,
            args,
            text,
        });
        if stop {
            break;
        }
        if skip_separators {
            reader.skip_separators();
        }
        if reader.at_end() {
            break;
        }
    }
    Ok(commands)
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VetError {
    #[error("the line is empty")]
    Empty,
    #[error(
        "the line is longer than {MAX_TYPED_LINE_LEN} characters (the server cuts typed lines there)"
    )]
    TooLong,
    #[error("character {0:?} cannot be typed into the server console")]
    BadChar(char),
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error("only one command per line")]
    SeveralCommands,
    #[error(
        "`{0}` is a command word: as an argument the server may run it as a second command (when it is \
         not hosting it reads some commands' arguments differently)"
    )]
    KeywordArgument(String),
    #[error("`{0}` is not allowed from the admin console")]
    NotAllowed(&'static str),
    #[error(
        "`kickplayer <number>` is not allowed from the admin console: use the kick action, which checks \
         that the slot is in use (the server does not)"
    )]
    KickBySlot,
}

/// Checks a line typed by an admin: printable ASCII, at most [`MAX_TYPED_LINE_LEN`] characters (the server
/// drops the rest), exactly one command, and that command's keyword passes `allowed` (usually
/// [`Keyword::allowed_in_admin_console`]).
///
/// `kickplayer <number>` is refused: the server does not check the number against its player records. Past
/// the 32 records it reserves it reads unrelated memory and acts on whatever it finds there (spike S4 and the
/// live check). The supervisor's kick command checks the slot against the last player read.
/// `kickplayer <name>` stays allowed.
pub fn vet_admin_line(
    line: &str,
    allowed: impl Fn(Keyword) -> bool,
) -> Result<ConsoleLine, VetError> {
    if line.trim().is_empty() {
        return Err(VetError::Empty);
    }
    if let Some(c) = line.chars().find(|&c| !is_console_char(c)) {
        return Err(VetError::BadChar(c));
    }
    if line.len() > MAX_TYPED_LINE_LEN {
        return Err(VetError::TooLong);
    }
    // `mapname` hands its word to a printf-style format inside the server, and other commands may too.
    if line.contains('%') {
        return Err(VetError::BadChar('%'));
    }
    let commands = parse_hosting_line(line)?;
    let [command] = commands.as_slice() else {
        return Err(VetError::SeveralCommands);
    };
    if !allowed(command.keyword) {
        return Err(VetError::NotAllowed(command.keyword.name()));
    }
    if command.keyword == Keyword::KICK_PLAYER
        && matches!(command.args.first(), Some(Token::Number(_)))
    {
        return Err(VetError::KickBySlot);
    }
    if let Some(word) = command.args.iter().find_map(|arg| match arg {
        Token::Keyword(keyword) => Some(keyword.name().to_owned()),
        Token::Word(word) if Keyword::lookup(word).is_some() => Some(word.clone()),
        _ => None,
    }) {
        return Err(VetError::KeywordArgument(word));
    }
    Ok(ConsoleLine(line.to_owned()))
}

/// Why a value cannot be typed into the console.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValueError {
    #[error("must not be empty")]
    Empty,
    #[error("must be at most {max} characters")]
    TooLong { max: usize },
    #[error("character {0:?} cannot be typed into the server console")]
    BadChar(char),
    #[error("must not contain '\"'")]
    Quote,
    #[error("must not contain spaces")]
    Space,
    #[error("must not start or end with a space")]
    EdgeSpace,
    #[error("must not start with a digit or '-' (the server would read a number)")]
    LeadingNumber,
    #[error("must not start with '>'")]
    LeadingSeparator,
}

#[derive(Clone, Copy)]
enum Form {
    /// Typed in quotes: spaces allowed.
    Quoted,
    /// Typed bare: one token.
    Bare,
}

fn check_value(value: &str, max: usize, form: Form) -> Result<(), ValueError> {
    let Some(first) = value.chars().next() else {
        return Err(ValueError::Empty);
    };
    for c in value.chars() {
        if !is_console_char(c) {
            return Err(ValueError::BadChar(c));
        }
        if c == '"' {
            return Err(ValueError::Quote);
        }
        if c == ' ' && matches!(form, Form::Bare) {
            return Err(ValueError::Space);
        }
        // A map name becomes a printf-style format inside the server (`mapname`): `%` would read or
        // write memory there (security review D1).
        if c == '%' && matches!(form, Form::Bare) {
            return Err(ValueError::BadChar(c));
        }
    }
    if value.len() > max {
        return Err(ValueError::TooLong { max });
    }
    if value.starts_with(' ') || value.ends_with(' ') {
        return Err(ValueError::EdgeSpace);
    }
    if first.is_ascii_digit() || first == '-' {
        return Err(ValueError::LeadingNumber);
    }
    if first == '>' && matches!(form, Form::Bare) {
        return Err(ValueError::LeadingSeparator);
    }
    Ok(())
}

macro_rules! console_value {
    ($(#[$doc:meta])* $name:ident, longest_line = $line:literal, line_limit = $limit:expr, form = $form:expr) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            #[doc = concat!("Longest value that still fits `", $line, "` in one line.")]
            pub const MAX_LEN: usize = $limit - $line.len();

            pub fn new(value: impl Into<String>) -> Result<Self, ValueError> {
                let value = value.into();
                check_value(&value, Self::MAX_LEN, $form)?;
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = ValueError;
            fn try_from(value: String) -> Result<Self, ValueError> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.0
            }
        }
    };
}

console_value!(
    /// The session name shown in server lists. Only set by the start script, so it may use the script's
    /// longer lines.
    SessionName,
    longest_line = "sessionname \"\"",
    line_limit = MAX_SCRIPT_LINE_LEN,
    form = Form::Quoted
);
console_value!(
    /// A join or admin password. `Debug` never shows it. Typed at runtime when a profile changes, so it
    /// must fit a typed line (spike S6): a longer one would be cut and set wrong.
    Password,
    longest_line = "adminpass \"\"",
    line_limit = MAX_TYPED_LINE_LEN,
    form = Form::Quoted
);
console_value!(
    /// A map as named in `mpmaplist.txt`; typed bare after `mapname` / `removemap`.
    MapName,
    longest_line = "removemap ",
    line_limit = MAX_TYPED_LINE_LEN,
    form = Form::Bare
);
console_value!(
    /// A player name typed in quotes after `kickplayer` (only when the slot number is unknown). Longer
    /// names cannot be kicked by name: the server cuts typed lines at 49 characters (spike S6).
    KickName,
    longest_line = "kickplayer \"\"",
    line_limit = MAX_TYPED_LINE_LEN,
    form = Form::Quoted
);

impl fmt::Debug for SessionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SessionName").field(&self.0).finish()
    }
}

impl fmt::Debug for MapName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("MapName").field(&self.0).finish()
    }
}

impl fmt::Debug for KickName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("KickName").field(&self.0).finish()
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(***)")
    }
}

impl fmt::Display for SessionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for MapName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One line of admin chat, at most [`ASAY_MAX_LEN`] printable ASCII characters. Build with
/// [`split_asay`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AsayLine(String);

impl AsayLine {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Turns any text into `asay` lines: whitespace becomes single spaces, characters that cannot be typed
/// become `?`, and the text is wrapped at word boundaries (words longer than a line are cut). A
/// [`BREAK`](crate::placeholders::BREAK) (from `{br}`) always starts a new line.
pub fn split_asay(text: &str) -> Vec<AsayLine> {
    text.split(crate::placeholders::BREAK)
        .flat_map(wrap_asay)
        .collect()
}

fn wrap_asay(text: &str) -> Vec<AsayLine> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in clean_asay_text(text).split(' ').filter(|w| !w.is_empty()) {
        let mut word = word;
        loop {
            let needed = if current.is_empty() {
                word.len()
            } else {
                current.len() + 1 + word.len()
            };
            if needed <= ASAY_MAX_LEN {
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(word);
                break;
            }
            if !current.is_empty() {
                lines.push(AsayLine(std::mem::take(&mut current)));
                continue;
            }
            let (head, tail) = word.split_at(ASAY_MAX_LEN);
            lines.push(AsayLine(head.to_owned()));
            word = tail;
        }
    }
    if !current.is_empty() {
        lines.push(AsayLine(current));
    }
    lines
}

/// One `asay` line from any text, cleaned like [`split_asay`] and cut to [`ASAY_MAX_LEN`] characters.
/// `None` when nothing printable is left.
pub fn asay_line(text: &str) -> Option<AsayLine> {
    let mut cleaned = clean_asay_text(text);
    if cleaned.is_empty() {
        return None;
    }
    cleaned.truncate(ASAY_MAX_LEN);
    Some(AsayLine(cleaned.trim_end().to_owned()))
}

/// Printable ASCII only (`?` for anything else), whitespace runs collapsed to one space, trimmed.
fn clean_asay_text(text: &str) -> String {
    let mapped: String = text
        .chars()
        .map(|c| match c {
            c if c.is_whitespace() => ' ',
            // Whether the server prints chat through a printf-style format is not known; a player's
            // name in a welcome message must not be able to find out (security review D1).
            '%' => '?',
            c if is_console_char(c) => c,
            _ => '?',
        })
        .collect();
    mapped
        .split(' ')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A line ready to be typed into the console or written to the start script. `Debug` hides passwords.
#[derive(Clone, PartialEq, Eq)]
pub struct ConsoleLine(String);

impl ConsoleLine {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The line with any password replaced, for logs and the audit trail.
    pub fn redacted(&self) -> Cow<'_, str> {
        let first = self.0.split(' ').next().unwrap_or("").to_ascii_lowercase();
        match first.as_str() {
            "password" | "adminpass" | "adminlogin" => Cow::Owned(format!("{first} \"***\"")),
            _ => Cow::Borrowed(&self.0),
        }
    }
}

impl fmt::Debug for ConsoleLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ConsoleLine")
            .field(&self.redacted())
            .finish()
    }
}

/// Every command hd2sm sends. Values are validated types, so every rendered line is a single,
/// well-formed command: at most [`MAX_SCRIPT_LINE_LEN`] characters, and at most [`MAX_TYPED_LINE_LEN`]
/// for every command that is typed at runtime (all but the session name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleCmd {
    // Only take effect before hosting, i.e. in the start script.
    SessionName(SessionName),
    Style(Style),
    Domain(Domain),
    /// Also switches the domain to internet, so it must come before `domain local`.
    Port(GamePort),
    VoiceChat(VoiceCodec),
    Dedicated,
    /// The `server` command: start hosting.
    Host,
    // Take effect at any time. Signed: `cooplives -1` is "no limit" (the server reads negative numbers,
    // spike S6).
    Set(NumericSetting, i32),
    Password(Password),
    AdminPass(Password),
    /// Adds a map; works while hosting too (spike S6).
    AddMap(MapName),
    /// Did nothing on a hosting server (spike S6), so rotation changes need a restart.
    RemoveMap(MapName),
    Asay(AsayLine),
    /// Kick by player index (the slot number).
    KickSlot(u8),
    /// Kick by name, only when the slot is unknown.
    KickName(KickName),
    NextMap,
    /// Restart the round (not the process).
    RestartRound,
    ListPlayers,
    Quit,
}

impl ConsoleCmd {
    pub fn to_line(&self) -> ConsoleLine {
        let line = match self {
            Self::SessionName(name) => format!("sessionname \"{}\"", name.as_str()),
            Self::Style(style) => format!("style {}", style.keyword()),
            Self::Domain(domain) => format!("domain {}", domain.keyword()),
            Self::Port(port) => format!("port {}", port.get()),
            Self::VoiceChat(codec) => format!("voicechat {}", codec.keyword()),
            Self::Dedicated => "dedicated 1".to_owned(),
            Self::Host => "server".to_owned(),
            Self::Set(setting, value) => format!("{} {value}", setting.keyword().name()),
            Self::Password(password) => format!("password \"{}\"", password.as_str()),
            Self::AdminPass(password) => format!("adminpass \"{}\"", password.as_str()),
            Self::AddMap(map) => format!("mapname {}", map.as_str()),
            Self::RemoveMap(map) => format!("removemap {}", map.as_str()),
            Self::Asay(text) => format!("asay {}", text.as_str()),
            Self::KickSlot(slot) => format!("kickplayer {slot}"),
            Self::KickName(name) => format!("kickplayer \"{}\"", name.as_str()),
            Self::NextMap => "nextmap".to_owned(),
            Self::RestartRound => "restart".to_owned(),
            Self::ListPlayers => "listplayers".to_owned(),
            Self::Quit => "quit".to_owned(),
        };
        debug_assert!(
            line.len()
                <= if matches!(self, Self::SessionName(_)) {
                    MAX_SCRIPT_LINE_LEN
                } else {
                    MAX_TYPED_LINE_LEN
                },
            "{line}"
        );
        ConsoleLine(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_ids_match_the_processor() {
        assert_eq!(KEYWORDS.len(), 73);
        // Ids from the source port's E_Keyword enum.
        assert_eq!(Keyword::lookup("mapname"), Some(Keyword(0x16)));
        assert_eq!(Keyword::lookup("domain"), Some(Keyword(0x1D)));
        assert_eq!(Keyword::lookup("nextmap"), Some(Keyword(0x2A)));
        assert_eq!(Keyword::lookup("maxping"), Some(Keyword(0x34)));
        assert_eq!(Keyword::lookup("asay"), Some(Keyword(0x36)));
        assert_eq!(Keyword::lookup("listobjectives"), Some(Keyword(0x38)));
        assert_eq!(Keyword::lookup("vr12"), Some(Keyword(0x39)));
        assert_eq!(Keyword::lookup("none"), Some(Keyword(0x40)));
        assert_eq!(Keyword::lookup("compass"), Some(Keyword(0x42)));
        assert_eq!(Keyword::lookup("coopdisguise"), Some(Keyword(0x45)));
        assert_eq!(Keyword::lookup("simulationfixes"), Some(Keyword(0x46)));
        assert_eq!(Keyword::lookup("climbvehicles"), Some(Keyword(0x47)));
        assert_eq!(Keyword::lookup("checktables"), Some(Keyword(0x48)));
        assert_eq!(Keyword::lookup("KickPlayer"), Some(Keyword::KICK_PLAYER));
        assert_eq!(Keyword::lookup(""), Some(Keyword::MAX_CLIENTS));
        assert_eq!(Keyword::lookup("ban"), None);
        for style in Style::ALL {
            assert_eq!(
                Keyword::lookup(style.keyword()).map(|k| k.id()),
                Some(25 + style as u8)
            );
        }
    }

    #[test]
    fn reader_treats_leading_minus_and_digits_like_the_game() {
        // Checked on the server (spike S6): `maxping -5` sets -5.
        let mut r = LineReader::new("cooplives -1");
        assert_eq!(r.next_token(true), Token::Keyword(Keyword::COOP_LIVES));
        assert_eq!(r.next_token(false), Token::Number(-1));

        let mut r = LineReader::new("\"-abc\" \"123\" \"two words\" >x a\"b - .");
        assert_eq!(r.next_token(false), Token::Number(0));
        assert_eq!(r.next_token(false), Token::Number(123));
        assert_eq!(r.next_token(false), Token::Word("two words".into()));
        assert_eq!(r.next_token(false), Token::Word("x".into()));
        assert_eq!(r.next_token(false), Token::Word("a\"b".into()));
        assert_eq!(r.next_token(false), Token::Number(0));
        assert_eq!(r.next_token(false), Token::Word(".".into()));
        assert_eq!(r.next_token(false), Token::End);
    }

    #[test]
    fn atoi_matches_c() {
        assert_eq!(atoi("12abc"), 12);
        assert_eq!(atoi("-"), 0);
        assert_eq!(atoi("-7"), -7);
        assert_eq!(atoi("99999999999"), i32::MAX);
        assert_eq!(atoi("-99999999999"), i32::MIN);
    }

    fn keywords(line: &str) -> Vec<&'static str> {
        parse_hosting_line(line)
            .unwrap()
            .iter()
            .map(|c| c.keyword.name())
            .collect()
    }

    #[test]
    fn one_line_can_hold_several_commands() {
        assert_eq!(keywords("sessionname \"x\" quit"), ["sessionname", "quit"]);
        assert_eq!(
            keywords("maxclients 8 - warmup 5"),
            ["maxclients", "warmup"]
        );
        assert_eq!(
            keywords("listplayers listmaps"),
            ["listplayers", "listmaps"]
        );
        assert_eq!(keywords("svcmd quit"), ["svcmd", "quit"]);
        assert_eq!(keywords("vote kickplayer 3 quit"), ["vote", "quit"]);
    }

    #[test]
    fn asay_exec_server_and_join_take_the_rest_of_the_line() {
        let commands = parse_hosting_line("asay restart in 5 minutes quit").unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(
            commands[0].text.as_deref(),
            Some(" restart in 5 minutes quit")
        );
        let commands = parse_hosting_line("exec - start.txt").unwrap();
        assert_eq!(commands[0].text.as_deref(), Some("start.txt"));
        assert_eq!(keywords("server quit"), ["server"]);
        assert_eq!(keywords("join 1.2.3.4 quit"), ["join"]);
    }

    #[test]
    fn parse_errors() {
        assert_eq!(
            parse_hosting_line("ban 1.2.3.4"),
            Err(ParseError::UnknownKeyword("ban".into()))
        );
        assert_eq!(
            parse_hosting_line("kickplayer 3 oops"),
            Err(ParseError::UnknownKeyword("oops".into()))
        );
        assert_eq!(
            parse_hosting_line("kickplayer \"open"),
            Err(ParseError::UnterminatedQuote)
        );
    }

    #[test]
    fn admin_lines_are_vetted() {
        let allowed = Keyword::allowed_in_admin_console;
        assert!(vet_admin_line("kickplayer Griefer", allowed).is_ok());
        assert!(vet_admin_line("kickplayer \"Bravo Two\"", allowed).is_ok());
        assert_eq!(
            vet_admin_line("kickplayer 3", allowed),
            Err(VetError::KickBySlot),
            "slots go through the checked kick action"
        );
        assert!(vet_admin_line("asay hello \"all\"", allowed).is_ok());
        assert!(vet_admin_line("maxclients 16", allowed).is_ok());
        assert!(vet_admin_line("nextmap Alps3", allowed).is_ok());
        assert!(vet_admin_line("compass 1", allowed).is_ok());
        assert!(vet_admin_line("knifetakedowns", allowed).is_ok());
        assert!(vet_admin_line("simulationfixes", allowed).is_ok());
        assert!(vet_admin_line("climbvehicles 0", allowed).is_ok());
        assert!(vet_admin_line("checktables 0", allowed).is_ok());
        assert_eq!(vet_admin_line("  ", allowed), Err(VetError::Empty));
        assert_eq!(
            vet_admin_line("kickplayer 1 quit", allowed),
            Err(VetError::SeveralCommands)
        );
        for line in [
            "quit",
            "exec x.txt",
            "password \"x\"",
            "svcmd quit",
            "server",
            "port 1",
        ] {
            assert!(
                matches!(
                    vet_admin_line(line, allowed),
                    Err(VetError::NotAllowed(_)) | Err(VetError::SeveralCommands)
                ),
                "{line}"
            );
        }
        assert_eq!(
            vet_admin_line("asay h\u{e9}", allowed),
            Err(VetError::BadChar('\u{e9}'))
        );
        assert_eq!(
            vet_admin_line(&format!("asay {}", "x".repeat(95)), allowed),
            Err(VetError::TooLong)
        );
    }

    #[test]
    fn value_rules() {
        assert!(SessionName::new("Panicos [EU] Coop #1").is_ok());
        assert_eq!(SessionName::new(""), Err(ValueError::Empty));
        assert_eq!(SessionName::new("x\" quit \""), Err(ValueError::Quote));
        assert_eq!(
            SessionName::new("1st server"),
            Err(ValueError::LeadingNumber)
        );
        assert_eq!(SessionName::new("-x"), Err(ValueError::LeadingNumber));
        assert_eq!(SessionName::new(" x"), Err(ValueError::EdgeSpace));
        assert_eq!(
            SessionName::new("caf\u{e9}"),
            Err(ValueError::BadChar('\u{e9}'))
        );
        assert_eq!(SessionName::MAX_LEN, 85);
        assert!(SessionName::new("x".repeat(85)).is_ok());
        assert_eq!(
            SessionName::new("x".repeat(86)),
            Err(ValueError::TooLong { max: 85 })
        );
        assert!(MapName::new("Br(Silent-Op)").is_ok());
        assert_eq!(MapName::new("Two words"), Err(ValueError::Space));
        assert_eq!(MapName::new(">x"), Err(ValueError::LeadingSeparator));
        assert_eq!(MapName::new("a%n"), Err(ValueError::BadChar('%')));
        assert_eq!(MapName::new("3rdMap"), Err(ValueError::LeadingNumber));
        assert!(SessionName::new(">x<").is_ok());
        // `adminpass "…"` must fit a typed line of 49 characters (spike S6).
        assert_eq!(Password::MAX_LEN, 37);
        assert_eq!(KickName::MAX_LEN, 36);
        assert_eq!(
            format!("{:?}", Password::new("hunter2").unwrap()),
            "Password(***)"
        );
    }

    #[test]
    fn asay_splitting() {
        assert!(split_asay("   ").is_empty());
        let lines = split_asay("Server restart in 5 minutes.\nPlease finish your round, thanks!");
        let texts: Vec<_> = lines.iter().map(AsayLine::as_str).collect();
        assert_eq!(
            texts,
            [
                "Server restart in 5 minutes. Please finish",
                "your round, thanks!"
            ]
        );
        assert!(lines.iter().all(|l| l.as_str().len() <= ASAY_MAX_LEN));
        let long = split_asay(&"a".repeat(100));
        assert_eq!(long.len(), 3);
        assert_eq!(long[2].as_str().len(), 100 - 2 * ASAY_MAX_LEN);
        assert_eq!(split_asay("\u{160}vejk banned")[0].as_str(), "?vejk banned");
    }

    fn every_command() -> Vec<ConsoleCmd> {
        let mut commands = vec![
            ConsoleCmd::SessionName(SessionName::new("x".repeat(SessionName::MAX_LEN)).unwrap()),
            ConsoleCmd::Port(GamePort::new(GamePort::MAX).unwrap()),
            ConsoleCmd::Dedicated,
            ConsoleCmd::Host,
            ConsoleCmd::Password(Password::new("p".repeat(Password::MAX_LEN)).unwrap()),
            ConsoleCmd::AdminPass(Password::new("p".repeat(Password::MAX_LEN)).unwrap()),
            ConsoleCmd::AddMap(MapName::new("m".repeat(MapName::MAX_LEN)).unwrap()),
            ConsoleCmd::RemoveMap(MapName::new("m".repeat(MapName::MAX_LEN)).unwrap()),
            ConsoleCmd::KickSlot(31),
            ConsoleCmd::KickName(KickName::new("k".repeat(KickName::MAX_LEN)).unwrap()),
            ConsoleCmd::NextMap,
            ConsoleCmd::RestartRound,
            ConsoleCmd::ListPlayers,
            ConsoleCmd::Quit,
        ];
        commands.extend(Style::ALL.map(ConsoleCmd::Style));
        commands.extend([Domain::Local, Domain::Internet].map(ConsoleCmd::Domain));
        commands.extend(
            [VoiceCodec::None, VoiceCodec::TrueSpeech, VoiceCodec::Pcm].map(ConsoleCmd::VoiceChat),
        );
        commands.extend(
            split_asay(&"word ".repeat(30))
                .into_iter()
                .map(ConsoleCmd::Asay),
        );
        commands.push(ConsoleCmd::Set(
            NumericSetting::MaxInactivity,
            i32::from(u16::MAX),
        ));
        commands
    }

    #[test]
    fn every_command_renders_one_well_formed_command() {
        for command in every_command() {
            let line = command.to_line();
            let limit = if matches!(command, ConsoleCmd::SessionName(_)) {
                MAX_SCRIPT_LINE_LEN
            } else {
                // Typed at runtime: the server keeps only 49 characters (spike S6).
                MAX_TYPED_LINE_LEN
            };
            assert!(line.as_str().len() <= limit, "{line:?}");
            assert!(line.as_str().chars().all(is_console_char), "{line:?}");
            let parsed = parse_hosting_line(line.as_str()).unwrap();
            assert_eq!(parsed.len(), 1, "{line:?} -> {parsed:?}");
        }
    }

    #[test]
    fn values_survive_the_reader() {
        let line = ConsoleCmd::SessionName(SessionName::new("A -b >c 1").unwrap()).to_line();
        let parsed = parse_hosting_line(line.as_str()).unwrap();
        assert_eq!(parsed[0].args, [Token::Word("A -b >c 1".into())]);
        let line = ConsoleCmd::KickName(KickName::new("[CZ] Tomas").unwrap()).to_line();
        let parsed = parse_hosting_line(line.as_str()).unwrap();
        assert_eq!(parsed[0].args, [Token::Word("[CZ] Tomas".into())]);
        let line = ConsoleCmd::Set(NumericSetting::CoopLives, 7).to_line();
        assert_eq!(line.as_str(), "cooplives 7");
        assert_eq!(
            parse_hosting_line(line.as_str()).unwrap()[0].args,
            [Token::Number(7)]
        );
    }

    #[test]
    fn console_line_debug_hides_passwords() {
        let line = ConsoleCmd::AdminPass(Password::new("hunter2").unwrap()).to_line();
        assert_eq!(
            format!("{line:?}"),
            "ConsoleLine(\"adminpass \\\"***\\\"\")"
        );
        assert_eq!(line.as_str(), "adminpass \"hunter2\"");
        let line = ConsoleCmd::NextMap.to_line();
        assert_eq!(line.redacted(), "nextmap");
    }

    #[test]
    fn review_fixes_in_vetting() {
        let allowed = Keyword::allowed_in_admin_console;
        assert_eq!(
            vet_admin_line("mapname %s%n", allowed),
            Err(VetError::BadChar('%'))
        );
        assert_eq!(
            vet_admin_line("nextmap quit", allowed),
            Err(VetError::KeywordArgument("quit".to_owned()))
        );
        assert!(matches!(
            vet_admin_line("kickplayer exec", allowed),
            Err(VetError::KeywordArgument(_))
        ));
        assert!(vet_admin_line("nextmap Alps3", allowed).is_ok());
        assert!(vet_admin_line("asay restart in 5 minutes", allowed).is_ok());
        assert_eq!(split_asay("100% sure")[0].as_str(), "100? sure");
    }
}
