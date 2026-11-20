//! Where a server stands in its map rotation, so a restart can pick up where it left off, and a map
//! the server crashed or hung on can be skipped.
//!
//! Positions are worked out from the map names the status query reports. A rotation may hold a map
//! more than once, so a new map is looked for from the position after the last one onward
//! ([`find_index`]). Names compare without regard to case.

use serde::{Deserialize, Serialize};

use crate::console::MapName;

/// The map a server was last on, and where it is in the rotation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotationPosition {
    pub map: String,
    pub index: usize,
    /// The server crashed, hung or failed to start on this map.
    #[serde(default)]
    pub trouble: bool,
}

/// The position of `map` in `rotation`, looking from `from` onward and wrapping round; `None` when the
/// rotation does not hold it (a map an admin loaded by hand).
pub fn find_index(rotation: &[MapName], map: &str, from: usize) -> Option<usize> {
    let len = rotation.len();
    (0..len)
        .map(|step| (from + step) % len)
        .find(|&i| rotation[i].as_str().eq_ignore_ascii_case(map))
}

/// Where a restarted server starts: the saved map, or the one after it when it had trouble there and
/// `skip_trouble` is on. A saved position that no longer fits the rotation (edited since) falls back to
/// the map's first place in it, else the start.
pub fn resume_index(rotation: &[MapName], saved: &RotationPosition, skip_trouble: bool) -> usize {
    let len = rotation.len();
    if len == 0 {
        return 0;
    }
    let found = match rotation.get(saved.index) {
        Some(map) if map.as_str().eq_ignore_ascii_case(&saved.map) => Some(saved.index),
        _ => find_index(rotation, &saved.map, 0),
    };
    match found {
        Some(index) if saved.trouble && skip_trouble => (index + 1) % len,
        Some(index) => index,
        None => 0,
    }
}

/// The rotation in the same order, beginning at `start`: the server hosts the first map it is given.
pub fn starting_at(rotation: &[MapName], start: usize) -> Vec<MapName> {
    if rotation.is_empty() {
        return Vec::new();
    }
    let start = start % rotation.len();
    rotation[start..]
        .iter()
        .chain(&rotation[..start])
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn maps(names: &[&str]) -> Vec<MapName> {
        names.iter().map(|n| MapName::new(*n).unwrap()).collect()
    }

    fn at(map: &str, index: usize, trouble: bool) -> RotationPosition {
        RotationPosition {
            map: map.to_owned(),
            index,
            trouble,
        }
    }

    #[test]
    fn positions_follow_the_rotation_through_repeats() {
        let rotation = maps(&["Alps3", "Brest", "Alps3", "Libya1"]);
        assert_eq!(find_index(&rotation, "alps3", 0), Some(0));
        assert_eq!(find_index(&rotation, "Alps3", 1), Some(2), "the next one");
        assert_eq!(find_index(&rotation, "Brest", 3), Some(1), "wraps round");
        assert_eq!(find_index(&rotation, "Castle", 0), None);
        assert_eq!(find_index(&[], "Alps3", 0), None);
    }

    #[test]
    fn where_a_restart_resumes() {
        let rotation = maps(&["Alps3", "Brest", "Alps3", "Libya1"]);
        assert_eq!(resume_index(&rotation, &at("Alps3", 2, false), true), 2);
        assert_eq!(
            resume_index(&rotation, &at("Alps3", 2, true), true),
            3,
            "skips it"
        );
        assert_eq!(resume_index(&rotation, &at("Alps3", 2, true), false), 2);
        assert_eq!(
            resume_index(&rotation, &at("Libya1", 3, true), true),
            0,
            "wraps round"
        );
        assert_eq!(
            resume_index(&rotation, &at("Brest", 3, false), true),
            1,
            "rotation edited: found by name"
        );
        assert_eq!(resume_index(&rotation, &at("Castle", 1, false), true), 0);
        assert_eq!(
            resume_index(&maps(&["Alps3"]), &at("Alps3", 0, true), true),
            0
        );
        assert_eq!(resume_index(&[], &at("Alps3", 0, false), true), 0);
    }

    #[test]
    fn the_rotation_from_a_map_on() {
        let rotation = maps(&["A", "B", "C"]);
        let names = |m: Vec<MapName>| m.iter().map(|m| m.as_str().to_owned()).collect::<Vec<_>>();
        assert_eq!(names(starting_at(&rotation, 0)), ["A", "B", "C"]);
        assert_eq!(names(starting_at(&rotation, 2)), ["C", "A", "B"]);
        assert_eq!(names(starting_at(&rotation, 4)), ["B", "C", "A"]);
        assert!(starting_at(&[], 1).is_empty());
    }
}
