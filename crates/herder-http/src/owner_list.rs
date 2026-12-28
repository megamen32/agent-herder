//! The owner list of a herder-http process: the profiles it starts with, with the listed ones
//! merged in, and the options of the watch that applies later changes.
use herder::local_owner::{
    owner_refresh::{
        merge,
        plan::Wanted,
        run::{self, Options},
    },
    scoped_profile::OpenedOwner,
};
use std::path::PathBuf;

/// The profiles to start with. Without a list nothing changes. With one, a listed profile
/// replaces the argument profile of its instance, and other listed profiles follow. A broken
/// list is logged and the arguments run alone.
pub fn start_profiles(
    profiles: Vec<OpenedOwner>,
    arg_paths: &[PathBuf],
    list: Option<PathBuf>,
    service_exec: bool,
) -> (Vec<OpenedOwner>, Option<Options>) {
    let Some(list) = list else {
        return (profiles, None);
    };
    let base: Vec<(String, Wanted, PathBuf)> = profiles
        .iter()
        .zip(arg_paths)
        .map(|(profile, path)| {
            (
                profile.owner.instance.clone(),
                run::wanted_of(profile),
                path.clone(),
            )
        })
        .collect();
    let listed = run::load_listed(&list, service_exec).unwrap_or_else(|reason| {
        herder::qlog!("owner list not used at start path={} cause={reason}", list.display());
        Vec::new()
    });
    let started: Vec<(String, Wanted, PathBuf)> = listed
        .iter()
        .map(|(instance, path, opened)| (instance.clone(), run::wanted_of(opened), path.clone()))
        .collect();
    let argument_pairs = profiles
        .iter()
        .map(|profile| (profile.owner.instance.clone(), profile.clone()))
        .collect();
    let listed_pairs = listed
        .into_iter()
        .map(|(instance, _, opened)| (instance, opened))
        .collect();
    let effective = merge::effective::<OpenedOwner>(argument_pairs, listed_pairs);
    (
        effective.into_iter().map(|(_, opened)| opened).collect(),
        Some(Options {
            list,
            base,
            listed: started,
            service_exec,
        }),
    )
}
