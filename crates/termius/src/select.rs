//! Which database-and-key pairings become import sources. The reasoning
//! behind each rule is spelled out in termiusImport.js (`isBetterAttempt`,
//! `selectSources`); in short: opening something beats opening nothing,
//! within one database the key that opens most wins, between keys the
//! keychain order only picks the default, and between copies of one
//! account the record stamps, then ids, then reach decide. File times never
//! do.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use crate::records::TermiusRecord;

/// One database read with one key.
#[derive(Debug, Clone)]
pub struct Attempt {
    pub score: usize,
    pub records: Vec<TermiusRecord>,
    pub record_time: f64,
    pub highest_id: f64,
    pub key_index: usize,
    pub service: String,
    pub dir: PathBuf,
}

pub fn is_better_attempt(best: Option<&Attempt>, attempt: &Attempt) -> bool {
    let Some(best) = best else {
        return true;
    };
    if (attempt.score > 0) != (best.score > 0) {
        return attempt.score > 0;
    }
    if attempt.dir == best.dir {
        if attempt.score != best.score {
            return attempt.score > best.score;
        }
        return attempt.records.len() > best.records.len();
    }
    if attempt.key_index != best.key_index {
        return attempt.key_index < best.key_index;
    }
    if attempt.record_time != best.record_time {
        return attempt.record_time > best.record_time;
    }
    if attempt.highest_id != best.highest_id {
        return attempt.highest_id > best.highest_id;
    }
    if attempt.score != best.score {
        return attempt.score > best.score;
    }
    attempt.records.len() > best.records.len()
}

/// Indexes into `attempts` of the accounts worth offering, the default
/// first. A key claims a database only where no other key opens it better;
/// each key then collapses to its best claimed pairing.
pub fn select_sources(attempts: &[Attempt]) -> Vec<usize> {
    let mut top_score: HashMap<&PathBuf, usize> = HashMap::new();
    for attempt in attempts {
        let top = top_score.entry(&attempt.dir).or_insert(attempt.score);
        *top = (*top).max(attempt.score);
    }
    let claimed: Vec<usize> = (0..attempts.len())
        .filter(|&i| attempts[i].score == top_score[&attempts[i].dir])
        .collect();

    let Some(best) = best_of(attempts, claimed.iter().copied()) else {
        return Vec::new();
    };
    let mut best_by_key: BTreeMap<usize, usize> = BTreeMap::new();
    for &i in &claimed {
        let prior = best_by_key
            .get(&attempts[i].key_index)
            .map(|&p| &attempts[p]);
        if is_better_attempt(prior, &attempts[i]) {
            best_by_key.insert(attempts[i].key_index, i);
        }
    }

    let mut sources = vec![best];
    for &i in best_by_key.values() {
        if i != best && attempts[i].score > 0 && attempts[i].dir != attempts[best].dir {
            sources.push(i);
        }
    }
    sources
}

fn best_of(attempts: &[Attempt], indexes: impl Iterator<Item = usize>) -> Option<usize> {
    let mut best: Option<usize> = None;
    for i in indexes {
        if is_better_attempt(best.map(|b| &attempts[b]), &attempts[i]) {
            best = Some(i);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::records::Id;
    use crate::v8::Fields;
    use indexmap::IndexMap;

    fn attempt(score: usize, records: usize, time: f64, id: f64, key: usize, dir: &str) -> Attempt {
        let record = TermiusRecord {
            db_name: "hosts".into(),
            termius_id: Id(1.0),
            foreign_keys: IndexMap::new(),
            decrypted: Fields::new(),
        };
        Attempt {
            score,
            records: vec![record; records],
            record_time: time,
            highest_id: id,
            key_index: key,
            service: "termius-app".into(),
            dir: PathBuf::from(dir),
        }
    }

    fn better(best: &Attempt, attempt: &Attempt) -> bool {
        is_better_attempt(Some(best), attempt)
    }

    #[test]
    fn within_one_database_the_key_that_opens_most_wins() {
        let stale = attempt(1, 4, 5000.0, 500.0, 1, "/install/db");
        let live = attempt(12, 2, 5000.0, 500.0, 0, "/install/db");
        assert!(is_better_attempt(None, &stale));
        assert!(better(&stale, &live));
        assert!(!better(&live, &stale));

        let stray_current = attempt(1, 3, 5000.0, 500.0, 0, "/install/db");
        let fits_legacy = attempt(12, 2, 5000.0, 500.0, 1, "/install/db");
        assert!(better(&stray_current, &fits_legacy));
        assert!(!better(&fits_legacy, &stray_current));

        let fewer = attempt(4, 2, 5000.0, 500.0, 0, "/install/db");
        let more = attempt(4, 3, 5000.0, 500.0, 1, "/install/db");
        assert!(better(&fewer, &more));
        assert!(!better(&more, &fewer));
    }

    #[test]
    fn between_copies_of_one_account_age_then_ids_then_reach_decide() {
        let stale = attempt(90, 30, 1000.0, 900.0, 0, "/old/db");
        let current = attempt(6, 2, 2000.0, 10.0, 0, "/new/db");
        assert!(better(&stale, &current));
        assert!(!better(&current, &stale));

        let restored = attempt(40, 20, 0.0, 120.0, 0, "/restored/db");
        let synced = attempt(8, 2, 0.0, 8800.0, 0, "/live/db");
        assert!(better(&restored, &synced));
        assert!(!better(&synced, &restored));

        let thinner = attempt(4, 2, 7000.0, 7.0, 0, "/restored/db");
        let fuller = attempt(9, 2, 7000.0, 7.0, 0, "/live/db");
        assert!(better(&thinner, &fuller));
        assert!(!better(&fuller, &thinner));

        let first = attempt(4, 2, 7000.0, 7.0, 0, "/a");
        let second = attempt(4, 2, 7000.0, 7.0, 0, "/b");
        assert!(!better(&first, &second), "an exact tie keeps the first");
    }

    #[test]
    fn between_accounts_only_the_keychain_order_decides() {
        let stale_account = attempt(90, 30, 0.0, 90_000.0, 1, "/old/db");
        let current_account = attempt(6, 2, 0.0, 12.0, 0, "/new/db");
        assert!(better(&stale_account, &current_account));
        assert!(!better(&current_account, &stale_account));

        let signed_out = attempt(90, 30, 9000.0, 90_000.0, 1, "/old/db");
        let active = attempt(6, 2, 1000.0, 12.0, 0, "/new/db");
        assert!(better(&signed_out, &active));
        assert!(!better(&active, &signed_out));
    }

    #[test]
    fn a_database_no_key_opens_never_displaces_one_that_opened() {
        let opened = attempt(3, 2, 1000.0, 10.0, 1, "/a");
        let shut = attempt(0, 50, 9000.0, 9000.0, 0, "/b");
        assert!(!better(&opened, &shut));
        assert!(better(&shut, &opened));
    }

    fn two_accounts(current_key: usize, stale_key: usize) -> Vec<Attempt> {
        vec![
            attempt(6, 2, 1000.0, 12.0, current_key, "/new/db"),
            attempt(90, 30, 9000.0, 90_000.0, stale_key, "/old/db"),
            attempt(1, 30, 9000.0, 90_000.0, current_key, "/old/db"),
            attempt(0, 2, 1000.0, 12.0, stale_key, "/new/db"),
        ]
    }

    fn dirs(attempts: &[Attempt], picked: &[usize]) -> Vec<String> {
        picked
            .iter()
            .map(|&i| attempts[i].dir.display().to_string())
            .collect()
    }

    #[test]
    fn two_accounts_with_their_own_databases_are_both_offered() {
        let attempts = two_accounts(0, 1);
        let sources = select_sources(&attempts);
        assert_eq!(dirs(&attempts, &sources), ["/new/db", "/old/db"]);
        assert_eq!(
            sources[0], 0,
            "a grazed foreign database never becomes the default"
        );

        let attempts = two_accounts(1, 0);
        let sources = select_sources(&attempts);
        assert_eq!(sources.len(), 2);
        assert_eq!(attempts[sources[0]].key_index, 0);
    }

    #[test]
    fn grazes_and_copies_do_not_become_extra_accounts() {
        let owner = attempt(90, 30, 9000.0, 90_000.0, 1, "/old/db");
        let grazer = attempt(1, 30, 9000.0, 90_000.0, 0, "/old/db");
        assert_eq!(select_sources(&[owner, grazer]), [0]);

        let live = attempt(8, 2, 9000.0, 8800.0, 0, "/live/db");
        let restored = attempt(40, 20, 1000.0, 120.0, 0, "/restored/db");
        assert_eq!(select_sources(&[live, restored]), [0]);

        assert!(select_sources(&[]).is_empty());
    }
}
