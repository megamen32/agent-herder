//! Finds secrets that reached GitHub. The decisions are pure and live here;
//! git, GitHub and files are touched only in `git` and `main`.

pub mod access;
pub mod fingerprint;
pub mod git;
pub mod plan;
pub mod report;
pub mod shape;
