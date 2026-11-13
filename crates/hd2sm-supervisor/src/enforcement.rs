//! Who joined, who left, and who must be kicked (`docs/02-plan.md` §6.4, §7). Pure logic: the actor
//! feeds it each player read and carries out the actions.
//!
//! Besides bans, the tracker enforces the server's access rules (`hd2sm-core::access`): a player shut out
//! by the whitelist is kicked like a banned one, and a player on the clan's side without the tag is warned
//! first and kicked if still there after the clan mode's grace period.
//!
//! A banned player is only messaged and kicked once they are in the game. The live check
//! (`docs/04-live-check.md`) showed that a `kickplayer` sent while the player is still loading does
//! nothing, that their client then hung and crashed, and that a message sent then is never seen. A player who
//! never gets in is kicked anyway after [`IN_GAME_WAIT`].

use std::collections::{BTreeSet, HashMap};
use std::net::Ipv4Addr;
use std::time::Duration;

use hd2sm_core::access::{
    AccessRules, ClanMode, KickRule, clan_kick_messages, clan_warning, whitelist_messages,
};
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
    /// The `team_` value the status reply gives for this name, when known.
    pub team: Option<i32>,
}

/// Why a player is to be kicked.
#[derive(Debug, Clone, PartialEq)]
pub enum Cause {
    Ban(Box<Ban>),
    Whitelist,
    Clan(ClanMode),
}

impl Cause {
    pub fn rule(&self) -> KickRule {
        match self {
            Self::Ban(_) => KickRule::Ban,
            Self::Whitelist => KickRule::Whitelist,
            Self::Clan(_) => KickRule::Clan,
        }
    }

    pub fn ban_id(&self) -> Option<BanId> {
        match self {
            Self::Ban(ban) => Some(ban.id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Joined(Observed),
    /// In the game and not to be kicked: say the welcome message (once a visit).
    Welcome(Observed),
    Left(Observed),
    /// A player to be kicked is still loading; the kick waits until they are in the game.
    KickDeferred {
        player: Observed,
        cause: Cause,
    },
    /// Send `messages` (only on the first attempt), then kick.
    Kick {
        player: Observed,
        cause: Cause,
        messages: Vec<AsayLine>,
        attempt: u32,
    },
    KickFailed {
        player: Observed,
        cause: Cause,
    },
    /// Tell a player on the clan's side without the tag to switch sides.
    ClanWarn {
        player: Observed,
        clan: ClanMode,
        messages: Vec<AsayLine>,
    },
}

#[derive(Debug)]
struct KickState {
    cause: Cause,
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
    /// Players warned for being on the clan's side, and when.
    clan_warned: HashMap<String, Timestamp>,
    access: AccessRules,
    /// Players welcomed this visit.
    welcomed: BTreeSet<(String, Option<Ipv4Addr>)>,
    /// The first update after a reset has been seen: players already there then (hd2sm took over a
    /// running server) are not welcomed.
    primed: bool,
}

impl PlayerTracker {
    /// What to enforce besides bans (from the server's spec); kept across [`Self::reset`].
    pub fn set_access(&mut self, access: AccessRules) {
        if access.clan != self.access.clan {
            self.clan_warned.clear();
        }
        self.access = access;
    }

    /// Why the player must go, if they must: a ban, else the whitelist, else clan mode once the warning
    /// has run out (warning first, as an action).
    fn cause(
        &mut self,
        now: Timestamp,
        player: &Observed,
        ban: Option<&Ban>,
        actions: &mut Vec<Action>,
    ) -> Option<Cause> {
        let identity = PlayerIdentity {
            name: &player.name,
            ip: player.ip,
        };
        let other = match ban {
            Some(ban) => Some(Cause::Ban(Box::new(ban.clone()))),
            None if self.access.excludes(&identity) => Some(Cause::Whitelist),
            None => None,
        };
        let clan = self.access.clan.clone();
        match (other, clan) {
            (Some(cause), _) => {
                self.clan_warned.remove(&player.name);
                Some(cause)
            }
            (None, Some(clan)) if player.in_game && clan.violated_by(&player.name, player.team) => {
                match self.clan_warned.get(&player.name) {
                    None => {
                        self.clan_warned.insert(player.name.clone(), now);
                        actions.push(Action::ClanWarn {
                            player: player.clone(),
                            messages: clan_warning(&player.name, &clan),
                            clan,
                        });
                        None
                    }
                    Some(at)
                        if since(now, *at)
                            >= Duration::from_secs(u64::from(clan.grace_seconds)) =>
                    {
                        Some(Cause::Clan(clan))
                    }
                    Some(_) => None,
                }
            }
            (None, _) => {
                self.clan_warned.remove(&player.name);
                None
            }
        }
    }

    /// Forget everything (a new server process).
    pub fn reset(&mut self) {
        self.present.clear();
        self.kicks.clear();
        self.clan_warned.clear();
        self.welcomed.clear();
        self.primed = false;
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
                team: None,
            }));
        }
        self.welcomed.retain(|key| current.contains(key));
        self.present = current;
        self.kicks
            .retain(|name, _| players.iter().any(|p| &p.name == name));
        self.clan_warned
            .retain(|name, _| players.iter().any(|p| &p.name == name));

        for player in players {
            let identity = PlayerIdentity {
                name: &player.name,
                ip: player.ip,
            };
            let ban = bans.check(server, &identity, now).cloned();
            let cause = self.cause(now, player, ban.as_ref(), &mut actions);
            if cause.is_none()
                && player.in_game
                && !self.kicks.contains_key(&player.name)
                && self.welcomed.insert((player.name.clone(), player.ip))
                && self.primed
            {
                actions.push(Action::Welcome(player.clone()));
            }
            match self.kicks.get(&player.name) {
                // Not kicked yet: follow the rules (a ban lifted while they load ends the wait).
                Some(kick) if kick.attempts == 0 && cause.is_none() => {
                    self.kicks.remove(&player.name);
                    continue;
                }
                Some(_) => {}
                None => {
                    let Some(cause) = cause else { continue };
                    if !player.in_game {
                        actions.push(Action::KickDeferred {
                            player: player.clone(),
                            cause: cause.clone(),
                        });
                    }
                    self.kicks.insert(
                        player.name.clone(),
                        KickState {
                            cause,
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
                    cause: kick.cause.clone(),
                });
                continue;
            }
            kick.attempts += 1;
            kick.last_at = Some(now);
            let messages = match (&kick.cause, kick.attempts) {
                (Cause::Ban(ban), 1) => kick_messages(ban, &player.name, now, appeal_hint),
                (Cause::Whitelist, 1) => whitelist_messages(&player.name, appeal_hint),
                (Cause::Clan(clan), 1) => clan_kick_messages(&player.name, clan),
                _ => Vec::new(),
            };
            actions.push(Action::Kick {
                player: player.clone(),
                cause: kick.cause.clone(),
                messages,
                attempt: kick.attempts,
            });
        }
        self.primed = true;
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
            team: None,
        }
    }

    fn on_team(mut player: Observed, team: i32) -> Observed {
        player.team = Some(team);
        player
    }

    #[test]
    fn whitelist_shuts_out_everyone_else() {
        use hd2sm_core::access::{WhitelistDraft, WhitelistEntry};
        use hd2sm_core::bans::{NameMatcher, NameMode};

        let entry = |name: &str| -> WhitelistEntry {
            WhitelistDraft {
                name: Some(NameMatcher::new(NameMode::Contains, name).unwrap()),
                ip: None,
                note: String::new(),
            }
            .into_entry(1, Actor::System, t(0))
            .unwrap()
        };
        let mut tracker = PlayerTracker::default();
        tracker.set_access(AccessRules {
            whitelist: Some(vec![entry("[TAG]")]),
            clan: None,
        });
        let none = BanMatcher::default();
        let member = player(0, "[TAG] Ace", [192, 0, 2, 1]);
        let stranger = player(1, "Stranger", [192, 0, 2, 2]);
        let a = tracker.update(
            t(0),
            SERVER,
            &[member.clone(), loading(stranger.clone())],
            &none,
            None,
        );
        assert_eq!(
            kinds(&a),
            ["joined [TAG] Ace", "joined Stranger", "deferred Stranger"]
        );
        let a = tracker.update(
            t(2),
            SERVER,
            &[member.clone(), stranger.clone()],
            &none,
            None,
        );
        assert_eq!(kinds(&a), ["kick Stranger #1 (1 lines)"]);
        match &a[0] {
            Action::Kick {
                cause, messages, ..
            } => {
                assert_eq!(cause.rule(), KickRule::Whitelist);
                assert_eq!(cause.ban_id(), None);
                assert_eq!(messages[0].as_str(), "Stranger: whitelisted players only");
            }
            other => panic!("{other:?}"),
        }
        // Whitelist off: nobody is kicked any more (the pending retry is dropped only before the first kick).
        tracker.set_access(AccessRules::default());
        let fresh = player(2, "Newcomer", [192, 0, 2, 3]);
        let a = tracker.update(t(4), SERVER, &[member, fresh], &none, None);
        assert_eq!(kinds(&a), ["joined Newcomer", "left Stranger"]);
    }

    #[test]
    fn clan_mode_warns_then_kicks_those_who_stay() {
        use hd2sm_core::access::{ClanMode, Side};

        let mut tracker = PlayerTracker::default();
        tracker.set_access(AccessRules {
            whitelist: None,
            clan: Some(ClanMode {
                tag: "=XX=".into(),
                side: Side::Allied,
                grace_seconds: 30,
            }),
        });
        let none = BanMatcher::default();
        let member = on_team(player(0, "=XX= Ace", [192, 0, 2, 1]), 1);
        let intruder = on_team(player(1, "Rookie", [192, 0, 2, 2]), 1);
        let switcher = on_team(player(2, "Switcher", [192, 0, 2, 3]), 1);
        let a = tracker.update(
            t(0),
            SERVER,
            &[member.clone(), intruder.clone(), switcher.clone()],
            &none,
            None,
        );
        assert_eq!(
            kinds(&a),
            [
                "joined =XX= Ace",
                "joined Rookie",
                "joined Switcher",
                "warned Rookie",
                "warned Switcher"
            ]
        );
        // The switcher moves to the other side; the intruder stays past the grace period.
        let moved = on_team(switcher.clone(), 0);
        let a = tracker.update(
            t(20),
            SERVER,
            &[member.clone(), intruder.clone(), moved.clone()],
            &none,
            None,
        );
        assert!(kinds(&a).is_empty(), "{a:?}");
        let a = tracker.update(
            t(31),
            SERVER,
            &[member.clone(), intruder.clone(), moved.clone()],
            &none,
            None,
        );
        assert_eq!(kinds(&a), ["kick Rookie #1 (1 lines)"]);
        match &a[0] {
            Action::Kick {
                cause, messages, ..
            } => {
                assert_eq!(cause.rule(), KickRule::Clan);
                assert_eq!(messages[0].as_str(), "Rookie kicked: Allied is for =XX=");
            }
            other => panic!("{other:?}"),
        }
        // Coming back to the clan's side later is warned again, not kicked at once.
        let back = on_team(switcher, 1);
        let a = tracker.update(t(40), SERVER, &[member, back], &none, None);
        assert_eq!(kinds(&a), ["left Rookie", "warned Switcher"]);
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

    /// The actions as words, without welcomes (tested on their own).
    fn kinds(actions: &[Action]) -> Vec<String> {
        actions
            .iter()
            .filter(|a| !matches!(a, Action::Welcome(_)))
            .map(|a| match a {
                Action::Welcome(p) => format!("welcome {}", p.name),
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
                Action::ClanWarn { player, .. } => format!("warned {}", player.name),
            })
            .collect()
    }

    fn welcomes(actions: &[Action]) -> Vec<String> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Welcome(p) => Some(p.name.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn players_are_welcomed_once_in_the_game_once_a_visit() {
        let mut tracker = PlayerTracker::default();
        let none = BanMatcher::new(Vec::new(), t(0));
        let loading = |name: &str, ip| Observed {
            in_game: false,
            ..player(1, name, ip)
        };
        // Already there when hd2sm took over: not welcomed.
        let actions = tracker.update(
            t(0),
            SERVER,
            &[player(0, "Old", [192, 0, 2, 1])],
            &none,
            None,
        );
        assert!(welcomes(&actions).is_empty());
        // Loading: not yet; in the game: once.
        let actions = tracker.update(
            t(2),
            SERVER,
            &[
                player(0, "Old", [192, 0, 2, 1]),
                loading("New", [192, 0, 2, 2]),
            ],
            &none,
            None,
        );
        assert!(welcomes(&actions).is_empty());
        let both = [
            player(0, "Old", [192, 0, 2, 1]),
            player(1, "New", [192, 0, 2, 2]),
        ];
        let actions = tracker.update(t(4), SERVER, &both, &none, None);
        assert_eq!(welcomes(&actions), ["New"]);
        let actions = tracker.update(t(6), SERVER, &both, &none, None);
        assert!(welcomes(&actions).is_empty(), "once");
        // Leaving and coming back is a new visit.
        tracker.update(t(8), SERVER, &both[..1], &none, None);
        let actions = tracker.update(t(10), SERVER, &both, &none, None);
        assert_eq!(welcomes(&actions), ["New"]);
        // Someone to be kicked is not welcomed.
        let banned = ip_ban("192.0.2.3/32", None);
        let griefer = player(2, "Griefer", [192, 0, 2, 3]);
        let actions = tracker.update(
            t(12),
            SERVER,
            &[both[0].clone(), both[1].clone(), griefer],
            &banned,
            None,
        );
        assert!(welcomes(&actions).is_empty(), "{:?}", kinds(&actions));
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
