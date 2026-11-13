//! Fuzz-style tests for the status reply parser (`docs/08-security-review.md`): random bytes and mutated
//! real replies. A reply comes over UDP from anyone who can reach the query port, or spoof its address;
//! parsing must return, never panic, and what it accepts must survive a round trip.

use hd2sm_query::protocol::{encode_reply, parse_reply};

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
                    // A NUL or a section marker where it does not belong.
                    let byte = [0u8, 1, 2, 3, 0xff][self.below(5)];
                    data.insert(at, byte);
                }
                _ => data.truncate(at),
            }
        }
        data
    }
}

#[test]
fn replies_from_anything() {
    let seeds: [&[u8]; 3] = [
        include_bytes!("fixtures/real_coop_empty.bin"),
        include_bytes!("fixtures/real_objectives_empty_password.bin"),
        include_bytes!("fixtures/real_objectives_one_player.bin"),
    ];
    let mut rng = Rng(0x5eed_0101);
    let mut accepted = 0;
    for round in 0..20_000 {
        let data = if round % 4 == 0 {
            let len = rng.below(300);
            (0..len).map(|_| rng.next() as u8).collect()
        } else {
            let seed = seeds[rng.below(seeds.len())];
            rng.mutate(seed)
        };
        if let Ok(reply) = parse_reply(&data) {
            accepted += 1;
            let again = parse_reply(&encode_reply(&reply)).expect("its own encoding parses");
            assert_eq!(again, reply);
        }
    }
    assert!(accepted > 0, "some mutations still parse");
}
