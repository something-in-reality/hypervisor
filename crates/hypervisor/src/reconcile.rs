//! The resources a configuration lists, held as the configuration changes.

/// Brings `held` to `wanted`: closes each value whose key is no longer wanted and opens each
/// wanted key that is not open, keeping `held` in the order keys were first wanted.
///
/// A key that failed to open stays in `held` with its error and is opened again on every call;
/// the error is logged to standard error when it differs from the one the key already holds.
pub fn reconcile<K: PartialEq + Clone, V>(
    held: &mut Vec<(K, Result<V, String>)>,
    wanted: &[K],
    mut open: impl FnMut(&K) -> Result<V, String>,
    mut close: impl FnMut(V),
) {
    let (kept, gone) = std::mem::take(held)
        .into_iter()
        .partition(|(key, _)| wanted.contains(key));
    *held = kept;
    gone.into_iter()
        .filter_map(|(_, value)| value.ok())
        .for_each(&mut close);
    for key in wanted {
        let index = held.iter().position(|(held, _)| held == key);
        if let Some(index) = index
            && held[index].1.is_ok()
        {
            continue;
        }
        let opened = open(key);
        let logged = index.and_then(|index| held[index].1.as_ref().err());
        if let Err(message) = &opened
            && logged != Some(message)
        {
            eprintln!("{message}");
        }
        match index {
            Some(index) => held[index].1 = opened,
            None => held.push((key.clone(), opened)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Held = Vec<(u32, Result<String, String>)>;

    /// Reconciles `held` to `wanted`, opening key `n` as `"n"`, or failing with `fail(n)` when
    /// that is `Some`. Returns the keys opened and the values closed.
    fn step(
        held: &mut Held,
        wanted: &[u32],
        fail: impl Fn(u32) -> Option<String>,
    ) -> (Vec<u32>, Vec<String>) {
        let (mut opened, mut closed) = (Vec::new(), Vec::new());
        reconcile(
            held,
            wanted,
            |key| {
                opened.push(*key);
                fail(*key).map_or_else(|| Ok(key.to_string()), Err)
            },
            |value| closed.push(value),
        );
        (opened, closed)
    }

    fn open(key: u32) -> (u32, Result<String, String>) {
        (key, Ok(key.to_string()))
    }

    #[test]
    fn opens_what_is_missing_and_closes_what_is_gone() {
        let mut held = Held::new();
        assert_eq!(step(&mut held, &[1, 2], |_| None), (vec![1, 2], vec![]));
        assert_eq!(held, [open(1), open(2)]);
        // Nothing changes: nothing is opened or closed.
        assert_eq!(step(&mut held, &[1, 2], |_| None), (vec![], vec![]));
        assert_eq!(
            step(&mut held, &[2, 3], |_| None),
            (vec![3], vec!["1".to_owned()])
        );
        assert_eq!(held, [open(2), open(3)]);
        assert_eq!(
            step(&mut held, &[], |_| None),
            (vec![], vec!["2".to_owned(), "3".to_owned()])
        );
        assert_eq!(held, []);
    }

    #[test]
    fn a_failure_is_held_and_tried_again() {
        let mut held = Held::new();
        let busy = |key: u32| (key == 2).then(|| "busy".to_owned());
        assert_eq!(step(&mut held, &[1, 2], busy), (vec![1, 2], vec![]));
        assert_eq!(held, [open(1), (2, Err("busy".to_owned()))]);
        assert_eq!(step(&mut held, &[1, 2], busy), (vec![2], vec![]));
        assert_eq!(held, [open(1), (2, Err("busy".to_owned()))]);
        assert_eq!(step(&mut held, &[1, 2], |_| None), (vec![2], vec![]));
        assert_eq!(held, [open(1), open(2)]);
    }

    #[test]
    fn a_failure_no_longer_wanted_is_dropped_without_a_close() {
        let mut held = Held::new();
        step(&mut held, &[1], |_| Some("busy".to_owned()));
        assert_eq!(step(&mut held, &[], |_| None), (vec![], vec![]));
        assert_eq!(held, []);
    }
}
