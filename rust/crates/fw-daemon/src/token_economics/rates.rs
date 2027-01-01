//! The rates producer is external. Its document is the rollback export,
//! including subsequent edits. Never write into the producer's directory.
use super::*;

pub(super) const DATABASE: &str = "token-economics-rates.sqlite3";

fn decode(bytes: &[u8]) -> io::Result<RateTable> {
    let document = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_RATE_BYTES,
            max_depth: MAX_SUMMARY_DEPTH,
        },
    )
    .map_err(|_| storage::invalid("invalid rates document"))?;
    let table = document
        .get("document")
        .filter(|v| v.is_object())
        .unwrap_or(&document);
    if !table.is_object() {
        return Err(storage::invalid("invalid rate table"));
    }
    Ok(RateTable::parse(table))
}

pub(super) fn load(source: &Path, dir: Option<&Path>) -> io::Result<RateTable> {
    let Some(dir) = dir else {
        // Standalone loopback readers have no daemon-owned state directory.
        return decode(&state_store::export(source, MAX_RATE_BYTES, None)?);
    };
    state_store::transaction(&dir.join(DATABASE), |db, fresh| {
        let saved = state_store::get(db, "rates", MAX_RATE_BYTES)?;
        let bytes = state_store::export(source, MAX_RATE_BYTES, saved.as_deref())?;
        let table = decode(&bytes)?;
        if saved.as_deref() != Some(bytes.as_ref()) {
            state_store::put(db, "rates", &bytes, fresh)?;
        }
        Ok(table)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_journal::state_store_tests::{future, original};
    use crate::storage::tests::TempDir;

    #[test]
    fn preserves_original_and_external_updates_across_restore_and_fence() {
        let dir = TempDir::new("legacy-rates");
        let db = dir.path().join(DATABASE);
        let source = dir.path().join("token-economics-rates.json");
        let before = br#"{"document":{"example/model":{"input_cost_per_token":0.2,"output_cost_per_token":0.4}}}"#;
        let after = br#"{"example/new":{"input_cost_per_token":0.1,"output_cost_per_token":0.3}}"#;
        fs::write(&source, before).unwrap();
        for _ in 0..2 {
            assert!(
                !load(&source, Some(dir.path()))
                    .unwrap()
                    .is_unlisted("example/model")
            );
        }
        fs::write(&source, after).unwrap();
        assert!(
            !load(&source, Some(dir.path()))
                .unwrap()
                .is_unlisted("example/new")
        );
        original(&db, "rates", before, 1);
        let restored = TempDir::new("restore-rates");
        assert!(
            !load(&source, Some(restored.path()))
                .unwrap()
                .is_unlisted("example/new")
        );
        original(&restored.path().join(DATABASE), "rates", after, 1);
        future(&db);
        assert!(load(&source, Some(dir.path())).is_err());
        assert_eq!(fs::read(&source).unwrap(), after);
    }
}
