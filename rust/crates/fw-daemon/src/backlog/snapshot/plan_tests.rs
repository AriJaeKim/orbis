use super::*;

#[test]
fn indexed_reads_match_scan_and_reduce_vm_steps() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(schema::SCHEMA).unwrap();
    db.execute_batch(
        "DROP INDEX idx_backlog_counts; DROP INDEX idx_backlog_live;
        DROP INDEX idx_backlog_list_order;",
    )
    .unwrap();
    db.execute_batch(r#"WITH RECURSIVE numbers(i) AS (
        SELECT 0 UNION ALL SELECT i+1 FROM numbers WHERE i < 9999)
        INSERT INTO backlog_items(repo,title,priority,status,created_at,updated_at,terminal_receipt_json)
        SELECT 'r'||(i%13),'q'||i,'P'||(i%4),CASE WHEN i%5=0 THEN 'todo' ELSE 'done' END,'x','x',
        CASE WHEN i%5!=0 THEN '{"kind":"merged_pr","reference":"1","note":"ok","at":"2026-01-01"}' END
        FROM numbers"#).unwrap();
    let run = |sql: &str| {
        let mut stmt = db.prepare(sql).unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, rusqlite::types::Value>(2)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        (rows, stmt.get_status(rusqlite::StatementStatus::VmStep))
    };
    let page = page_sql(PageRange::Offset)
        .replace("?1", "NULL")
        .replace("?2", "NULL")
        .replace("?3", "NULL")
        .replace("?4", "0")
        .replace("?5", "NULL")
        .replace("?6", "60")
        .replace("?7", "0");
    let live = "SELECT id,title,status,priority,repo,source FROM backlog_items WHERE terminal_receipt_json IS NULL AND status != 'proposed' ORDER BY priority,seq LIMIT 200";
    let generic = format!(
        "SELECT status,priority,COUNT(*) FROM backlog_items {FILTER} GROUP BY status,priority"
    )
    .replace("?1", "NULL")
    .replace("?2", "NULL")
    .replace("?3", "NULL")
    .replace("?4", "1");
    let before = [run(&page), run(&generic), run(live)];
    db.execute_batch(schema::SCHEMA).unwrap();
    let after = [run(&page), run(ACTIVE_COUNTS), run(live)];
    for ((old, a), (new, b)) in before.into_iter().zip(after) {
        println!("{} rows: {a} -> {b} VM steps", old.len());
        assert_eq!(old, new);
        assert!(b < a);
    }
    assert_eq!(counts(&db, &Filter::default(), true).unwrap().total, 2000);
    assert_eq!(counts(&db, &Filter::default(), false).unwrap().total, 10000);
}

#[test]
fn cursor_ranges_seek_without_sorting() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(schema::SCHEMA).unwrap();
    for (range, bound) in [
        (PageRange::SamePriority, "seq>?"),
        (PageRange::LaterPriority, "priority>?"),
        (PageRange::LaterRank, "<expr>>?"),
    ] {
        let sql = page_sql(range);
        assert!(!sql.contains("OFFSET"));
        let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let mut rows = stmt.raw_query();
        let detail: String = rows.next().unwrap().unwrap().get(3).unwrap();
        assert!(detail.contains("SEARCH backlog_items USING INDEX idx_backlog_list_order")
            && detail.contains(bound), "{detail}");
        assert!(rows.next().unwrap().is_none(), "unexpected extra sort");
    }
}
