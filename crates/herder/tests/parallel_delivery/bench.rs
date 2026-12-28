use super::*;

#[test]
fn zz_bench_one_sequential_delivery() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 4);
    let control = Arc::new(Control::new(None));
    let mut lines = Vec::new();
    for (i, session) in sessions.iter().enumerate() {
        let app = application(&f, session, control.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let request = deliver_request(
            session,
            &format!("bench-key-{i}"),
            catalog::DeliveryMode::Start,
        );
        let start = std::time::Instant::now();
        let value = body(runtime.block_on(app.call(&identity(), request)));
        lines.push(format!(
            "call {} us={} task={}",
            i,
            start.elapsed().as_micros(),
            value.get("_herder_delivery_task").is_some()
        ));
    }
    // Split the cost of one Writer::open_file on THIS store (the shape deliveries use).
    let mut connect = Vec::new();
    let mut total = Vec::new();
    for _ in 0..12 {
        let start = std::time::Instant::now();
        let c = Connection::open_with_flags(&f.db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .unwrap();
        let _v: i32 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        connect.push(start.elapsed().as_micros());
        drop(c);
        let start = std::time::Instant::now();
        drop(Writer::open_file(&f.db).unwrap());
        total.push(start.elapsed().as_micros());
    }
    connect.sort();
    total.sort();
    lines.push(format!(
        "connect p50={}us  open_file total p50={}us  => validate+configure p50={}us",
        connect[6],
        total[6],
        total[6] - connect[6]
    ));
    std::fs::write(f.root.join("bench_one.out"), lines.join("\n")).unwrap();
}
