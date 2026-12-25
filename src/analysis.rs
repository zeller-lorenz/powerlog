//! Compares every kind of event with the moments the person was asked to press.
//!
//! No event ID is assumed to be "the power button". Each source's events are grouped into
//! patterns (event ID, ID + one field value, ID + all field values) and each pattern is
//! scored against the test windows.

use std::collections::{HashMap, HashSet};

use crate::etw::Field;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Source {
    Etw,
    Hid,
    System,
}

/// More different values than this and a field is a counter or an ID, not a kind of event.
const MAX_VALUES: usize = 64;
/// More hits than this in a test of a few minutes can't be the button.
const MAX_HITS: usize = 5000;

#[derive(Default)]
pub struct Tally {
    hits: HashMap<(Source, String), Hits>,
    values: HashMap<(Source, String), HashSet<String>>,
    pub events: HashMap<Source, u64>,
}

struct Hits {
    group: String,
    times: Vec<i64>,
    too_many: bool,
}

impl Tally {
    pub fn add(&mut self, src: Source, base: &str, fields: &[Field], time: i64) {
        *self.events.entry(src).or_default() += 1;
        self.hit(src, base.to_string(), String::new(), time);
        let nums: Vec<&Field> = fields.iter().filter(|f| f.number).collect();
        for f in &nums {
            self.value(src, base, &f.name, format!("{}={}", f.name, f.value), time);
        }
        if (2..=4).contains(&nums.len()) {
            let all: Vec<String> = nums.iter().map(|f| format!("{}={}", f.name, f.value)).collect();
            self.value(src, base, "*", all.join(" "), time);
        }
    }

    fn value(&mut self, src: Source, base: &str, field: &str, text: String, time: i64) {
        let group = format!("{base}|{field}");
        let seen = self.values.entry((src, group.clone())).or_default();
        if seen.len() > MAX_VALUES {
            return;
        }
        seen.insert(text.clone());
        self.hit(src, format!("{base} {text}"), group, time);
    }

    fn hit(&mut self, src: Source, key: String, group: String, time: i64) {
        let h = self.hits.entry((src, key)).or_insert(Hits {
            group,
            times: Vec::new(),
            too_many: false,
        });
        if h.times.len() >= MAX_HITS {
            h.too_many = true;
        } else {
            h.times.push(time);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Single,
    Fast,
    Locked,
    Quiet,
}

#[derive(Clone)]
pub struct Window {
    pub phase: Phase,
    pub start: i64,
    pub end: i64,
    pub presses: u32,
}

#[derive(Clone, Default, Debug)]
pub struct Score {
    pub pattern: String,
    pub single: u32,
    pub fast: u32,
    pub locked: u32,
    pub detected: u32,
    pub false_alarms: u32,
    /// False alarms during the two minutes without a press.
    pub quiet: u32,
    /// `Some(k)`: k > 1 events for every press and none otherwise.
    pub per_press: Option<u32>,
    delay: i64,
}

impl Score {
    pub fn perfect(&self, expected: u32) -> bool {
        expected > 0 && self.detected == expected && self.false_alarms == 0
    }
    /// Whether the pattern follows the presses more than it fires on its own.
    pub fn useful(&self) -> bool {
        self.detected > self.false_alarms || self.per_press.is_some()
    }
}

fn score(pattern: &str, times: &[i64], windows: &[Window], from: i64, to: i64) -> Score {
    let mut s = Score { pattern: pattern.to_string(), ..Default::default() };
    let mut count = vec![0u32; windows.len()];
    let (mut delay, mut delays) = (0i64, 0i64);
    for &t in times.iter().filter(|&&t| t >= from && t < to) {
        match windows.iter().position(|w| t >= w.start && t < w.end) {
            Some(i) => {
                count[i] += 1;
                delay += t - windows[i].start;
                delays += 1;
            }
            None => s.false_alarms += 1,
        }
    }
    s.delay = if delays > 0 { delay / delays } else { i64::MAX };
    let mut ratio: Option<u32> = None;
    let mut uniform = s.false_alarms == 0;
    for (w, &c) in windows.iter().zip(&count) {
        let ok = c.min(w.presses);
        s.detected += ok;
        s.false_alarms += c - ok;
        match w.phase {
            Phase::Single => s.single += ok,
            Phase::Fast => s.fast += ok,
            Phase::Locked => s.locked += ok,
            Phase::Quiet => s.quiet += c,
        }
        if w.presses == 0 {
            uniform &= c == 0;
        } else {
            let k = c / w.presses;
            uniform &= c % w.presses == 0 && k > 1 && *ratio.get_or_insert(k) == k;
        }
    }
    s.per_press = if uniform { ratio } else { None };
    s
}

/// All patterns of a source, best first.
pub fn rank(t: &Tally, src: Source, windows: &[Window], from: i64, to: i64) -> Vec<Score> {
    let expected: u32 = windows.iter().map(|w| w.presses).sum();
    let mut v: Vec<Score> = t
        .hits
        .iter()
        .filter(|((s, _), h)| {
            *s == src
                && !h.too_many
                && t.values.get(&(src, h.group.clone())).map_or(true, |v| v.len() <= MAX_VALUES)
        })
        .map(|((_, k), h)| score(k, &h.times, windows, from, to))
        .filter(|s| s.detected + s.false_alarms > 0)
        .collect();
    v.sort_by_key(|s| {
        (
            !s.perfect(expected),
            s.per_press.is_none(),
            s.false_alarms as i64 - s.detected as i64,
            s.delay, // the earliest signal is closest to the hardware
            s.pattern.len(),
            s.pattern.clone(),
        )
    });
    v
}

/// These tests check the counting arithmetic with made-up times. They say nothing about
/// whether this PC reports its power button.
#[cfg(test)]
mod tests {
    use super::*;

    fn windows() -> Vec<Window> {
        let w = |phase, start, end, presses| Window { phase, start, end, presses };
        vec![
            w(Phase::Single, 0, 10, 1),
            w(Phase::Single, 10, 20, 1),
            w(Phase::Fast, 30, 40, 3),
            w(Phase::Locked, 50, 60, 3),
            w(Phase::Quiet, 70, 90, 0),
        ]
    }

    #[test]
    fn exact_hits_are_perfect() {
        let s = score("x", &[1, 11, 31, 32, 33, 51, 52, 53], &windows(), 0, 100);
        assert!(s.perfect(8));
        assert_eq!((s.single, s.fast, s.locked, s.quiet), (2, 3, 3, 0));
    }

    #[test]
    fn misses_and_false_alarms_do_not_cancel_out() {
        // second single press missed, one extra in the first window, one while quiet, one between
        let s = score("x", &[1, 2, 25, 31, 32, 33, 51, 52, 53, 75], &windows(), 0, 100);
        assert_eq!((s.detected, s.false_alarms, s.quiet), (7, 3, 1));
        assert!(!s.perfect(8));
    }

    #[test]
    fn doubled_signal_is_named_but_not_perfect() {
        let t: Vec<i64> = [1, 11, 31, 32, 33, 51, 52, 53].iter().flat_map(|&t| [t, t]).collect();
        let s = score("x", &t, &windows(), 0, 100);
        assert_eq!(s.per_press, Some(2));
        assert!(!s.perfect(8));
    }

    #[test]
    fn constant_noise_is_not_useful() {
        let t: Vec<i64> = (0..100).collect();
        let s = score("x", &t, &windows(), 0, 100);
        assert!(!s.useful() && !s.perfect(8));
    }

    #[test]
    fn events_outside_the_test_are_ignored() {
        let s = score("x", &[-5, 1, 11, 31, 32, 33, 51, 52, 53, 200], &windows(), 0, 100);
        assert!(s.perfect(8));
    }

    #[test]
    fn field_value_separates_signal_from_noise() {
        let f = |v: &str| [Field { name: "A".into(), value: v.into(), number: true }];
        let mut t = Tally::default();
        for x in 0..100 {
            t.add(Source::Etw, "ID 1", &f("1"), x);
        }
        for x in [1, 11, 31, 32, 33, 51, 52, 53] {
            t.add(Source::Etw, "ID 1", &f("2"), x);
        }
        let r = rank(&t, Source::Etw, &windows(), 0, 100);
        assert_eq!(r[0].pattern, "ID 1 A=2");
        assert!(r[0].perfect(8) && !r[1].perfect(8));
    }
}
