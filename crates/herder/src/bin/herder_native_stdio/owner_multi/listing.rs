/// Which owner bindings answer an instance-scoped listing when the caller
/// omits instance_ref. The native Codex and OpenCode owners serve workflows;
/// jobs also exist in the zcode owner's job registry.
pub(super) fn serves_listing(tool: &str, workflow_engine: bool, harness: &str) -> bool {
    match tool {
        "workflow" | "workflow_block" => workflow_engine,
        "job_list" => {
            workflow_engine || super::super::owner_enroll::profiles::profile(harness).jobs
        }
        _ => false,
    }
}
/// Listings whose answer belongs to exactly one owner instance.
pub(super) fn is_instance_scoped_listing(tool: &str) -> bool {
    matches!(tool, "workflow" | "workflow_block" | "job_list")
}
