//! Which profile changes can be typed into a running server and which need a restart
//! (`docs/02-plan.md` §6.2, ServerManager's behaviour in `docs/01-reference-analysis.md` §1.6).
//!
//! Differences from ServerManager:
//!
//! - `domain` needs a restart until spike S6 shows the change reaches an already hosted session.
//! - Removing a password needs a restart: typing an empty `password ""` would still mark the session as
//!   password protected, and an empty admin password is never sent.
//! - Map rotation changes need a restart for now; `mapname`/`removemap` may make them hot after S6.

use crate::console::{ConsoleCmd, Password};
use crate::model::{ExeKind, Profile, ProfileField};

/// The effect of replacing one profile with another on a running server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileDiff {
    /// Commands that apply the change immediately, with the field each one comes from.
    pub hot: Vec<(ProfileField, ConsoleCmd)>,
    /// Changes the server only picks up when it restarts.
    pub restart_required: Vec<ProfileField>,
    /// Changes that only matter to hd2sm (the profile's name).
    pub manager_only: Vec<ProfileField>,
}

impl ProfileDiff {
    pub fn is_empty(&self) -> bool {
        self.hot.is_empty() && self.restart_required.is_empty() && self.manager_only.is_empty()
    }

    pub fn needs_restart(&self) -> bool {
        !self.restart_required.is_empty()
    }
}

/// Whether OpenHD2's server takes the setting while it hosts. The others are fixed at its start.
fn openhd2_hot(field: ProfileField) -> bool {
    matches!(
        field,
        ProfileField::Compass | ProfileField::ClimbVehicles | ProfileField::CheckTables
    )
}

/// Compares two versions of the profile a server is running. If a restart is required and the admin
/// restarts, the `hot` commands are not needed: the new start script carries everything.
///
/// OpenHD2's own settings mean nothing to an official server (`exe`): there they only change in hd2sm.
pub fn diff_profiles(exe: ExeKind, old: &Profile, new: &Profile) -> ProfileDiff {
    let mut diff = ProfileDiff::default();

    if old.name != new.name {
        diff.manager_only.push(ProfileField::Name);
    }
    if old.whitelist_only != new.whitelist_only {
        diff.manager_only.push(ProfileField::WhitelistOnly);
    }
    if old.clan != new.clan {
        diff.manager_only.push(ProfileField::ClanMode);
    }

    let restart_fields = [
        (
            ProfileField::SessionName,
            old.session_name != new.session_name,
        ),
        (ProfileField::Domain, old.domain != new.domain),
        (ProfileField::Style, old.style != new.style),
        (ProfileField::VoiceChat, old.voice_chat != new.voice_chat),
        (ProfileField::Rotation, old.rotation != new.rotation),
        (
            ProfileField::SkipCdKeyCheck,
            old.skip_cdkey_check != new.skip_cdkey_check,
        ),
    ];
    diff.restart_required.extend(
        restart_fields
            .into_iter()
            .filter(|(_, changed)| *changed)
            .map(|(field, _)| field),
    );

    for ((field, setting, old_value), (_, _, new_value)) in old
        .numeric_settings()
        .into_iter()
        .zip(new.numeric_settings())
    {
        if old_value != new_value {
            diff.hot.push((field, ConsoleCmd::Set(setting, new_value)));
        }
    }

    for ((field, setting, old_option), (_, _, new_option)) in old
        .openhd2_settings()
        .into_iter()
        .zip(new.openhd2_settings())
    {
        if old_option == new_option {
            continue;
        }
        if !exe.is_openhd2() {
            diff.manager_only.push(field);
            continue;
        }
        match new_option.console_value() {
            Some(value) if openhd2_hot(field) => {
                diff.hot.push((field, ConsoleCmd::Set(setting, value)));
            }
            // No command gives a setting back to the server's ini file.
            _ => diff.restart_required.push(field),
        }
    }

    secret_change(
        &mut diff,
        ProfileField::Password,
        &old.password,
        &new.password,
        ConsoleCmd::Password,
    );
    secret_change(
        &mut diff,
        ProfileField::AdminPass,
        &old.admin_pass,
        &new.admin_pass,
        ConsoleCmd::AdminPass,
    );

    diff
}

fn secret_change(
    diff: &mut ProfileDiff,
    field: ProfileField,
    old: &Option<Password>,
    new: &Option<Password>,
    command: fn(Password) -> ConsoleCmd,
) {
    match (old, new) {
        (old, Some(new)) if old.as_ref() != Some(new) => {
            diff.hot.push((field, command(new.clone())))
        }
        (Some(_), None) => diff.restart_required.push(field),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::{MapName, SessionName};
    use crate::model::{Difficulty, Domain, HostOption, Style};
    use crate::rules::NumericSetting;

    fn profile() -> Profile {
        Profile::new(
            "Main",
            SessionName::new("Test").unwrap(),
            Style::Objectives,
            vec![MapName::new("Alps3").unwrap()],
        )
    }

    fn lines(diff: &ProfileDiff) -> Vec<String> {
        diff.hot
            .iter()
            .map(|(_, c)| c.to_line().as_str().to_owned())
            .collect()
    }

    #[test]
    fn identical_profiles_have_no_diff() {
        assert!(diff_profiles(ExeKind::SabreSquadron, &profile(), &profile()).is_empty());
    }

    #[test]
    fn rules_are_hot() {
        let old = profile();
        let mut new = profile();
        new.max_clients = 16;
        new.friendly_fire = false;
        new.coop_difficulty = Difficulty::Easy;
        new.max_inactivity = 300;
        let diff = diff_profiles(ExeKind::SabreSquadron, &old, &new);
        assert!(!diff.needs_restart());
        assert_eq!(
            lines(&diff),
            [
                "maxclients 16",
                "friendlyfire 0",
                "coopdifficulty 1",
                "maxinactivity 300"
            ]
        );
        assert_eq!(
            diff.hot[0],
            (
                ProfileField::MaxClients,
                ConsoleCmd::Set(NumericSetting::MaxClients, 16)
            )
        );
    }

    #[test]
    fn hosting_settings_need_a_restart() {
        let old = profile();
        let mut new = profile();
        new.name = "Renamed".into();
        new.session_name = SessionName::new("Other").unwrap();
        new.domain = Domain::Local;
        new.style = Style::Deathmatch;
        new.rotation.push(MapName::new("Africa1").unwrap());
        new.skip_cdkey_check = !old.skip_cdkey_check;
        let diff = diff_profiles(ExeKind::SabreSquadron, &old, &new);
        assert_eq!(diff.manager_only, [ProfileField::Name]);
        assert_eq!(
            diff.restart_required,
            [
                ProfileField::SessionName,
                ProfileField::Domain,
                ProfileField::Style,
                ProfileField::Rotation,
                ProfileField::SkipCdKeyCheck
            ]
        );
        assert!(diff.hot.is_empty());
    }

    #[test]
    fn of_openhd2s_settings_only_the_compass_climbing_and_the_check_are_hot() {
        let old = profile();
        let mut new = profile();
        new.compass = HostOption::On;
        new.knife_takedowns = HostOption::Off;
        new.carry_bodies = HostOption::Off;
        new.simulation_fixes = HostOption::Off;
        new.climb_vehicles = HostOption::Off;
        new.check_tables = HostOption::Off;
        let diff = diff_profiles(ExeKind::OpenHd2, &old, &new);
        assert_eq!(
            lines(&diff),
            ["compass 1", "climbvehicles 0", "checktables 0"]
        );
        assert_eq!(
            diff.restart_required,
            [
                ProfileField::KnifeTakedowns,
                ProfileField::CarryBodies,
                ProfileField::SimulationFixes
            ]
        );

        let back = diff_profiles(ExeKind::OpenHd2, &new, &old);
        // The compass goes back to the ini file's value, which is not known.
        assert_eq!(lines(&back), ["climbvehicles 1", "checktables 1"]);
        assert!(back.restart_required.contains(&ProfileField::Compass));

        if cfg!(windows) {
            let official = diff_profiles(ExeKind::SabreSquadron, &old, &new);
            assert!(official.hot.is_empty() && !official.needs_restart());
            assert_eq!(official.manager_only.len(), 6);
        }
    }

    #[test]
    fn passwords_set_or_changed_are_hot_but_removal_needs_a_restart() {
        let mut old = profile();
        let mut new = profile();
        new.password = Some(Password::new("join").unwrap());
        new.admin_pass = Some(Password::new("boss").unwrap());
        let diff = diff_profiles(ExeKind::SabreSquadron, &old, &new);
        assert_eq!(lines(&diff), ["password \"join\"", "adminpass \"boss\""]);

        old.password = new.password.clone();
        old.admin_pass = Some(Password::new("old boss").unwrap());
        new.password = None;
        let diff = diff_profiles(ExeKind::SabreSquadron, &old, &new);
        assert_eq!(lines(&diff), ["adminpass \"boss\""]);
        assert_eq!(diff.restart_required, [ProfileField::Password]);
    }
}
