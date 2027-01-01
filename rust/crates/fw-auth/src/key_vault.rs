//! Wraps small secrets (store keys, signing seeds, saved API keys) before they reach disk.
//!
//! Envelope: `ORBS-WRAP-V1`, key source, length of the protected data key (u16, big endian),
//! protected data key, nonce, AES-256-GCM ciphertext and tag. Everything before the ciphertext
//! and the caller's context string are authenticated, so a wrapped secret cannot be moved to
//! another file or purpose.
//!
//! Windows protects a random data key with DPAPI and per-context entropy. Other systems derive
//! the data key from a 32-byte master key: the file named by `ORBIS_MASTER_KEY_FILE`, or
//! `vault/master.key` in the state directory, created on first use. The second one only guards
//! against a leaked secret file. Copying the whole state directory copies the key too.
//!
//! [`SecretKeyVault::decrypt`] also reads what older builds wrote. The vault never rewrites a
//! file: each store decides when to replace an old one. Older builds cannot read an envelope.
use crate::storage::invalid;
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use std::{io, path::Path};
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"ORBS-WRAP-V1";
const KEY_BYTES: usize = 32;
const LEN_BYTES: usize = size_of::<u16>();
const PREFIX_BYTES: usize = MAGIC.len() + 1 + LEN_BYTES;
type DataKey = Zeroizing<[u8; KEY_BYTES]>;

/// Where the data key of an envelope comes from. The value is stored in the envelope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Source {
    #[cfg(windows)]
    Dpapi = 1,
    /// `ORBIS_MASTER_KEY_FILE`.
    #[cfg(any(not(windows), test))]
    NamedFile = 2,
    /// `vault/master.key` in the state directory.
    #[cfg(any(not(windows), test))]
    StateFile = 3,
}

impl Source {
    fn from_byte(byte: u8) -> io::Result<Self> {
        match byte {
            #[cfg(windows)]
            1 => Ok(Self::Dpapi),
            #[cfg(any(not(windows), test))]
            2 => Ok(Self::NamedFile),
            #[cfg(any(not(windows), test))]
            3 => Ok(Self::StateFile),
            _ => Err(invalid("secret was wrapped by an unsupported key source")),
        }
    }
}

pub struct SecretKeyVault<'a> {
    #[cfg_attr(all(windows, not(test)), allow(dead_code, reason = "DPAPI needs no key file on Windows"))]
    state_dir: &'a Path,
}

impl<'a> SecretKeyVault<'a> {
    pub fn new(state_dir: &'a Path) -> Self {
        Self { state_dir }
    }

    /// Encrypt `secret` for `context`. Fails when no key source works. Never returns plaintext.
    pub fn wrap(&self, context: &str, secret: &[u8]) -> io::Result<Vec<u8>> {
        #[cfg(windows)]
        {
            let mut key: DataKey = Zeroizing::new([0; KEY_BYTES]);
            getrandom::fill(&mut *key).map_err(|_| invalid("random source unavailable"))?;
            let protected = dpapi::protect(&*key, &dpapi::entropy(context))?;
            seal(Source::Dpapi, &protected, &key, context, secret)
        }
        #[cfg(not(windows))]
        {
            let named = master_key::named_path();
            let (source, key) = master_key::for_wrap(self.state_dir, named.as_deref())?;
            seal(
                source,
                &[],
                &master_key::derive(&key, context),
                context,
                secret,
            )
        }
    }

    /// False for the formats that older builds stored.
    pub fn is_wrapped(stored: &[u8]) -> bool {
        stored.starts_with(MAGIC)
    }

    /// What an older build stored for `secret` on this system.
    #[cfg(test)]
    pub(crate) fn old_format(secret: &[u8]) -> Vec<u8> {
        #[cfg(windows)]
        return dpapi::protect(secret, &[]).unwrap().to_vec();
        #[cfg(not(windows))]
        return secret.to_vec();
    }

    /// Decrypt an envelope for `context`, or read the format an older build stored.
    pub fn decrypt(&self, context: &str, stored: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
        if !Self::is_wrapped(stored) {
            // Older builds used DPAPI without entropy on Windows and owner-only plaintext elsewhere.
            #[cfg(windows)]
            return dpapi::unprotect(stored, &[]);
            #[cfg(not(windows))]
            return Ok(Zeroizing::new(stored.to_vec()));
        }
        let envelope = Envelope::parse(stored)?;
        let key = match envelope.source {
            #[cfg(windows)]
            Source::Dpapi => data_key(&dpapi::unprotect(
                envelope.protected,
                &dpapi::entropy(context),
            )?)?,
            #[cfg(any(not(windows), test))]
            source => {
                let named = master_key::named_path();
                let key = master_key::for_open(self.state_dir, source, named.as_deref())?;
                master_key::derive(&key, context)
            }
        };
        envelope.decrypt(&key, context)
    }
}

fn data_key(bytes: &[u8]) -> io::Result<DataKey> {
    let mut key = Zeroizing::new([0; KEY_BYTES]);
    if bytes.len() != KEY_BYTES {
        return Err(invalid("vault key must be 32 bytes"));
    }
    key.copy_from_slice(bytes);
    Ok(key)
}

fn cipher(key: &DataKey) -> io::Result<LessSafeKey> {
    UnboundKey::new(&AES_256_GCM, &**key)
        .map(LessSafeKey::new)
        .map_err(|_| invalid("invalid vault key"))
}

fn aad(header: &[u8], context: &str) -> Vec<u8> {
    [header, context.as_bytes()].concat()
}

fn seal(
    source: Source,
    protected: &[u8],
    key: &DataKey,
    context: &str,
    secret: &[u8],
) -> io::Result<Vec<u8>> {
    let protected_len =
        u16::try_from(protected.len()).map_err(|_| invalid("protected key too large"))?;
    let mut nonce = [0; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|_| invalid("random source unavailable"))?;
    let mut out = [
        MAGIC,
        &[source as u8],
        &protected_len.to_be_bytes(),
        protected,
        &nonce,
    ]
    .concat();
    // Reserve the tag now: growing the buffer later would leave a plaintext copy behind.
    let mut body = Zeroizing::new(Vec::with_capacity(secret.len() + AES_256_GCM.tag_len()));
    body.extend_from_slice(secret);
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad(&out, context)),
            &mut *body,
        )
        .map_err(|_| invalid("secret encryption failed"))?;
    out.extend_from_slice(&body);
    Ok(out)
}

struct Envelope<'a> {
    source: Source,
    #[cfg_attr(not(windows), allow(dead_code, reason = "only DPAPI envelopes carry a protected key"))]
    protected: &'a [u8],
    header: &'a [u8],
    nonce: [u8; NONCE_LEN],
    body: &'a [u8],
}

impl<'a> Envelope<'a> {
    fn parse(stored: &'a [u8]) -> io::Result<Self> {
        let short = || invalid("wrapped secret is truncated");
        let prefix = stored.get(..PREFIX_BYTES).ok_or_else(short)?;
        let source = Source::from_byte(prefix[MAGIC.len()])?;
        let protected_len = usize::from(u16::from_be_bytes([
            prefix[PREFIX_BYTES - LEN_BYTES],
            prefix[PREFIX_BYTES - 1],
        ]));
        let nonce_at = PREFIX_BYTES + protected_len;
        let (header, body) = stored
            .split_at_checked(nonce_at + NONCE_LEN)
            .ok_or_else(short)?;
        let mut nonce = [0; NONCE_LEN];
        nonce.copy_from_slice(&header[nonce_at..]);
        Ok(Self {
            source,
            protected: &header[PREFIX_BYTES..nonce_at],
            header,
            nonce,
            body,
        })
    }

    fn decrypt(&self, key: &DataKey, context: &str) -> io::Result<Zeroizing<Vec<u8>>> {
        let mut body = Zeroizing::new(self.body.to_vec());
        let len = cipher(key)?
            .open_in_place(
                Nonce::assume_unique_for_key(self.nonce),
                Aad::from(aad(self.header, context)),
                &mut body,
            )
            .map_err(|_| invalid("wrapped secret failed its integrity check"))?
            .len();
        body.truncate(len);
        Ok(body)
    }
}

/// Master key files. Built for Windows tests too, so this path is tested on every host.
#[cfg(any(not(windows), test))]
mod master_key {
    use super::{DataKey, KEY_BYTES, Source, data_key};
    use crate::storage::{self, invalid};
    use aws_lc_rs::hmac;
    use std::{
        io,
        path::{Path, PathBuf},
    };
    use zeroize::Zeroizing;

    pub(super) const FILE_ENV: &str = "ORBIS_MASTER_KEY_FILE";
    const VAULT_DIR: &str = "vault";
    const STATE_KEY_FILE: &str = "master.key";
    const STATE_KEY_LOCK: &str = "master.key.lock";
    const KEY_HEX_LEN: usize = KEY_BYTES * 2;
    /// 64 hex digits and a line ending.
    const FILE_LIMIT_BYTES: usize = KEY_HEX_LEN + 2;
    const DERIVE_LABEL: &[u8] = b"orbis.secret-key-vault.data-key.v1\0";

    pub(super) fn named_path() -> Option<PathBuf> {
        std::env::var_os(FILE_ENV).map(PathBuf::from)
    }

    /// 32 raw bytes, or 64 hex digits with an optional trailing newline.
    fn read(path: &Path) -> io::Result<DataKey> {
        // The permissions come from the opened file, so the path cannot be swapped in between.
        #[cfg_attr(not(unix), allow(unused_variables, reason = "the owner-only mode check exists only on Unix"))]
        let (bytes, permissions) = storage::read_with_permissions(path, FILE_LIMIT_BYTES)?;
        let bytes = Zeroizing::new(bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            const GROUP_AND_OTHER: u32 = 0o077;
            if permissions.mode() & GROUP_AND_OTHER != 0 {
                return Err(invalid(
                    "master key file must be readable by its owner only",
                ));
            }
        }
        if bytes.len() == KEY_BYTES {
            return data_key(&bytes);
        }
        let mut key = Zeroizing::new([0; KEY_BYTES]);
        hex::decode_to_slice(bytes.trim_ascii_end(), &mut *key)
            .map_err(|_| invalid("master key file must hold 32 bytes or 64 hex digits"))?;
        Ok(key)
    }

    /// A named file must already exist. The state directory key is created on first use.
    pub(super) fn for_wrap(
        state_dir: &Path,
        named: Option<&Path>,
    ) -> io::Result<(Source, DataKey)> {
        if let Some(path) = named {
            return Ok((Source::NamedFile, read(path)?));
        }
        storage::ensure_dir_no_reparse(state_dir)?;
        let dir = state_dir.join(VAULT_DIR);
        storage::private_dir(&dir, true)?;
        let _lock = storage::store_lock(&dir.join(STATE_KEY_LOCK))?;
        let path = dir.join(STATE_KEY_FILE);
        if storage::regular_exists_no_follow(&path)? {
            return Ok((Source::StateFile, read(&path)?));
        }
        let mut key: DataKey = Zeroizing::new([0; KEY_BYTES]);
        getrandom::fill(&mut *key).map_err(|_| invalid("random source unavailable"))?;
        storage::atomic_private(&path, &*key)?;
        Ok((Source::StateFile, key))
    }

    pub(super) fn for_open(
        state_dir: &Path,
        source: Source,
        named: Option<&Path>,
    ) -> io::Result<DataKey> {
        if source == Source::NamedFile {
            let path = named.ok_or_else(|| {
                invalid(format!(
                    "secret needs the master key file named by {FILE_ENV}"
                ))
            })?;
            return read(path);
        }
        let dir = state_dir.join(VAULT_DIR);
        storage::verify_dir_no_reparse(&dir)?;
        read(&dir.join(STATE_KEY_FILE))
    }

    /// One data key per context, so files never share an AES-GCM key.
    pub(super) fn derive(master: &DataKey, context: &str) -> DataKey {
        let mut mac = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, &**master));
        mac.update(DERIVE_LABEL);
        mac.update(context.as_bytes());
        let mut key = Zeroizing::new([0; KEY_BYTES]);
        key.copy_from_slice(mac.sign().as_ref());
        key
    }
}

/// DPAPI bound to the current Windows user. No UI and no machine-wide key.
#[cfg(windows)]
#[allow(unsafe_code, reason = "audited FFI module: encrypts and decrypts through DPAPI")]
mod dpapi {
    use std::{
        io,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    use zeroize::{Zeroize, Zeroizing};

    const ENTROPY_LABEL: &str = "orbis.secret-key-vault.dpapi.v2\0";

    /// Separates vault blobs from other DPAPI data of the same user. It is not secret.
    pub(super) fn entropy(context: &str) -> Vec<u8> {
        [ENTROPY_LABEL, context].concat().into_bytes()
    }

    fn blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
        Ok(CRYPT_INTEGER_BLOB {
            cbData: bytes
                .len()
                .try_into()
                .map_err(|_| io::ErrorKind::InvalidData)?,
            pbData: bytes.as_ptr().cast_mut(),
        })
    }

    pub(super) fn protect(secret: &[u8], entropy: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
        call(secret, entropy, true)
    }

    /// Empty `entropy` reads blobs written before the vault existed.
    pub(super) fn unprotect(sealed: &[u8], entropy: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
        call(sealed, entropy, false)
    }

    fn call(input: &[u8], entropy: &[u8], protect: bool) -> io::Result<Zeroizing<Vec<u8>>> {
        let input = blob(input)?;
        let entropy = blob(entropy)?;
        let entropy = if entropy.cbData == 0 {
            null()
        } else {
            &raw const entropy
        };
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: Both input blobs outlive the synchronous call, which only reads them. On
        // success DPAPI returns cbData initialized bytes that this function alone owns. They are
        // copied, wiped in place and then released once with LocalFree.
        unsafe {
            let ok = if protect {
                CryptProtectData(
                    &input,
                    null(),
                    entropy,
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    entropy,
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            };
            if ok == 0 || out.pbData.is_null() {
                return Err(io::Error::last_os_error());
            }
            let returned = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
            let copy = Zeroizing::new(returned.to_vec());
            returned.zeroize();
            LocalFree(out.pbData.cast());
            Ok(copy)
        }
    }
}

#[cfg(test)]
mod tests;
