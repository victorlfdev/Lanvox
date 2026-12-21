//! At-rest credentials. DPAPI binds Windows records to the current user. On the Linux
//! desktop, records are encrypted with a key kept in the user's keyring (see `keyring`);
//! without a keyring, and on the headless host, Unix records rely on owner-only
//! permissions. Portable exports are explicit.

use std::io::{self, Read, Write};
use std::path::Path;

const MAGIC: &[u8] = b"HUDDLE-DPAPI-1\0";
/// ChaCha20-Poly1305 record whose key is in the Linux keyring: magic, nonce, ciphertext.
const KEYRING_MAGIC: &[u8] = b"LANVOX-KEYRING-1\0";
const MAX_SECRET: usize = 1024 * 1024;
const TEMP_PREFIX: &str = ".secret-";

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take((MAX_SECRET + 4097) as u64)
        .read_to_end(&mut data)?;
    if data.len() > MAX_SECRET + 4096 {
        return Err(invalid("Arquivo de credencial excede o limite."));
    }
    unprotect(&data)
}

/// Creates `path` atomically: the record is fully written and synced to a
/// temporary file, then linked into place only if `path` does not exist. A crash
/// never leaves a torn credential at `path`.
pub fn write_new(path: &Path, plain: &[u8]) -> io::Result<()> {
    let protected = protect(plain)?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let temporary = parent.join(format!("{TEMP_PREFIX}{}.tmp", rand::random::<u64>()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let written = (|| {
        let mut file = options.open(&temporary)?;
        file.write_all(&protected)?;
        file.sync_all()
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    let result = match std::fs::hard_link(&temporary, path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
            // Filesystems without hard links: rename cannot overwrite on this path.
            if path.exists() {
                Err(io::Error::from(io::ErrorKind::AlreadyExists))
            } else {
                std::fs::rename(&temporary, path)
            }
        }
        other => other,
    };
    let _ = std::fs::remove_file(&temporary);
    result
}

/// Removes temporaries left by an interrupted write. They only ever hold a
/// complete or partial copy of a record that was never published.
pub fn remove_stale_temporaries(directory: &Path, older_than: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with(TEMP_PREFIX) && name.ends_with(".tmp")) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= older_than);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub fn replace(path: &Path, plain: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Pasta de credencial inválida."))?;
    std::fs::create_dir_all(parent)?;
    let temporary = parent.join(format!("{TEMP_PREFIX}{}.tmp", rand::random::<u64>()));
    write_new(&temporary, plain)?;
    let result = std::fs::rename(&temporary, path);
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Call only after validating the decoded credential's content. An unreadable
/// or invalid file must never be silently replaced by a generated identity.
pub fn migrate_validated(path: &Path, plain: &[u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        let current = std::fs::read(path)?;
        if !current.starts_with(MAGIC) {
            if current != plain {
                return Err(invalid("A credencial foi alterada durante a leitura."));
            }
            replace(path, plain)?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        // An owner-only record from before the keyring (or written while it was missing)
        // is sealed now, as Windows does with older plain records.
        #[cfg(keyring)]
        {
            let current = std::fs::read(path)?;
            if !current.starts_with(KEYRING_MAGIC) && sealed::ready() {
                if current != plain {
                    return Err(invalid("A credencial foi alterada durante a leitura."));
                }
                replace(path, plain)?;
            }
        }
        #[cfg(not(keyring))]
        let _ = plain;
    }
    Ok(())
}

fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
    if plain.len() > MAX_SECRET {
        return Err(invalid("Credencial excede o limite."));
    }
    #[cfg(windows)]
    {
        let mut result = MAGIC.to_vec();
        result.extend(dpapi(plain, false)?);
        Ok(result)
    }
    #[cfg(not(windows))]
    {
        #[cfg(keyring)]
        if let Some(sealed) = sealed::seal(plain) {
            return Ok(sealed);
        }
        Ok(plain.to_vec())
    }
}

fn unprotect(bytes: &[u8]) -> io::Result<Vec<u8>> {
    if let Some(cipher) = bytes.strip_prefix(MAGIC) {
        #[cfg(windows)]
        {
            return dpapi(cipher, true);
        }
        #[cfg(not(windows))]
        {
            let _ = cipher;
            return Err(invalid("Credencial protegida pelo Windows. Importe uma exportação portátil na máquina de origem."));
        }
    }
    if let Some(cipher) = bytes.strip_prefix(KEYRING_MAGIC) {
        #[cfg(keyring)]
        {
            return sealed::open(cipher);
        }
        #[cfg(not(keyring))]
        {
            let _ = cipher;
            return Err(invalid("Credencial protegida pelo chaveiro do Linux. Abra-a no Lanvox desktop dessa sessão ou importe uma exportação portátil."));
        }
    }
    if bytes.len() > MAX_SECRET {
        return Err(invalid("Credencial excede o limite."));
    }
    Ok(bytes.to_vec())
}

/// Linux desktop records sealed with the keyring's key. The key is fetched once per process.
#[cfg(keyring)]
mod sealed {
    use super::{invalid, KEYRING_MAGIC, MAX_SECRET};
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305, NONCE_LEN};
    use ring::rand::{SecureRandom, SystemRandom};
    use std::io;

    enum State {
        Unknown,
        Ready([u8; crate::keyring::KEY_LEN]),
        /// No keyring in this session: new records keep owner-only permissions instead.
        Unavailable,
    }
    #[cfg(not(test))]
    static STATE: parking_lot::Mutex<State> = parking_lot::Mutex::new(State::Unknown);

    #[cfg(not(test))]
    fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut STATE.lock())
    }

    // Tests run in parallel: each thread has its own key, so one test cannot swap another's.
    #[cfg(test)]
    thread_local! {
        static STATE: std::cell::RefCell<State> = const { std::cell::RefCell::new(State::Unknown) };
    }

    #[cfg(test)]
    fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
        STATE.with(|state| f(&mut state.borrow_mut()))
    }

    fn key(create: bool) -> Result<Option<LessSafeKey>, String> {
        with_state(|state| key_in(state, create))
    }

    fn key_in(state: &mut State, create: bool) -> Result<Option<LessSafeKey>, String> {
        match &*state {
            State::Ready(key) => return Ok(Some(less_safe(key))),
            State::Unavailable if create => return Ok(None),
            _ => {}
        }
        match crate::keyring::load(create) {
            Ok(Some(key)) => {
                *state = State::Ready(key);
                Ok(Some(less_safe(&key)))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                if create {
                    *state = State::Unavailable;
                }
                Err(error)
            }
        }
    }

    fn less_safe(key: &[u8]) -> LessSafeKey {
        LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, key).expect("32-byte key"))
    }

    /// The sealed record, or `None` when no keyring is available in this session.
    pub fn seal(plain: &[u8]) -> Option<Vec<u8>> {
        let key = match key(true) {
            Ok(Some(key)) => key,
            Ok(None) => return None,
            Err(error) => {
                eprintln!("Lanvox: chaveiro indisponível, credenciais ficam só com permissão do usuário: {error}");
                return None;
            }
        };
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new().fill(&mut nonce).ok()?;
        let mut data = plain.to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(KEYRING_MAGIC),
            &mut data,
        )
        .ok()?;
        let mut record = KEYRING_MAGIC.to_vec();
        record.extend_from_slice(&nonce);
        record.extend(data);
        Some(record)
    }

    pub fn open(cipher: &[u8]) -> io::Result<Vec<u8>> {
        let denied = |reason: String| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Não foi possível abrir a credencial protegida pelo chaveiro do sistema ({reason}). Desbloqueie o chaveiro ou restaure uma exportação portátil."),
            )
        };
        let key = key(false)
            .map_err(denied)?
            .ok_or_else(|| denied("a chave não está no chaveiro".into()))?;
        if cipher.len() < NONCE_LEN {
            return Err(invalid("Credencial protegida corrompida."));
        }
        let (nonce, sealed) = cipher.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce)
            .map_err(|_| invalid("Credencial protegida corrompida."))?;
        let mut data = sealed.to_vec();
        let plain = key
            .open_in_place(nonce, Aad::from(KEYRING_MAGIC), &mut data)
            .map_err(|_| invalid("Credencial protegida corrompida ou de outro chaveiro."))?;
        if plain.len() > MAX_SECRET {
            return Err(invalid("Credencial decifrada excede o limite."));
        }
        Ok(plain.to_vec())
    }

    /// Whether new records will be sealed (creating the key if needed).
    pub fn ready() -> bool {
        matches!(key(true), Ok(Some(_)))
    }

    #[cfg(test)]
    pub fn use_key_for_tests(key: Option<[u8; crate::keyring::KEY_LEN]>) {
        with_state(|state| {
            *state = match key {
                Some(key) => State::Ready(key),
                None => State::Unknown,
            }
        });
    }
}

#[cfg(windows)]
fn dpapi(input: &[u8], decrypt: bool) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let data = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_ptr().cast_mut(),
    };
    // Kept from the previous name on purpose; see branding.rs.
    let entropy = b"Huddle private credentials v1";
    let entropy = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        if decrypt {
            CryptUnprotectData(
                &data,
                std::ptr::null_mut(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptProtectData(
                &data,
                std::ptr::null(),
                &entropy,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,
            "Não foi possível abrir a credencial protegida para este usuário do Windows. Restaure uma exportação portátil."));
    }
    if output.pbData.is_null() {
        return Err(invalid("O Windows retornou uma credencial vazia."));
    }
    let result =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        LocalFree(output.pbData.cast());
    }
    if result.len() > MAX_SECRET {
        return Err(invalid("Credencial decifrada excede o limite."));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_secret_round_trip_and_no_overwrite() {
        let path =
            std::env::temp_dir().join(format!("lanvox-secret-{}.key", rand::random::<u64>()));
        write_new(&path, b"private test credential").unwrap();
        assert_eq!(read(&path).unwrap(), b"private test credential");
        assert!(write_new(&path, b"replacement").is_err());
        #[cfg(windows)]
        assert!(!std::fs::read(&path)
            .unwrap()
            .windows(23)
            .any(|part| part == b"private test credential"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn migration_preserves_plaintext_value_and_corrupt_protection_is_rejected() {
        let path = std::env::temp_dir().join(format!(
            "lanvox-secret-migrate-{}.key",
            rand::random::<u64>()
        ));
        std::fs::write(&path, b"legacy key bytes").unwrap();
        migrate_validated(&path, b"legacy key bytes").unwrap();
        assert_eq!(read(&path).unwrap(), b"legacy key bytes");
        let corrupt = [MAGIC, b"invalid protected data"].concat();
        std::fs::write(&path, &corrupt).unwrap();
        assert!(read(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), corrupt);
        std::fs::remove_file(path).unwrap();
    }

    /// The process-wide key is shared, so every keyring case runs in this one test.
    #[cfg(keyring)]
    #[test]
    fn keyring_records_are_sealed_bound_to_the_key_and_migrated() {
        let dir = std::env::temp_dir().join(format!("lanvox-keyring-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("identity.key");
        std::fs::write(&path, b"legacy plain credential").unwrap();

        sealed::use_key_for_tests(Some([7; crate::keyring::KEY_LEN]));
        migrate_validated(&path, b"legacy plain credential").unwrap();
        let stored = std::fs::read(&path).unwrap();
        assert!(stored.starts_with(KEYRING_MAGIC));
        assert!(!stored
            .windows(23)
            .any(|part| part == b"legacy plain credential"));
        assert_eq!(read(&path).unwrap(), b"legacy plain credential");

        let mut tampered = stored.clone();
        *tampered.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &tampered).unwrap();
        assert!(read(&path).is_err());

        std::fs::write(&path, &stored).unwrap();
        sealed::use_key_for_tests(Some([8; crate::keyring::KEY_LEN]));
        assert!(read(&path).is_err());

        // Without a keyring (the test build never reaches the real one) reading fails
        // instead of guessing, and new records fall back to owner-only plain files.
        sealed::use_key_for_tests(None);
        assert!(read(&path).is_err());
        let other = dir.join("other.key");
        write_new(&other, b"plain").unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"plain");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_new_leaves_no_temporaries_and_stale_ones_are_collected() {
        let dir = std::env::temp_dir().join(format!("lanvox-secret-dir-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("a.key");
        write_new(&path, b"one").unwrap();
        assert!(write_new(&path, b"two").is_err());
        assert_eq!(read(&path).unwrap(), b"one");
        std::fs::write(dir.join(".secret-123.tmp"), b"torn").unwrap();
        std::fs::write(dir.join("keep.key"), b"x").unwrap();
        remove_stale_temporaries(&dir, std::time::Duration::from_secs(3600));
        assert!(dir.join(".secret-123.tmp").exists());
        remove_stale_temporaries(&dir, std::time::Duration::ZERO);
        assert!(!dir.join(".secret-123.tmp").exists());
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
