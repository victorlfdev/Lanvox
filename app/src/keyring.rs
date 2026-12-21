//! Linux desktop: the key that encrypts credential files is kept in the user's keyring
//! through the Secret Service API (KWallet, GNOME Keyring, KeePassXC...), so a copy of the
//! data folder alone does not reveal identities, as DPAPI does on Windows.
//!
//! The secret travels in a "plain" session: the session bus only connects this user's own
//! processes, and the keyring itself does the same for local clients.

use std::collections::HashMap;
use std::time::Duration;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SERVICE: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE_INTERFACE: &str = "org.freedesktop.Secret.Service";
const LABEL: &str = "Lanvox: chave das credenciais locais";
/// How long an unlock prompt may stay open before the operation gives up.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);
pub const KEY_LEN: usize = 32;

/// (session, parameters, value, content type), the Secret Service `Secret` struct.
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn attributes() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("application", "lanvox"),
        ("lanvox-purpose", "credential-key-v1"),
    ])
}

fn failed(context: &str) -> impl Fn(zbus::Error) -> String + '_ {
    move |error| format!("{context}: {error}")
}

struct Session {
    connection: Connection,
    service: Proxy<'static>,
    path: OwnedObjectPath,
}

impl Session {
    fn open() -> Result<Self, String> {
        let connection = Connection::session().map_err(failed("barramento de sessão"))?;
        let service = Proxy::new(&connection, SERVICE, SERVICE_PATH, SERVICE_INTERFACE)
            .map_err(failed("Secret Service"))?;
        let (_, path): (OwnedValue, OwnedObjectPath) = service
            .call("OpenSession", &("plain", Value::from("")))
            .map_err(failed("Secret Service indisponível"))?;
        Ok(Self {
            connection,
            service,
            path,
        })
    }

    fn proxy(
        &self,
        path: &OwnedObjectPath,
        interface: &'static str,
    ) -> Result<Proxy<'static>, String> {
        Proxy::new(&self.connection, SERVICE, path.clone(), interface)
            .map_err(failed("Secret Service"))
    }

    /// Unlocks `objects`, asking the user through the keyring's own prompt if needed.
    fn unlock(&self, objects: Vec<OwnedObjectPath>) -> Result<(), String> {
        if objects.is_empty() {
            return Ok(());
        }
        let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = self
            .service
            .call("Unlock", &(objects,))
            .map_err(failed("desbloqueio do chaveiro"))?;
        self.prompt(prompt)
    }

    fn prompt(&self, path: OwnedObjectPath) -> Result<(), String> {
        if path.as_str() == "/" {
            return Ok(());
        }
        let prompt = Proxy::new(
            &self.connection,
            SERVICE,
            path.clone(),
            "org.freedesktop.Secret.Prompt",
        )
        .map_err(failed("aviso do chaveiro"))?;
        let mut completed = prompt
            .receive_signal("Completed")
            .map_err(failed("aviso do chaveiro"))?;
        prompt
            .call::<_, _, ()>("Prompt", &("",))
            .map_err(failed("aviso do chaveiro"))?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let dismissed = completed
                .next()
                .and_then(|message| message.body().deserialize::<(bool, OwnedValue)>().ok())
                .is_none_or(|(dismissed, _)| dismissed);
            let _ = tx.send(dismissed);
        });
        match rx.recv_timeout(PROMPT_TIMEOUT) {
            Ok(false) => Ok(()),
            Ok(true) => Err("o desbloqueio do chaveiro foi recusado".into()),
            Err(_) => {
                let _ = prompt.call::<_, _, ()>("Dismiss", &());
                Err("o chaveiro não foi desbloqueado a tempo".into())
            }
        }
    }

    /// The key, if this user's keyring already holds one.
    fn find(&self) -> Result<Option<Vec<u8>>, String> {
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = self
            .service
            .call("SearchItems", &(attributes(),))
            .map_err(failed("busca no chaveiro"))?;
        let mut items: Vec<_> = unlocked.into_iter().chain(locked.iter().cloned()).collect();
        if items.is_empty() {
            return Ok(None);
        }
        self.unlock(locked)?;
        // Creation is serialized, so there is normally one item; pick the same one every time.
        items.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        let item = self.proxy(&items[0], "org.freedesktop.Secret.Item")?;
        let (_, _, value, _): Secret = item
            .call("GetSecret", &(self.path.clone(),))
            .map_err(failed("leitura do chaveiro"))?;
        Ok(Some(value))
    }

    fn create(&self, key: &[u8]) -> Result<(), String> {
        let collection: OwnedObjectPath = self
            .service
            .call("ReadAlias", &("default",))
            .map_err(failed("coleção do chaveiro"))?;
        if collection.as_str() == "/" {
            return Err("o chaveiro não tem uma coleção padrão".into());
        }
        self.unlock(vec![collection.clone()])?;
        let properties: HashMap<&str, Value> = HashMap::from([
            ("org.freedesktop.Secret.Item.Label", Value::from(LABEL)),
            (
                "org.freedesktop.Secret.Item.Attributes",
                Value::from(attributes()),
            ),
        ]);
        let secret: Secret = (
            self.path.clone(),
            Vec::new(),
            key.to_vec(),
            "application/octet-stream".into(),
        );
        let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = self
            .proxy(&collection, "org.freedesktop.Secret.Collection")?
            .call("CreateItem", &(properties, secret, false))
            .map_err(failed("gravação no chaveiro"))?;
        self.prompt(prompt)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(session) = self.proxy(&self.path, "org.freedesktop.Secret.Session") {
            let _ = session.call::<_, _, ()>("Close", &());
        }
    }
}

/// Reads the credential key; with `create`, makes and stores one when there is none yet.
/// `Ok(None)` means the keyring holds no key and `create` was false.
pub fn load(create: bool) -> Result<Option<[u8; KEY_LEN]>, String> {
    // Tests never touch the developer's real keyring.
    if cfg!(test) {
        let _ = create;
        return Err("chaveiro desativado nos testes".into());
    }
    let session = Session::open()?;
    let found = match session.find()? {
        Some(value) => Some(value),
        None if create => {
            // Another process of this user (a host started from the same binary) may be
            // creating it too: decide under a lock and look again.
            let _guard = creation_lock()?;
            match session.find()? {
                Some(value) => Some(value),
                None => {
                    let key = random_key()?;
                    session.create(&key)?;
                    Some(key.to_vec())
                }
            }
        }
        None => None,
    };
    found
        .map(|value| {
            value
                .try_into()
                .map_err(|_| "a chave no chaveiro tem tamanho inválido".to_string())
        })
        .transpose()
}

fn random_key() -> Result<[u8; KEY_LEN], String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut key = [0u8; KEY_LEN];
    SystemRandom::new()
        .fill(&mut key)
        .map_err(|_| "gerador aleatório indisponível".to_string())?;
    Ok(key)
}

fn creation_lock() -> Result<std::fs::File, String> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let folder = dirs::config_dir()
        .ok_or("pasta de configuração indisponível")?
        .join(crate::branding::NAME);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .map_err(|e| e.to_string())?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(folder.join("keyring.lock"))
        .map_err(|e| e.to_string())?;
    file.lock().map_err(|e| e.to_string())?;
    Ok(file)
}
