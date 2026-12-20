use super::*;

pub(super) struct PreparedCustomMirror {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub prior: Option<Vec<u8>>,
}

fn invalid(err: impl ToString) -> StoreError {
    StoreError::InvalidInput(err.to_string())
}

fn inside_state(parent: &Path, state: &Path) -> bool {
    #[cfg(windows)]
    {
        parent
            .ancestors()
            .any(|p| p.to_string_lossy().to_lowercase() == state.to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    parent.starts_with(state)
}

impl PreparedCustomMirror {
    fn read(path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
        storage::verify_parent_no_reparse(path)?;
        if !storage::regular_exists_no_follow(path)? {
            return Ok(None);
        }
        let file = storage::open_local_mirror(path)?;
        Ok(Some(storage::read_bounded(file, MAX_BOOKMARK_FILE_BYTES)?))
    }

    pub fn publish(
        &mut self,
        writer: &mut impl FnMut(BookmarkWriteTarget, &Path, &[u8]) -> io::Result<()>,
    ) -> Result<(), StoreError> {
        if Self::read(&self.path)? != self.prior {
            return Err(StoreError::HistoryChanged);
        }
        writer(BookmarkWriteTarget::CustomMarkdown, &self.path, &self.bytes)?;
        let observed = Self::read(&self.path)?;
        if observed.as_ref() != Some(&self.bytes) {
            // Roll back the exact failed write only if it is still present.
            if let Some(bytes) = observed {
                self.bytes = bytes;
            }
            return Err(StoreError::Corrupt(
                "custom bookmark read-back mismatch".into(),
            ));
        }
        Ok(())
    }

    pub fn rollback(&self) -> Result<(), StoreError> {
        let current = Self::read(&self.path)?;
        if current == self.prior {
            return Ok(());
        }
        if current.is_some() && current.as_ref() != Some(&self.bytes) {
            return Err(StoreError::HistoryChanged);
        }
        match &self.prior {
            Some(bytes) => storage::atomic_private_local(&self.path, bytes)?,
            None => storage::remove_local(&self.path, &self.bytes)?,
        }
        Ok(())
    }
}

impl ThreadStore {
    pub(super) fn prepare_custom_mirror(
        &self,
        raw: &str,
        bookmark: &ThreadBookmark,
    ) -> Result<PreparedCustomMirror, StoreError> {
        validate_bookmark_path(raw).map_err(invalid)?;
        let path = PathBuf::from(raw);
        storage::verify_local_path(&path, false).map_err(invalid)?;
        let parent = path.parent().ok_or_else(|| invalid("missing parent"))?;
        let meta = fs::symlink_metadata(parent).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => invalid("custom bookmark parent does not exist"),
            _ => e.into(),
        })?;
        if storage::is_reparse_or_symlink(&meta)
            || !meta.is_dir()
            || inside_state(&parent.canonicalize()?, &self.state_dir().canonicalize()?)
        {
            return Err(invalid(
                "custom bookmark parent must be a real directory outside daemon state",
            ));
        }
        let prior = PreparedCustomMirror::read(&path)?;
        let existing = std::str::from_utf8(prior.as_deref().unwrap_or_default())
            .map_err(|_| StoreError::Corrupt("custom bookmark markdown is not UTF-8".into()))?;
        let block = render::render_managed_section(bookmark);
        let bytes = render::splice_managed_section(existing, &block)?.into_bytes();
        if bytes.len() > MAX_BOOKMARK_FILE_BYTES {
            return Err(invalid("custom bookmark markdown exceeds 64 KiB limit"));
        }
        Ok(PreparedCustomMirror { path, bytes, prior })
    }
}
