use super::*;

/// Materialize built-ins without changing user edits or creating empty shards.
pub(crate) fn register_projects(root: &Path, projects: &BTreeSet<String>) -> Result<()> {
    if projects.is_empty() {
        return Ok(());
    }
    let _guard = ROOTS.lock_file(root).map_err(|_| UNAVAILABLE)?;
    let mut catalog = Catalog::load(root)?;
    let initial = catalog.entries.len();
    for project in projects.iter().filter(|p| slug(p)) {
        for entry in catalog.for_project(Some(project)) {
            if !catalog.entries.iter().any(|old| old.key == entry.key) {
                catalog.entries.push(entry);
                if catalog.entries.len() > MAX_COLLECTIONS {
                    return Err("catalog_full");
                }
            }
        }
    }
    if initial != catalog.entries.len() {
        catalog.configure(root)?;
    }
    Ok(())
}

#[test]
fn registration_preserves_disabled_collection() {
    let root = crate::storage::tests::temp_root("auto-collections");
    let projects = BTreeSet::from(["alpha".to_owned()]);
    register_projects(&root, &projects).unwrap();
    let mut catalog = Catalog::load(&root).unwrap();
    let mut entry = catalog.entries[0].clone();
    entry.enabled = false;
    let count = catalog.entries.len();
    catalog.upsert(&root, entry.clone()).unwrap();
    register_projects(&root, &projects).unwrap();
    let saved = Catalog::load(&root).unwrap();
    assert_eq!(saved.entries.len(), count);
    assert!(
        saved
            .inventory(&root)
            .unwrap()
            .iter()
            .any(|e| e.key == entry.key && !e.enabled)
    );
}
