use super::*;

pub(super) fn partial() -> Response {
    error(500, "partial_apply_check_backups")
}

pub(super) struct Change {
    provider: EfficiencyProvider,
    path: PathBuf,
    original: Option<Vec<u8>>,
    target: Option<Vec<u8>>,
}

impl Change {
    pub(super) fn new(
        provider: EfficiencyProvider,
        path: PathBuf,
        original: Option<Vec<u8>>,
        target: Option<Vec<u8>>,
    ) -> Self {
        Self {
            provider,
            path,
            original,
            target,
        }
    }

    fn backup(&self, store: &Store<'_>) -> Result<String> {
        let dir = store.directory(self.provider)?;
        storage::ensure_dir_no_reparse(&dir).map_err(unavailable)?;
        let stamp = chrono::Utc::now().format("%s%f");
        let (suffix, bytes) = match &self.original {
            Some(bytes) => ("config", bytes),
            None => ("missing", self.target.as_ref().ok_or_else(conflict)?),
        };
        let id = format!("{}-{stamp}-{}-{suffix}", name(self.provider), digest(bytes));
        let path = dir.join(&id);
        let backup = self.original.as_deref().unwrap_or_default();
        let mut published = false;
        let result = storage::atomic_private_local_checked(
            &path,
            backup,
            || {
                if storage::regular_exists_no_follow(&path)? {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                Ok(())
            },
            &mut published,
        );
        if let Err(err) = result {
            if published {
                storage::remove_local(&path, backup).map_err(|_| partial())?;
            }
            return Err(unavailable(err));
        }
        Ok(id)
    }

    pub(super) fn commit(&self, store: &Store<'_>) -> Result<String> {
        let id = self.backup(store)?;
        let mut published = false;
        if let Err(failure) = self.replace(
            self.original.as_deref(),
            self.target.as_deref(),
            &mut published,
        ) {
            self.recover(store, &id, published)?;
            return Err(failure);
        }
        Ok(id)
    }

    pub(super) fn recover(&self, store: &Store<'_>, id: &str, published: bool) -> Result<()> {
        if published {
            self.replace(self.target.as_deref(), self.original.as_deref(), &mut false)
                .map_err(|_| partial())?;
        }
        let path = store.directory(self.provider)?.join(id);
        storage::remove_local(&path, self.original.as_deref().unwrap_or_default())
            .map_err(|_| partial())
    }

    fn replace(
        &self,
        expected: Option<&[u8]>,
        target: Option<&[u8]>,
        published: &mut bool,
    ) -> Result<()> {
        let path = &self.path;
        storage::ensure_dir_no_reparse(path.parent().unwrap()).map_err(unavailable)?;
        let Some(bytes) = target else {
            storage::remove_local(path, expected.ok_or_else(conflict)?).map_err(unavailable)?;
            *published = true;
            return Ok(());
        };
        let validate = || {
            #[cfg(test)]
            crate::http::token_efficiency::tests::before_rename(path);
            if read(path).is_ok_and(|data| data.as_deref() == expected) {
                Ok(())
            } else {
                Err(io::ErrorKind::InvalidData.into())
            }
        };
        storage::atomic_private_local_checked(path, bytes, validate, published).map_err(|e| {
            if e.kind() == io::ErrorKind::InvalidData {
                conflict()
            } else {
                unavailable(e)
            }
        })?;
        #[cfg(test)]
        crate::http::token_efficiency::tests::after_rename(path).map_err(unavailable)?;
        Ok(())
    }
}
