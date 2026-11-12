//! Metric points and their rollups (`docs/02-plan.md` §5.5).
//!
//! A series (the host, or one server) gets a point every few seconds: named values such as `cpu` or
//! `players`. The last hour of points is kept in memory for live charts. Points are also summed into
//! one-minute and quarter-hour buckets; when a point falls into the next bucket, the finished one comes
//! out as a [`Rollup`] (average and maximum of each value) for the store. A value missing from a point
//! (a server's players while it is down) is averaged over the points that have it.

use std::collections::{BTreeMap, VecDeque};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

/// Values of one point, by name.
pub type Values = BTreeMap<String, f64>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub at: Timestamp,
    pub values: Values,
}

/// Average and maximum over a bucket; stored and sent as `[avg, max]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(from = "[f64; 2]", into = "[f64; 2]")]
pub struct Stat {
    pub avg: f64,
    pub max: f64,
}

impl From<[f64; 2]> for Stat {
    fn from([avg, max]: [f64; 2]) -> Self {
        Self { avg, max }
    }
}

impl From<Stat> for [f64; 2] {
    fn from(stat: Stat) -> Self {
        [stat.avg, stat.max]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Minute,
    QuarterHour,
}

impl Resolution {
    pub const ALL: [Resolution; 2] = [Self::Minute, Self::QuarterHour];

    pub fn seconds(self) -> i64 {
        match self {
            Self::Minute => 60,
            Self::QuarterHour => 900,
        }
    }

    /// The start of the bucket `at` falls in.
    pub fn bucket_start(self, at: Timestamp) -> Timestamp {
        let seconds = at.as_second();
        Timestamp::from_second(seconds - seconds.rem_euclid(self.seconds())).unwrap_or(at)
    }
}

/// A finished bucket of a series.
#[derive(Debug, Clone, PartialEq)]
pub struct Rollup {
    pub resolution: Resolution,
    pub start: Timestamp,
    pub values: BTreeMap<String, Stat>,
}

#[derive(Debug, Clone)]
struct Bucket {
    resolution: Resolution,
    start: Option<Timestamp>,
    /// Sum, maximum and count of each value.
    sums: BTreeMap<String, (f64, f64, u32)>,
}

impl Bucket {
    fn new(resolution: Resolution) -> Self {
        Self {
            resolution,
            start: None,
            sums: BTreeMap::new(),
        }
    }

    /// The finished bucket, if it has anything.
    fn take(&mut self) -> Option<Rollup> {
        let start = self.start.take()?;
        let sums = std::mem::take(&mut self.sums);
        if sums.is_empty() {
            return None;
        }
        Some(Rollup {
            resolution: self.resolution,
            start,
            values: sums
                .into_iter()
                .map(|(name, (sum, max, count))| {
                    (
                        name,
                        Stat {
                            avg: sum / f64::from(count.max(1)),
                            max,
                        },
                    )
                })
                .collect(),
        })
    }

    fn add(&mut self, point: &Point) -> Option<Rollup> {
        let start = self.resolution.bucket_start(point.at);
        let finished = match self.start {
            Some(current) if current != start => self.take(),
            _ => None,
        };
        self.start = Some(start);
        for (name, value) in &point.values {
            if !value.is_finite() {
                continue;
            }
            let entry = self.sums.entry(name.clone()).or_insert((0.0, f64::MIN, 0));
            entry.0 += value;
            entry.1 = entry.1.max(*value);
            entry.2 += 1;
        }
        finished
    }
}

/// One series: recent points and the buckets being filled.
#[derive(Debug, Clone)]
pub struct Series {
    keep: SignedDuration,
    recent: VecDeque<Point>,
    buckets: [Bucket; 2],
}

impl Series {
    /// Keeps `keep` of recent points (the plan: one hour).
    pub fn new(keep: SignedDuration) -> Self {
        Self {
            keep,
            recent: VecDeque::new(),
            buckets: Resolution::ALL.map(Bucket::new),
        }
    }

    /// Adds a point; returns the buckets it closed.
    pub fn push(&mut self, point: Point) -> Vec<Rollup> {
        let finished = self
            .buckets
            .iter_mut()
            .filter_map(|bucket| bucket.add(&point))
            .collect();
        let horizon = point.at.checked_sub(self.keep).unwrap_or(point.at);
        while self.recent.front().is_some_and(|p| p.at < horizon) {
            self.recent.pop_front();
        }
        self.recent.push_back(point);
        finished
    }

    /// Recent points from `since` on, oldest first.
    pub fn since(&self, since: Timestamp) -> Vec<Point> {
        self.recent
            .iter()
            .filter(|p| p.at >= since)
            .cloned()
            .collect()
    }

    pub fn latest(&self) -> Option<&Point> {
        self.recent.back()
    }

    /// The buckets being filled, as they are (on shutdown).
    pub fn flush(&mut self) -> Vec<Rollup> {
        self.buckets.iter_mut().filter_map(Bucket::take).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + seconds).unwrap()
    }

    fn point(seconds: i64, values: &[(&str, f64)]) -> Point {
        Point {
            at: at(seconds),
            values: values.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect(),
        }
    }

    #[test]
    fn buckets_roll_up_when_the_next_one_starts() {
        assert_eq!(Resolution::Minute.bucket_start(at(61)), at(60));
        assert_eq!(Resolution::QuarterHour.bucket_start(at(899)), at(0));
        let mut series = Series::new(SignedDuration::from_hours(1));
        assert!(
            series
                .push(point(0, &[("cpu", 10.0), ("players", 2.0)]))
                .is_empty()
        );
        assert!(series.push(point(30, &[("cpu", 30.0)])).is_empty());
        let rollups = series.push(point(60, &[("cpu", 50.0)]));
        assert_eq!(rollups.len(), 1);
        let minute = &rollups[0];
        assert_eq!(
            (minute.resolution, minute.start),
            (Resolution::Minute, at(0))
        );
        assert_eq!(
            minute.values["cpu"],
            Stat {
                avg: 20.0,
                max: 30.0
            }
        );
        assert_eq!(
            minute.values["players"],
            Stat { avg: 2.0, max: 2.0 },
            "over the points that have it"
        );
        let later = series.push(point(900, &[("cpu", 0.0)]));
        let resolutions: Vec<Resolution> = later.iter().map(|r| r.resolution).collect();
        assert_eq!(resolutions, [Resolution::Minute, Resolution::QuarterHour]);
        assert_eq!(later[1].values["cpu"].avg, 30.0);
        let flushed = series.flush();
        assert_eq!(flushed.len(), 2);
        assert!(series.flush().is_empty());
        assert_eq!(
            serde_json::to_string(&Stat { avg: 1.5, max: 2.0 }).unwrap(),
            "[1.5,2.0]"
        );
    }

    #[test]
    fn recent_points_cover_the_last_hour() {
        let mut series = Series::new(SignedDuration::from_hours(1));
        for i in 0..800 {
            series.push(point(i * 5, &[("cpu", i as f64)]));
        }
        let all = series.since(at(0));
        assert_eq!(all.first().unwrap().at, at(799 * 5 - 3600));
        assert_eq!(all.len(), 721);
        assert_eq!(series.latest().unwrap().values["cpu"], 799.0);
        assert_eq!(series.since(at(799 * 5 - 10)).len(), 3);
        let mut odd = Series::new(SignedDuration::from_hours(1));
        odd.push(point(0, &[("cpu", f64::NAN)]));
        assert!(odd.flush().is_empty(), "non-finite values are dropped");
    }
}
