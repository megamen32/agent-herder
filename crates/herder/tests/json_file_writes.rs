//! How many system calls a saved JSON file costs. An unbuffered serializer
//! issued one per token: 150 000 a second on a busy server.
#![cfg(target_os = "linux")]
use herder::workflows::WorkflowRepository;

/// Write system calls of this thread so far, as the kernel counts them.
fn writes() -> u64 {
    std::fs::read_to_string("/proc/thread-self/io")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("syscw: "))
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn a_saved_workflow_is_a_few_writes_however_long_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let repository = WorkflowRepository::open(dir.path().join("state.workflows.json")).unwrap();
    let source = "export default async () => {\n  return \"a\";\n};\n".to_owned() + &"// \"line\"\n".repeat(500);
    let before = writes();
    repository.save_source("long", &source, None).unwrap();
    let used = writes() - before;
    assert!(used < 10, "{used} write calls for one saved file");
    assert_eq!(repository.get("long").unwrap().unwrap().source, source);
}
