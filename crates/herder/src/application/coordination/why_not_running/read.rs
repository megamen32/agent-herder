//! Observe settings, folders and the latest cached limits without any live
//! network or model calls. All display decisions are made from this input.
use super::observe::{Durations, Snapshot};
use crate::application::coordination::{
    channel::Channel,
    hand_out::{self, Folders, Slots},
    worker_models::{self, WorkerModels},
};
use std::{collections::BTreeMap, path::Path};

impl Snapshot {
    pub(in crate::application::coordination) fn read(
        channel: &Channel,
        topic: &str,
        models: &WorkerModels,
        slots: &Slots,
        folders: &Folders,
        durations: Option<&Durations>,
        now: i64,
    ) -> Self {
        let folders: BTreeMap<_, _> = channel
            .tasks
            .iter()
            .filter(|(_, task)| task.goal.state.open())
            .map(|(key, task)| {
                (
                    key.clone(),
                    folders.find(models, topic, task.cwd.as_deref()),
                )
            })
            .collect();
        let found: BTreeMap<_, _> = folders
            .values()
            .flatten()
            .map(|path| (*path, Path::new(path).is_dir()))
            .collect();
        Self::from_observations(channel, topic, models, slots, durations, now, |key| {
            folders
                .get(key)
                .copied()
                .flatten()
                .filter(|path| found.get(path) == Some(&true))
        })
    }
}

pub(in crate::application::coordination) struct Schedule {
    pub models: WorkerModels,
    pub slots: Slots,
    pub folders: Folders,
    pub refusals_unread: bool,
    durations: Option<Durations>,
    now: i64,
}

impl Schedule {
    pub(in crate::application::coordination) fn read(
        store: &crate::application::coordination::channel_store::ChannelStore,
        jobs: Option<&crate::application::automation_jobs::JobRegistry>,
        now: i64,
    ) -> Result<Self, &'static str> {
        use crate::application::coordination::{
            hand_out_member, model_results_read, worker_limits,
        };
        let (models, _) = worker_models::file::read(store);
        let (models, limits) = worker_limits::cached_for_route(store, models, now / 1000);
        let observed = Slots::read(&models, limits.clone(), store, jobs, now);
        let occupancy_unread = observed.is_err();
        let mut slots = observed
            .or_else(|_| Slots::read(&models, limits, store, None, now))
            .map_err(|_| "coordination_unavailable")?;
        let refusals_unread = slots.read_refused(jobs, &models, now).is_err();
        slots.scores = hand_out::load_scores(store, &models, None);
        let members: std::collections::BTreeSet<_> = models
            .places
            .values()
            .flat_map(|place| place.members.iter().cloned())
            .collect();
        if !members.is_empty() {
            let channels: Vec<_> = store
                .topics()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|topic| {
                    let channel = store.read(&store.topic_path(&topic)?).ok()?;
                    Some((topic, channel))
                })
                .collect();
            let members: Vec<_> = members.into_iter().collect();
            slots.free_members(hand_out_member::room(&hand_out_member::seen(
                &members,
                &channels,
                &Default::default(),
                now,
            )));
        }
        Ok(Self {
            models,
            slots,
            folders: Folders::default(),
            refusals_unread: occupancy_unread || refusals_unread,
            durations: (!occupancy_unread && !refusals_unread)
                .then(|| model_results_read::durations(store.root())),
            now,
        })
    }

    pub(in crate::application::coordination) fn topic(
        &self,
        channel: &Channel,
        topic: &str,
    ) -> Snapshot {
        Snapshot::read(
            channel,
            topic,
            &self.models,
            &self.slots,
            &self.folders,
            self.durations.as_ref(),
            self.now,
        )
    }
}
