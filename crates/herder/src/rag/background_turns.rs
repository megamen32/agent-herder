//! Lazy fair traversal of already discovered due metadata. No source effect.
use std::{collections::VecDeque, vec::IntoIter};

/// The exact prior round-robin ordering, retaining only nonempty queues.
/// Each next() moves one due candidate, without a second full ready vector.
/// Owner indices remain the original profile indices, including empty gaps.
pub(super) fn turns<T>(queues: Vec<Vec<T>>) -> TurnOrder<T> {
    TurnOrder {
        active: queues
            .into_iter()
            .enumerate()
            .filter_map(|(owner, queue)| (!queue.is_empty()).then(|| (owner, queue.into_iter())))
            .collect(),
    }
}

pub(super) struct TurnOrder<T> {
    active: VecDeque<(usize, IntoIter<T>)>,
}

impl<T> Iterator for TurnOrder<T> {
    type Item = (usize, T);

    fn next(&mut self) -> Option<Self::Item> {
        let (owner, mut queue) = self.active.pop_front()?;
        let item = queue
            .next()
            .expect("only nonempty owner queues are retained");
        if queue.len() != 0 {
            self.active.push_back((owner, queue));
        }
        Some((owner, item))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prior_order<T>(queues: Vec<Vec<T>>) -> (Vec<(usize, T)>, usize) {
        let mut queues: Vec<_> = queues.into_iter().map(Vec::into_iter).collect();
        let mut order = Vec::new();
        let mut probes = 0;
        loop {
            let before = order.len();
            order.extend(queues.iter_mut().enumerate().filter_map(|(owner, queue)| {
                probes += 1;
                queue.next().map(|item| (owner, item))
            }));
            if order.len() == before {
                return (order, probes);
            }
        }
    }

    #[test]
    fn exact_order_with_empty_and_skewed_profiles() {
        let mut queues = vec![vec![]; 128];
        queues[1] = (0..4997).collect::<Vec<_>>();
        queues[42] = vec![5000, 5001];
        queues[127] = vec![6000];
        let (prior, probes) = prior_order(queues.clone());
        let mut order = turns(queues);
        assert_eq!(order.active.len(), 3);
        assert_eq!(order.next(), Some((1, 0)));
        assert_eq!(order.next(), Some((42, 5000)));
        assert_eq!(order.next(), Some((127, 6000)));
        assert_eq!(order.active.len(), 2);
        let tail = order.collect::<Vec<_>>();
        assert_eq!(tail.as_slice(), &prior[3..]);
        assert_eq!(prior.len(), 5000);
        assert_eq!(probes, 128 * 4998);
    }

    #[test]
    fn stopping_after_first_turn_leaves_remaining_candidates_in_their_queues() {
        let mut order = turns(vec![vec![], vec!["new", "old"], vec!["other"]]);
        assert_eq!(order.next(), Some((1, "new")));
        assert_eq!(order.active[0].0, 2);
        assert_eq!(order.active[0].1.as_slice(), &["other"]);
        assert_eq!(order.active[1].0, 1);
        assert_eq!(order.active[1].1.as_slice(), &["old"]);
        drop(order); // worker can return immediately; no remaining turns allocated
        let mut empty = turns::<u8>(vec![vec![], vec![]]);
        assert_eq!(empty.next(), None);
        assert_eq!(empty.next(), None);
    }
}
