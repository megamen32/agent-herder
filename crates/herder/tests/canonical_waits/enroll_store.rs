// A callback enrollment is written once, right after a create is admitted. The write gate is
// shared with every other owner, so a try-lock lost the enrollment whenever it was busy.
use super::*;

#[test]
fn enrollment_queues_behind_a_busy_gate_where_the_try_lock_gives_up() {
    let o = Owner::new("enroll");
    let authority = o.store.authority();
    let (gate, writer) = authority.lock_bounded(Duration::ZERO).unwrap();
    let holder = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop((gate, writer));
    });
    assert_eq!(authority.callback_store(|_| ()), Err("callback_store_busy"));
    assert_eq!(authority.enroll_store(|_| 7), Ok(7));
    holder.join().unwrap();
}
