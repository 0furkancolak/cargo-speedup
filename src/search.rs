//! Decides which settings to keep. Knows nothing about Cargo, so it is testable.

use crate::candidates::Candidate;
use crate::cli::Goal;
use anyhow::Result;

#[derive(Clone, Debug)]
pub struct Sample {
    /// Seconds for one build from scratch.
    pub cold: f64,
    /// Seconds for each rebuild after an edit.
    pub edits: Vec<f64>,
    /// Seconds the current settings took for the same edits, timed in turns.
    /// Machines speed up and slow down over minutes; the ratio does not.
    pub base: Vec<f64>,
}

pub fn median(v: &[f64]) -> f64 {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    let mid = v.len() / 2;
    match v.len() {
        0 => f64::NAN,
        n if n % 2 == 0 => (v[mid - 1] + v[mid]) / 2.0,
        _ => v[mid],
    }
}

impl Sample {
    pub fn edit(&self) -> f64 {
        median(&self.edits)
    }
    fn ratios(&self) -> Vec<f64> {
        self.edits
            .iter()
            .zip(&self.base)
            .map(|(e, b)| e / b)
            .collect()
    }
    /// Edit time relative to the current settings; below 1 is faster.
    pub fn ratio(&self) -> f64 {
        median(&self.ratios())
    }
    pub fn score(&self, goal: Goal) -> f64 {
        match goal {
            Goal::Edit => self.ratio(),
            Goal::Cold => self.cold,
        }
    }
}

/// Percent of time saved going from `old` to `new`.
pub fn gain(old: f64, new: f64) -> f64 {
    (old - new) / old * 100.0
}

#[derive(Clone, Copy)]
pub struct Rules {
    pub goal: Goal,
    pub min_gain: f64,
}

/// A better edit time may cost this much clean-build time, and vice versa.
const MAX_REGRESSION: f64 = 20.0;

impl Rules {
    pub fn is_better(&self, old: &Sample, new: &Sample) -> bool {
        let (a, b) = (old.score(self.goal), new.score(self.goal));
        // One lucky run must not decide: at least 4 in 5 have to be faster.
        let consistent = match self.goal {
            Goal::Edit => {
                let faster = new.ratios().iter().filter(|r| **r < a).count();
                faster * 5 >= new.edits.len() * 4
            }
            Goal::Cold => true,
        };
        let other = match self.goal {
            Goal::Edit => gain(old.cold, new.cold),
            Goal::Cold => gain(old.ratio(), new.ratio()),
        };
        consistent && gain(a, b) >= self.min_gain && other >= -MAX_REGRESSION
    }

    /// Winners worth combining, best first, at most one per group.
    pub fn shortlist(&self, base: &Sample, tried: &[(Candidate, Sample)]) -> Vec<Candidate> {
        let score = |s: &Sample| s.score(self.goal);
        let winners: Vec<_> = tried
            .iter()
            .filter(|(_, s)| self.is_better(base, s))
            .collect();
        let mut picked: Vec<&(Candidate, Sample)> = Vec::new();
        for (c, s) in &winners {
            // Prefer the smallest tradeoff unless a later one is clearly faster.
            let beaten = winners.iter().any(|(c2, s2)| {
                c2.group == c.group && c2.id != c.id && gain(score(s), score(s2)) >= 10.0
            });
            if !beaten && !picked.iter().any(|(p, _)| p.group == c.group) {
                picked.push(tried.iter().find(|(t, _)| t.id == c.id).unwrap());
            }
        }
        picked.sort_by(|a, b| score(&a.1).total_cmp(&score(&b.1)));
        picked.into_iter().map(|(c, _)| c.clone()).collect()
    }

    /// Start from the best winner and add others only while they still help.
    pub fn combine(
        &self,
        base: &Sample,
        tried: &[(Candidate, Sample)],
        mut measure: impl FnMut(&[Candidate]) -> Result<Option<Sample>>,
    ) -> Result<Vec<Candidate>> {
        let mut rest = self.shortlist(base, tried).into_iter();
        let Some(first) = rest.next() else {
            return Ok(vec![]);
        };
        let mut best = tried
            .iter()
            .find(|(c, _)| c.id == first.id)
            .unwrap()
            .1
            .clone();
        let mut chosen = vec![first];
        for next in rest {
            let clash = chosen
                .iter()
                .any(|c| c.conflicts.contains(&next.id) || next.conflicts.contains(&c.id));
            if clash {
                continue;
            }
            let mut attempt = chosen.clone();
            attempt.push(next);
            if let Some(s) = measure(&attempt)?
                && self.is_better(&best, &s)
            {
                best = s;
                chosen = attempt;
            }
        }
        Ok(chosen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: Rules = Rules {
        goal: Goal::Edit,
        min_gain: 5.0,
    };

    fn cand(
        id: &'static str,
        group: &'static str,
        conflicts: &'static [&'static str],
    ) -> Candidate {
        Candidate {
            id,
            group,
            conflicts,
            tradeoff: "",
            settings: vec![],
        }
    }
    fn sample(cold: f64, edit: f64) -> Sample {
        Sample {
            cold,
            edits: vec![edit * 0.99, edit, edit * 1.01],
            base: vec![1.0; 3],
        }
    }
    fn ids(c: &[Candidate]) -> Vec<&str> {
        c.iter().map(|c| c.id).collect()
    }

    #[test]
    fn inconsistent_runs_are_not_a_gain() {
        let old = sample(10.0, 1.0);
        let new = Sample {
            cold: 10.0,
            edits: vec![0.8, 1.1, 0.8, 1.2, 0.8],
            base: vec![1.0; 5],
        };
        assert!(!RULES.is_better(&old, &new));
        assert!(RULES.is_better(&old, &sample(10.0, 0.8)));
    }

    #[test]
    fn a_machine_that_slows_down_does_not_hide_or_fake_a_gain() {
        let old = sample(10.0, 1.0);
        let base = vec![1.0, 1.5, 2.0];
        let faster = Sample {
            cold: 10.0,
            edits: vec![0.8, 1.2, 1.6],
            base: base.clone(),
        };
        let same = Sample {
            cold: 10.0,
            edits: base.clone(),
            base,
        };
        assert!(RULES.is_better(&old, &faster));
        assert!(!RULES.is_better(&old, &same));
    }

    #[test]
    fn a_much_slower_clean_build_is_refused() {
        assert!(!RULES.is_better(&sample(10.0, 1.0), &sample(13.0, 0.5)));
    }

    #[test]
    fn prefers_the_smaller_tradeoff_when_close() {
        let a = cand("mild", "debug", &[]);
        let b = cand("harsh", "debug", &[]);
        let base = sample(10.0, 1.0);
        let close = [
            (a.clone(), sample(9.0, 0.62)),
            (b.clone(), sample(9.0, 0.60)),
        ];
        assert_eq!(ids(&RULES.shortlist(&base, &close)), ["mild"]);
        let far = [(a, sample(9.0, 0.8)), (b, sample(9.0, 0.4))];
        assert_eq!(ids(&RULES.shortlist(&base, &far)), ["harsh"]);
    }

    #[test]
    fn combining_drops_what_adds_nothing_and_skips_conflicts() {
        let tried = [
            (cand("a", "a", &[]), sample(10.0, 0.5)),
            (cand("b", "b", &[]), sample(10.0, 0.6)),
            (cand("c", "c", &[]), sample(10.0, 0.7)),
            (cand("d", "d", &["a"]), sample(10.0, 0.8)),
            (cand("slow", "e", &[]), sample(10.0, 1.2)),
        ];
        let mut asked = vec![];
        let chosen = RULES
            .combine(&sample(10.0, 1.0), &tried, |set| {
                asked.push(ids(set).join("+"));
                Ok(Some(sample(
                    10.0,
                    if set.last().unwrap().id == "c" {
                        0.3
                    } else {
                        0.5
                    },
                )))
            })
            .unwrap();
        assert_eq!(asked, ["a+b", "a+c"]);
        assert_eq!(ids(&chosen), ["a", "c"]);
    }
}
