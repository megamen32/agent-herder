//! Pure pass eligibility and bounded fair scheduling. Exact pending callbacks
//! precede legacy discovery; one owner can have only one native observation in
//! flight, and a periodic fallback is not starved by continuous new work.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Facts {
    pub(super) included: bool,
    pub(super) queued: bool,
    pub(super) explicit: bool,
    pub(super) recorded: bool,
    pub(super) controlled: bool,
    pub(super) changed: bool,
    pub(super) due: bool,
    pub(super) readiness: bool,
    pub(super) new_send: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Choice {
    pub(super) native: bool,
    pub(super) urgent: bool,
}

pub(super) fn choose(f: Facts) -> Option<Choice> {
    // A recorded ordinary explicit enrollment is one-shot. Controlled Codex
    // may still observe a retry of the original enrolled turn, so preserve
    // its stamp/recovery path. Legacy attribution has no exact enrolled turn.
    let native = (f.included || f.queued) && f.changed && f.due
        && (!f.explicit || !f.recorded || f.controlled);
    (native || f.readiness).then_some(Choice {
        native,
        urgent: f.readiness || (f.explicit && !f.recorded) || f.new_send,
    })
}

// Give legacy/cold discovery one slot after at most this many pending jobs
// for the same owner if both classes are continuously eligible.
const URGENT_STREAK: u8 = 8;

pub(super) fn schedule<K: Clone + Eq + std::hash::Hash>(
    rows: &[(K, usize, bool)],
    pending: &mut VecDeque<K>,
    busy: &HashSet<usize>,
    streak: &mut HashMap<usize, u8>,
    budget: usize,
) -> Vec<K> {
    let eligible: HashMap<_, _> = rows.iter().map(|(key, owner, urgent)| (key.clone(), (*owner, *urgent))).collect();
    pending.retain(|key| eligible.contains_key(key));
    let mut queued: HashSet<_> = pending.iter().cloned().collect();
    for (key, _, _) in rows {
        if queued.insert(key.clone()) { pending.push_back(key.clone()); }
    }
    let urgent: HashSet<_> = rows.iter().filter(|(_, _, urgent)| *urgent).map(|(_, owner, _)| *owner).collect();
    let normal: HashSet<_> = rows.iter().filter(|(_, _, urgent)| !urgent).map(|(_, owner, _)| *owner).collect();
    let mut occupied = busy.clone();
    let mut selected = Vec::new();
    pending.retain(|key| {
        let (owner, is_urgent) = eligible[key];
        let prefer_urgent = urgent.contains(&owner)
            && !(normal.contains(&owner) && streak.get(&owner).copied().unwrap_or(0) >= URGENT_STREAK);
        if selected.len() < budget && !occupied.contains(&owner) && is_urgent == prefer_urgent {
            occupied.insert(owner);
            selected.push(key.clone());
            let attempts = streak.entry(owner).or_default();
            *attempts = if is_urgent { attempts.saturating_add(1) } else { 0 };
            false
        } else { true }
    });
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_pending_or_potentially_changed_callback_needs_native_read() {
        let pending = Facts {included:true,queued:false,explicit:true,recorded:false,controlled:false,
            changed:true,due:true,readiness:false,new_send:false};
        let native = Some(Choice{native:true,urgent:true});
        assert_eq!(choose(pending), native);
        assert_eq!(choose(Facts{recorded:true,..pending}), None);
        assert_eq!(choose(Facts{recorded:true,readiness:true,..pending}),Some(Choice{native:false,urgent:true}));
        assert_eq!(choose(Facts{recorded:true,controlled:true,..pending}),Some(Choice{native:true,urgent:false}));
        assert_eq!(choose(Facts{explicit:false,recorded:true,..pending}),Some(Choice{native:true,urgent:false}));
        assert_eq!(choose(Facts{due:false,..pending}),None);
        assert_eq!(choose(Facts{changed:false,..pending}),None);
        assert_eq!(choose(Facts{included:false,queued:true,..pending}),native);
        assert_eq!(choose(Facts{included:false,..pending}),None);
    }

    #[test]
    fn pending_first_fair_and_one_in_flight_per_owner() {
        let rows=vec![(0,0,false),(1,0,true),(2,0,true),(3,1,true),(4,2,true)];
        let mut pending=VecDeque::new();
        let mut streak=HashMap::new();
        assert_eq!(schedule(&rows,&mut pending,&HashSet::from([1]),&mut streak,2),[1,4]);
        assert_eq!(schedule(&rows,&mut pending,&HashSet::new(),&mut streak,2),[2,3]);
        assert_eq!(pending,VecDeque::from([0,1,4]));
        let mut pending=VecDeque::new();
        let mut streak=HashMap::new();
        let pair=[(0,0,false),(1,0,true)];
        for _ in 0..URGENT_STREAK {
            assert_eq!(schedule(&pair,&mut pending,&HashSet::new(),&mut streak,1),[1]);
        }
        assert_eq!(schedule(&pair,&mut pending,&HashSet::new(),&mut streak,1),[0]);
    }
}
