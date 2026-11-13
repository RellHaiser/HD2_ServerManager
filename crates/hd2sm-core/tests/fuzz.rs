//! Fuzz-style tests (`docs/08-security-review.md`): random and mutated inputs for the parsers that read
//! text from outside hd2sm, with no new dependency. Each must return, never panic, and keep its promises
//! about what it lets through. The generator is seeded, so a failure repeats.

use hd2sm_core::console::{
    ASAY_MAX_LEN, Keyword, MAX_TYPED_LINE_LEN, asay_line, parse_hosting_line, split_asay,
    vet_admin_line,
};
use hd2sm_core::legacy::{servermanager, spectre};
use hd2sm_core::maplist::parse_mpmaplist;
use hd2sm_core::mods::check_entry_path;
use hd2sm_core::public::{Part, paragraphs};
use hd2sm_core::text::{decode_cp1252, is_console_char};

/// xorshift64*: small, seeded, good enough to shake parsers.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }

    /// Text from pieces that matter to the parsers, mixed with random characters.
    fn text(&mut self, pieces: &[&str], len: usize) -> String {
        let mut out = String::new();
        for _ in 0..len {
            match self.below(4) {
                0 => out.push(char::from_u32(self.below(0x3000) as u32).unwrap_or('?')),
                1 => out.push(char::from(self.below(128) as u8)),
                _ => out.push_str(self.pick(pieces)),
            }
        }
        out
    }

    /// `seed` with a few bytes changed, inserted, removed or a slice repeated.
    fn mutate(&mut self, seed: &[u8]) -> Vec<u8> {
        let mut data = seed.to_vec();
        for _ in 0..=self.below(8) {
            let at = self.below(data.len() + 1);
            match self.below(5) {
                0 if at < data.len() => data[at] = self.next() as u8,
                1 => {
                    let byte = self.next() as u8;
                    data.insert(at, byte);
                }
                2 if at < data.len() => {
                    data.remove(at);
                }
                3 => {
                    let end = (at + self.below(64)).min(data.len());
                    let slice = data[at..end].to_vec();
                    data.splice(at..at, slice);
                }
                _ => data.truncate(at),
            }
        }
        data
    }
}

const ROUNDS: usize = 3000;

#[test]
fn console_lines_from_anything() {
    let mut rng = Rng(0x5eed_0001);
    let pieces = [
        " ",
        "\"",
        ";",
        "\n",
        "\r",
        "\t",
        "\\",
        "asay",
        "kickplayer",
        "nextmap",
        "exec",
        "password",
        "adminpass",
        "1",
        "99",
        "say",
        "quit",
        "\u{0}",
        "é",
        "  ",
    ];
    for _ in 0..ROUNDS {
        let len = rng.below(30);
        let line = rng.text(&pieces, len);
        let _ = parse_hosting_line(&line);
        if let Ok(vetted) = vet_admin_line(&line, Keyword::allowed_in_admin_console) {
            let text = vetted.as_str();
            assert!(text.len() <= MAX_TYPED_LINE_LEN, "{text:?}");
            assert!(text.chars().all(is_console_char), "{text:?}");
            assert_eq!(parse_hosting_line(text).map(|c| c.len()), Ok(1), "{text:?}");
        }
        for asay in split_asay(&line) {
            let text = asay.as_str();
            assert!(!text.is_empty() && text.len() <= ASAY_MAX_LEN, "{text:?}");
            assert!(text.chars().all(is_console_char), "{text:?}");
        }
        if let Some(asay) = asay_line(&line) {
            assert!(asay.as_str().len() <= ASAY_MAX_LEN);
            assert!(asay.as_str().chars().all(is_console_char));
        }
    }
}

#[test]
fn map_lists_from_anything() {
    let mut rng = Rng(0x5eed_0002);
    let seed =
        b"[Objectives]\r\nAlps3\r\nCastle\r\n\r\n[Occupation]\r\nDesert ; comment\r\n[Coop]\r\n";
    for round in 0..ROUNDS {
        let bytes = if round % 2 == 0 {
            rng.mutate(seed)
        } else {
            let len = rng.below(200);
            rng.bytes(len)
        };
        let catalog = parse_mpmaplist(&decode_cp1252(&bytes));
        assert!(
            catalog.total_maps() <= bytes.len(),
            "no more maps than bytes"
        );
    }
}

#[test]
fn legacy_configs_from_anything() {
    let mut rng = Rng(0x5eed_0003);
    let servermanager = include_bytes!("fixtures/legacy/servermanager_config.txt");
    let spectre = include_bytes!("fixtures/legacy/spectre_config.json");
    for _ in 0..ROUNDS / 3 {
        let _ = servermanager::parse(&decode_cp1252(&rng.mutate(servermanager)));
        let _ = spectre::parse(&String::from_utf8_lossy(&rng.mutate(spectre)));
        let len = rng.below(400);
        let noise = rng.bytes(len);
        let _ = servermanager::parse(&decode_cp1252(&noise));
        let _ = spectre::parse(&String::from_utf8_lossy(&noise));
    }
}

#[test]
fn package_paths_from_anything() {
    let mut rng = Rng(0x5eed_0004);
    let pieces = [
        "a", "b.pak", "/", "\\", "..", ".", ":", "con", "nul.txt", "COM1", "lpt9", " ", "\u{0}",
        "*", "?", "\"", "<", "|", "ü", "~", "data",
    ];
    for _ in 0..ROUNDS * 3 {
        let len = rng.below(12);
        let raw = rng.text(&pieces, len);
        let Ok(path) = check_entry_path(&raw) else {
            continue;
        };
        assert!(
            !path.is_empty() && !path.starts_with('/') && !path.contains('\\'),
            "{raw:?}"
        );
        assert!(!path.contains(':'), "{raw:?}");
        for part in path.split('/') {
            assert!(!part.is_empty() && part != "." && part != "..", "{raw:?}");
            assert!(!part.ends_with('.') && !part.ends_with(' '), "{raw:?}");
            assert!(!part.chars().any(char::is_control), "{raw:?}");
        }
        // Joined under a root it stays under it.
        let root = std::path::Path::new("root");
        let joined = root.join(&path);
        assert!(joined.starts_with(root), "{raw:?}");
        assert!(
            joined
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
            "{raw:?}"
        );
    }
}

#[test]
fn public_descriptions_from_anything() {
    let mut rng = Rng(0x5eed_0005);
    let pieces = [
        "https://",
        "http://",
        "example.org/x?a=1&b=<2>",
        " ",
        "\n",
        "\r\n",
        "\n\n",
        "<script>",
        "\"",
        "'",
        "javascript:",
        "https://\n",
        "ä",
    ];
    for _ in 0..ROUNDS {
        let len = rng.below(40);
        let text = rng.text(&pieces, len);
        for paragraph in paragraphs(&text) {
            assert!(!paragraph.parts.is_empty());
            for part in paragraph.parts {
                if let Part::Link { url } = part {
                    assert!(url.starts_with("https://"), "{url:?}");
                    assert!(!url.chars().any(char::is_whitespace), "{url:?}");
                }
            }
        }
    }
}
