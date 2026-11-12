//! Who joined, who left, and who must be kicked (`docs/02-plan.md` §6.4, §7). Pure logic: the actor
//! feeds it each player read and carries out the actions.
//!
//! A banned player is only messaged and kicked once they are in the game. The live check
//! (`docs/04-live-check.md`) showed that a `kickplayer` sent while the player is still loading does
//! nothing, that their client then hung and crashed, and that a message sent then is never seen. A player who
//! never gets in is kicked anyway after [`IN_GAME_WAIT`].

use std::collections::{BTreeSet, HashMap};
use std::net::Ipv4Addr;
use std::time::Duration;

use hd2sm_core::bans::{Ban, BanMatcher, PlayerIdentity, kick_messages};
use hd2sm_core::console::AsayLine;
use hd2sm_core::model::{BanId, ServerId};
use jiff::Timestamp;

use crate::clock::since;

/// A kicked player still present after this long is kicked again. The real server's kick takes 6–10 s to
/// land (live check).
pub const KICK_RETRY_AFTER: Duration = Duration::from_secs(15);
/// Kicks per player before giving up and raising an alert.
pub const KICK_ATTEMPTS: u32 = 3;
/// A banned player still loading after this long is kicked anyway.
pub const IN_GAME_WAIT: Duration = Duration::from_secs(90);

/// A player as read: from the player table (slot and IP) or, without one, from the status query (name
/// only, and assumed in the game).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Observed {
    pub slot: Option<u8>,
    pub name: String,
    pub ip: Option<Ipv4Addr>,
    /// `false` while the player is still loading.
    pub in_game: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Joined(Observed),
    Left(Observed),
    /// A banned player is still loading; the kick waits until they are in the game.
    KickDeferred {
        player: Observed,
        ban: BanId,
    },
    /// Send `messages` (only on the first attempt), then kick.
    Kick {
        player: Observed,
        ban: Box<Ban>,
        messages: Vec<AsayLine>,
        attempt: u32,
    },
    KickFailed {
        player: Observed,
        ban: BanId,
    },
}

#[derive(Debug)]
struct KickState {
    ban: Box<Ban>,
    /// When the banned player was first seen in this visit.
    first_seen: Timestamp,
    last_at: Option<Timestamp>,
    attempts: u32,
    gave_up: bool,
}

#[derive(Debug, Default)]
pub struct PlayerTracker {
    present: BTreeSet<(String, Option<Ipv4Addr>)>,
    kicks: HashMap<String, KickState>,
}

impl PlayerTracker {
    /// Forget everything (a new server process).
    pub fn reset(&mut self) {
        self.present.clear();
        self.kicks.clear();
    }

    pub fn update(
        &mut self,
        now: Timestamp,
        server: ServerId,
        players: &[Observed],
        bans: &BanMatcher,
        appeal_hint: Option<&str>,
    ) -> Vec<Action> {
        let mut actions = Vec::new();

        let current: BTreeSet<(String, Option<Ipv4Addr>)> =
            players.iter().map(|p| (p.name.clone(), p.ip)).collect();
        for player in players {
            if !self.present.contains(&(player.name.clone(), player.ip)) {
                actions.push(Action::Joined(player.clone()));
            }
        }
        for (name, ip) in self.present.difference(&current) {
            actions.push(Action::Left(Observed {
                slot: None,
                name: name.clone(),
                ip: *ip,
                in_game: false,
            }));
        }
        self.present = current;
        self.kicks
            .retain(|name, _| players.iter().any(|p| &p.name == name));

        for player in players {
            let identity = PlayerIdentity {
                name: &player.name,
                ip: player.ip,
            };
            let ban = bans.check(server, &identity, now);
            match self.kicks.get(&player.name) {
                // Not kicked yet: follow the ban list (a ban lifted while they load ends the wait).
                Some(kick) if kick.attempts == 0 && ban.is_none() => {
                    self.kicks.remove(&player.name);
                    continue;
                }
                Some(_) => {}
                None => {
                    let Some(ban) = ban else { continue };
                    if !player.in_game {
                        actions.push(Action::KickDeferred {
                            player: player.clone(),
                            ban: ban.id,
                        });
                    }
                    self.kicks.insert(
                        player.name.clone(),
                        KickState {
                            ban: Box::new(ban.clone()),
                            first_seen: now,
                            last_at: None,
                            attempts: 0,
                            gave_up: false,
                        },
                    );
                }
            }
            let Some(kick) = self.kicks.get_mut(&player.name) else {
                continue;
            };
            let ready = player.in_game || since(now, kick.first_seen) >= IN_GAME_WAIT;
            let waiting = kick
                .last_at
                .is_some_and(|last| since(now, last) < KICK_RETRY_AFTER);
            if kick.gave_up || !ready || waiting {
                continue;
            }
            if kick.attempts >= KICK_ATTEMPTS {
                kick.gave_up = true;
                actions.push(Action::KickFailed {
                    player: player.clone(),
                    ban: kick.ban.id,
                });
                continue;
            }
            kick.attempts += 1;
            kick.last_at = Some(now);
            let messages = if kick.attempts == 1 {
                kick_messages(&kick.ban, &player.name, now, appeal_hint)
            } else {
                Vec::new()
            };
            actions.push(Action::Kick {
                player: player.clone(),
                ban: kick.ban.clone(),
                messages,
                attempt: kick.attempts,
            });
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use hd2sm_core::bans::{BanDraft, BanLength, BanScope, BanSource, Combine, IpRange};
    use hd2sm_core::model::Actor;
    use jiff::SignedDuration;

    use super::*;
    use crate::clock::after;

    const SERVER: ServerId = ServerId(1);

    fn t(seconds: u64) -> Timestamp {
        after(
            "2026-11-11T12:00:00Z".parse().unwrap(),
            Duration::from_secs(seconds),
        )
    }

    fn player(slot: u8, name: &str, ip: [u8; 4]) -> Observed {
        Observed {
            slot: Some(slot),
            name: name.into(),
            ip: Some(Ipv4Addr::from(ip)),
            in_game: true,
        }
    }

    fn loading(mut player: Observed) -> Observed {
        player.in_game = false;
        player
    }

    fn ip_ban(range: &str, minutes: Option<i64>) -> BanMatcher {
        let ban = BanDraft {
            scope: BanScope::Global,
            name: None,
            ip: Some(range.parse::<IpRange>().unwrap()),
            combine: Combine::Any,
            reason: "Griefing".into(),
            length: minutes.map_or(BanLength::Permanent, |m| {
                BanLength::For(SignedDuration::from_mins(m))
            }),
            source: BanSource::Manual,
        }
        .into_ban(BanId(7), Actor::System, t(0))
        .unwrap();
        BanMatcher::new([ban], t(0))
    }

    fn kinds(actions: &[Action]) -> Vec<String> {
        actions
            .iter()
            .map(|a| match a {
                Action::Joined(p) => format!("joined {}", p.name),
                Action::Left(p) => format!("left {}", p.name),
                Action::KickDeferred { player, .. } => format!("deferred {}", player.name),
                Action::Kick {
                    player,
                    attempt,
                    messages,
                    ..
                } => format!("kick {} #{attempt} ({} lines)", player.name, messages.len()),
                Action::KickFailed { player, .. } => format!("gave up {}", player.name),
            })
            .collect()
    }

    #[test]
    fn joins_and_leaves() {
        let mut tracker = PlayerTracker::default();
        let none = BanMatcher::default();
        let alpha = player(0, "Alpha", [192, 0, 2, 1]);
        let bravo = player(1, "Bravo", [192, 0, 2, 2]);
        let a = tracker.update(t(0), SERVER, std::slice::from_ref(&alpha), &none, None);
        assert_eq!(kinds(&a), ["joined Alpha"]);
        let a = tracker.update(t(2), SERVER, &[alpha.clone(), bravo.clone()], &none, None);
        assert_eq!(kinds(&a), ["joined Bravo"]);
        let a = tracker.update(t(4), SERVER, &[bravo], &none, None);
        assert_eq!(kinds(&a), ["left Alpha"]);
    }

    #[test]
    fn banned_players_are_kicked_retried_then_given_up_on() {
        let mut tracker = PlayerTracker::default();
        let bans = ip_ban("198.51.100.0/24", None);
        let griefer = player(3, "Griefer", [198, 51, 100, 9]);
        let friend = player(4, "Friend", [192, 0, 2, 4]);
        let players = [griefer, friend];
        let a = tracker.update(t(0), SERVER, &players, &bans, Some("Appeal: example.org"));
        assert_eq!(
            kinds(&a),
            [
                "joined Griefer",
                "joined Friend",
                "kick Griefer #1 (3 lines)"
            ]
        );
        assert!(
            tracker
                .update(t(10), SERVER, &players, &bans, None)
                .is_empty(),
            "a kick takes several seconds to land: wait before retrying"
        );
        assert_eq!(
            kinds(&tracker.update(t(15), SERVER, &players, &bans, None)),
            ["kick Griefer #2 (0 lines)"]
        );
        assert_eq!(
            kinds(&tracker.update(t(30), SERVER, &players, &bans, None)),
            ["kick Griefer #3 (0 lines)"]
        );
        assert_eq!(
            kinds(&tracker.update(t(45), SERVER, &players, &bans, None)),
            ["gave up Griefer"]
        );
        assert!(
            tracker
                .update(t(90), SERVER, &players, &bans, None)
                .is_empty(),
            "alerts once"
        );
    }

    #[test]
    fn a_loading_player_is_kicked_once_in_the_game() {
        let mut tracker = PlayerTracker::default();
        let bans = ip_ban("198.51.100.9", None);
        let griefer = player(3, "Griefer", [198, 51, 100, 9]);
        let still_loading = [loading(griefer.clone())];
        assert_eq!(
            kinds(&tracker.update(t(0), SERVER, &still_loading, &bans, None)),
            ["joined Griefer", "deferred Griefer"]
        );
        assert!(
            tracker
                .update(t(5), SERVER, &still_loading, &bans, None)
                .is_empty(),
            "no message or kick while loading, and the deferral is reported once"
        );
        assert_eq!(
            kinds(&tracker.update(t(8), SERVER, &[griefer], &bans, None)),
            ["kick Griefer #1 (2 lines)"],
            "the message goes out once they can see it"
        );
    }

    #[test]
    fn a_player_who_never_gets_in_is_kicked_after_the_wait() {
        let mut tracker = PlayerTracker::default();
        let bans = ip_ban("198.51.100.9", None);
        let stuck = [loading(player(3, "Griefer", [198, 51, 100, 9]))];
        tracker.update(t(0), SERVER, &stuck, &bans, None);
        assert!(
            tracker
                .update(t(89), SERVER, &stuck, &bans, None)
                .is_empty()
        );
        assert_eq!(
            kinds(&tracker.update(t(90), SERVER, &stuck, &bans, None)),
            ["kick Griefer #1 (2 lines)"]
        );
    }

    #[test]
    fn a_ban_lifted_while_the_player_loads_is_not_carried_out() {
        let mut tracker = PlayerTracker::default();
        let bans = ip_ban("198.51.100.9", None);
        let griefer = player(3, "Griefer", [198, 51, 100, 9]);
        tracker.update(t(0), SERVER, &[loading(griefer.clone())], &bans, None);
        let lifted = BanMatcher::default();
        assert!(
            tracker
                .update(t(8), SERVER, &[griefer], &lifted, None)
                .is_empty()
        );
    }

    #[test]
    fn retries_also_wait_for_the_game() {
        let mut tracker = PlayerTracker::default();
        let bans = ip_ban("198.51.100.9", None);
        let griefer = player(3, "Griefer", [198, 51, 100, 9]);
        tracker.update(t(0), SERVER, std::slice::from_ref(&griefer), &bans, None);
        // A map change puts everyone back to loading.
        let reloading = [loading(griefer.clone())];
        assert!(
            tracker
                .update(t(20), SERVER, &reloading, &bans, None)
                .is_empty()
        );
        assert_eq!(
            kinds(&tracker.update(t(25), SERVER, &[griefer], &bans, None)),
            ["kick Griefer #2 (0 lines)"]
        );
    }

    #[test]
    fn a_kicked_player_who_returns_is_kicked_again() {
        let mut tracker = PlayerTracker::default();
        let bans = ip_ban("198.51.100.9", None);
        let griefer = player(3, "Griefer", [198, 51, 100, 9]);
        tracker.update(t(0), SERVER, std::slice::from_ref(&griefer), &bans, None);
        assert_eq!(
            kinds(&tracker.update(t(2), SERVER, &[], &bans, None)),
            ["left Griefer"]
        );
        let a = tracker.update(t(30), SERVER, &[griefer], &bans, None);
        assert_eq!(kinds(&a), ["joined Griefer", "kick Griefer #1 (2 lines)"]);
    }

    #[test]
    fn expired_bans_no_longer_kick() {
        let mut tracker = PlayerTracker::default();
        let bans = ip_ban("198.51.100.9", Some(2));
        let griefer = player(3, "Griefer", [198, 51, 100, 9]);
        assert_eq!(
            kinds(&tracker.update(t(180), SERVER, &[griefer], &bans, None)),
            ["joined Griefer"]
        );
    }
}
