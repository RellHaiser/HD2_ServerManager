//! The start script the dedicated server runs with `-cmd -exec` (`docs/02-plan.md` §5.1).
//!
//! The order follows the analysis of the reference managers (`docs/01-reference-analysis.md` §2.3), with
//! two deliberate differences, both from the console behaviour in `crate::console`:
//!
//! - `port` always comes **before** `domain`: `port` also switches the domain to internet, so a local
//!   server gets its port first and `domain local` afterwards (the references skipped `port` for local
//!   servers, leaving them on the game's default port).
//! - `password` and `adminpass` are only written when set: an empty quoted value still marks the session
//!   as password protected.
//!
//! `style` comes before the maps and rules because it selects the style's map list and resets the
//! setup's rules.

use thiserror::Error;

use crate::console::{ConsoleCmd, ConsoleLine};
use crate::model::{ExeKind, GamePort, Profile};
use crate::rules::NumericSetting;

/// File name of the start script, written into the instance's game folder.
pub const START_SCRIPT_FILE: &str = "hd2sm_start.txt";

/// Command-line arguments for the server executable (working directory: the game folder).
pub const LAUNCH_ARGS: [&str; 3] = ["-cmd", "-exec", START_SCRIPT_FILE];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScriptError {
    #[error("the map rotation is empty; the server cannot start without a map")]
    EmptyRotation,
}

/// The line end of a start script: CRLF on Windows, as the official servers' own scripts have; LF
/// elsewhere, where the port's server reads a CR as part of the line (`style objectives\r` is not a
/// command, and `mapname Africa1\r` names no map).
#[cfg(windows)]
pub const LINE_END: &str = "\r\n";
#[cfg(not(windows))]
pub const LINE_END: &str = "\n";

/// The lines of a start script. It contains passwords: the file should be removed once the server runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartScript {
    lines: Vec<ConsoleLine>,
}

impl StartScript {
    pub fn lines(&self) -> &[ConsoleLine] {
        &self.lines
    }

    /// File contents: [`LINE_END`] after every line, no leading blank line, and one after the last line too
    /// (the server does not run a last line without one).
    pub fn file_contents(&self) -> String {
        let mut contents = String::new();
        for line in &self.lines {
            contents.push_str(line.as_str());
            contents.push_str(LINE_END);
        }
        contents
    }
}

/// `exe`: the server it is for. Only OpenHD2's gets the settings the official servers do not have.
pub fn build_start_script(
    port: GamePort,
    exe: ExeKind,
    profile: &Profile,
) -> Result<StartScript, ScriptError> {
    use ConsoleCmd as C;
    use NumericSetting as N;

    if profile.rotation.is_empty() {
        return Err(ScriptError::EmptyRotation);
    }

    let flag = |on: bool| i32::from(on);
    let mut commands = vec![
        C::SessionName(profile.session_name.clone()),
        C::Style(profile.style),
    ];
    commands.extend(profile.rotation.iter().cloned().map(C::AddMap));
    commands.extend([
        C::Set(N::MaxClients, i32::from(profile.max_clients)),
        C::Set(N::PointLimit, i32::from(profile.point_limit)),
        C::Set(N::RoundLimit, i32::from(profile.round_limit)),
        C::Set(N::RoundCount, i32::from(profile.round_count)),
        C::Set(N::AllowRespawn, flag(profile.allow_respawn)),
        C::Set(N::RespawnTime, i32::from(profile.respawn_time)),
        C::Set(N::SpawnProtection, i32::from(profile.spawn_protection)),
        C::Set(N::FriendlyFire, flag(profile.friendly_fire)),
        C::Set(N::InverseDamage, i32::from(profile.inverse_damage)),
        C::Set(N::Warmup, i32::from(profile.warmup)),
        C::Set(N::AutoTeamBalance, flag(profile.auto_team_balance)),
        C::Set(N::ThirdPersonView, flag(profile.third_person_view)),
        C::Set(N::FallingDamage, flag(profile.falling_damage)),
        C::Port(port),
        C::Domain(profile.domain),
    ]);
    commands.extend(profile.password.clone().map(C::Password));
    commands.extend(profile.admin_pass.clone().map(C::AdminPass));
    commands.extend([
        C::Set(N::AllowVehicles, flag(profile.allow_vehicles)),
        C::Set(N::MaxPing, i32::from(profile.max_ping)),
        C::Set(N::MaxFreq, i32::from(profile.max_freq)),
        C::Set(N::MaxInactivity, i32::from(profile.max_inactivity)),
        C::VoiceChat(profile.voice_chat),
        C::Set(N::AutoRestart, 0),
        C::Set(
            N::CoopDifficulty,
            i32::from(profile.coop_difficulty.console_value()),
        ),
        C::Set(N::CoopLives, i32::from(profile.coop_lives)),
        C::Set(N::AllowCrosshair, flag(profile.allow_crosshair)),
        C::Set(N::SpawnOnStart, 0),
        C::Set(N::TeamLives, flag(profile.team_lives)),
    ]);
    if exe.is_openhd2() {
        commands.extend(
            profile
                .openhd2_settings()
                .into_iter()
                .filter_map(|(_, setting, option)| Some(C::Set(setting, option.console_value()?))),
        );
    }
    commands.extend([C::Dedicated, C::Host]);

    Ok(StartScript {
        lines: commands.iter().map(ConsoleCmd::to_line).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::{MapName, Password, SessionName, parse_hosting_line};
    use crate::model::{Difficulty, Domain, HostOption, Style, VoiceCodec};

    fn profile() -> Profile {
        let mut p = Profile::new(
            "Main",
            SessionName::new("hd2sm test").unwrap(),
            Style::Cooperative,
            vec![
                MapName::new("Libya1").unwrap(),
                MapName::new("Brest").unwrap(),
            ],
        );
        p.max_clients = 6;
        p.coop_difficulty = Difficulty::VeryHard;
        p.coop_lives = 3;
        p.voice_chat = VoiceCodec::Gsm;
        p
    }

    fn lines(script: &StartScript) -> Vec<&str> {
        script.lines().iter().map(ConsoleLine::as_str).collect()
    }

    #[test]
    fn full_script_in_order() {
        let mut p = profile();
        p.password = Some(Password::new("join").unwrap());
        p.admin_pass = Some(Password::new("boss").unwrap());
        // Off Windows this server is OpenHD2's too, which would get them.
        p.knife_takedowns = HostOption::Server;
        p.simulation_fixes = HostOption::Server;
        p.climb_vehicles = HostOption::Server;
        p.check_tables = HostOption::Server;
        let script =
            build_start_script(GamePort::new(11001).unwrap(), ExeKind::SabreSquadron, &p).unwrap();
        assert_eq!(
            lines(&script),
            [
                "sessionname \"hd2sm test\"",
                "style cooperative",
                "mapname Libya1",
                "mapname Brest",
                "maxclients 6",
                "pointlimit 0",
                "roundlimit 5",
                "roundcount 3",
                "allowrespawn 0",
                "respawntime 10",
                "spawnprotection 5",
                "friendlyfire 1",
                "inversedamage 0",
                "warmup 10",
                "autoteambalance 1",
                "3rdpersonview 0",
                "fallingdmg 1",
                "port 11001",
                "domain internet",
                "password \"join\"",
                "adminpass \"boss\"",
                "allowvehicles 1",
                "maxping 0",
                "maxfreq 0",
                "maxinactivity 0",
                "voicechat gsm",
                "autorestart 0",
                "coopdifficulty 4",
                "cooplives 3",
                "allowcrosshair 1",
                "spawnonstart 0",
                "teamlives 1",
                "dedicated 1",
                "server",
            ]
        );
    }

    #[test]
    fn openhd2s_settings_go_only_to_its_server_and_only_when_set() {
        let mut p = profile();
        p.compass = HostOption::On;
        p.knife_takedowns = HostOption::Off;
        p.coop_disguise = HostOption::On;
        p.simulation_fixes = HostOption::Off;
        p.climb_vehicles = HostOption::Off;
        p.check_tables = HostOption::Off;
        let port = GamePort::new(11001).unwrap();
        let script = build_start_script(port, ExeKind::OpenHd2, &p).unwrap();
        let l = lines(&script);
        assert_eq!(
            l[l.len() - 9..],
            [
                "teamlives 1",
                "compass 1",
                "knifetakedowns 0",
                "coopdisguise 1",
                "simulationfixes 0",
                "climbvehicles 0",
                "checktables 0",
                "dedicated 1",
                "server"
            ]
        );
        // Off Windows every server that runs is OpenHD2's.
        let script = build_start_script(port, ExeKind::Hd2, &p).unwrap();
        assert_eq!(lines(&script).contains(&"compass 1"), !cfg!(windows));
    }

    #[test]
    fn a_new_profile_turns_on_what_openhd2_does() {
        let p = profile();
        let port = GamePort::new(11001).unwrap();
        let script = build_start_script(port, ExeKind::OpenHd2, &p).unwrap();
        let l = lines(&script);
        assert_eq!(
            l[l.len() - 7..],
            [
                "teamlives 1",
                "knifetakedowns 1",
                "simulationfixes 1",
                "climbvehicles 1",
                "checktables 1",
                "dedicated 1",
                "server"
            ]
        );
        if cfg!(windows) {
            let script = build_start_script(port, ExeKind::SabreSquadron, &p).unwrap();
            assert!(!lines(&script).contains(&"knifetakedowns 1"));
            assert!(!lines(&script).contains(&"simulationfixes 1"));
            assert!(!lines(&script).contains(&"climbvehicles 1"));
            assert!(!lines(&script).contains(&"checktables 1"));
        }
    }

    #[test]
    fn local_servers_get_their_port_before_the_domain() {
        let mut p = profile();
        p.domain = Domain::Local;
        let script =
            build_start_script(GamePort::new(12000).unwrap(), ExeKind::SabreSquadron, &p).unwrap();
        let l = lines(&script);
        let port = l.iter().position(|s| *s == "port 12000").unwrap();
        let domain = l.iter().position(|s| *s == "domain local").unwrap();
        assert!(port < domain);
    }

    #[test]
    fn unlimited_coop_lives_are_written_as_minus_one() {
        let mut p = profile();
        p.coop_lives = -1;
        let script =
            build_start_script(GamePort::new(11001).unwrap(), ExeKind::SabreSquadron, &p).unwrap();
        assert!(
            lines(&script).contains(&"cooplives -1"),
            "as the official launcher"
        );
        let parsed = parse_hosting_line("cooplives -1").unwrap();
        assert_eq!(parsed[0].args, [crate::console::Token::Number(-1)]);
    }

    #[test]
    fn unset_passwords_are_not_written() {
        let script = build_start_script(
            GamePort::new(11001).unwrap(),
            ExeKind::SabreSquadron,
            &profile(),
        )
        .unwrap();
        assert!(
            !lines(&script)
                .iter()
                .any(|s| s.starts_with("password") || s.starts_with("adminpass"))
        );
    }

    #[test]
    fn every_line_is_one_command_and_the_file_is_well_formed() {
        let script = build_start_script(
            GamePort::new(11001).unwrap(),
            ExeKind::SabreSquadron,
            &profile(),
        )
        .unwrap();
        for line in script.lines() {
            // `server` ends hosting-time parsing, but it is the last line anyway.
            assert_eq!(
                parse_hosting_line(line.as_str()).unwrap().len(),
                1,
                "{line:?}"
            );
        }
        let contents = script.file_contents();
        assert!(contents.starts_with("sessionname"));
        assert!(contents.ends_with(&format!("server{LINE_END}")));
        assert!(
            contents
                .lines()
                .all(|l| l.len() <= crate::console::MAX_SCRIPT_LINE_LEN)
        );
    }

    #[test]
    fn empty_rotation_is_refused() {
        let mut p = profile();
        p.rotation.clear();
        assert_eq!(
            build_start_script(GamePort::new(11001).unwrap(), ExeKind::SabreSquadron, &p),
            Err(ScriptError::EmptyRotation)
        );
    }

    #[test]
    fn launch_args_name_the_script() {
        assert_eq!(LAUNCH_ARGS.join(" "), "-cmd -exec hd2sm_start.txt");
    }
}
