//! Per-user startup registration (Windows Run key, Linux XDG autostart) and desktop
//! instance ownership (Windows and Unix).

#[cfg(windows)]
mod windows {
    use std::{io, ptr};
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, HANDLE,
        },
        System::{Registry::*, Threading::CreateMutexW},
    };

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }
    fn check(code: u32) -> io::Result<()> {
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }
    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }

    pub fn enabled() -> io::Result<bool> {
        let mut key = ptr::null_mut();
        let code = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                wide(RUN).as_ptr(),
                0,
                KEY_QUERY_VALUE,
                &mut key,
            )
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        check(code)?;
        let key = Key(key);
        let mut size = 0;
        let code = unsafe {
            RegQueryValueExW(
                key.0,
                wide("Lanvox").as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut size,
            )
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        check(code)?;
        Ok(size > 2)
    }

    pub fn set_enabled(enabled: bool) -> io::Result<()> {
        let mut key = ptr::null_mut();
        check(unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide(RUN).as_ptr(),
                0,
                ptr::null(),
                0,
                KEY_SET_VALUE,
                ptr::null(),
                &mut key,
                ptr::null_mut(),
            )
        })?;
        let key = Key(key);
        if enabled {
            use std::os::windows::ffi::OsStrExt;
            let executable = std::env::current_exe()?;
            let command: Vec<u16> = std::iter::once(b'"' as u16)
                .chain(executable.as_os_str().encode_wide())
                .chain("\" --autostart".encode_utf16())
                .chain(Some(0))
                .collect();
            check(unsafe {
                RegSetValueExW(
                    key.0,
                    wide("Lanvox").as_ptr(),
                    0,
                    REG_SZ,
                    command.as_ptr().cast(),
                    (command.len() * 2) as u32,
                )
            })
        } else {
            let code = unsafe { RegDeleteValueW(key.0, wide("Lanvox").as_ptr()) };
            if code == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                check(code)
            }
        }
    }

    pub struct DesktopInstance(HANDLE);
    impl Drop for DesktopInstance {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    impl DesktopInstance {
        pub fn acquire() -> io::Result<Option<Self>> {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            dirs::config_dir().hash(&mut hash);
            let name = wide(&format!("Local\\LanvoxDesktop-{:x}", hash.finish()));
            Self::acquire_named(&name)
        }

        fn acquire_named(name: &[u16]) -> io::Result<Option<Self>> {
            let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            let guard = Self(handle);
            Ok((!exists).then_some(guard))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn desktop_instance_excludes_duplicates_and_releases_on_exit() {
            let name = wide(&format!(
                "Local\\LanvoxTest-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let first = DesktopInstance::acquire_named(&name).unwrap().unwrap();
            assert!(DesktopInstance::acquire_named(&name).unwrap().is_none());
            drop(first);
            assert!(DesktopInstance::acquire_named(&name).unwrap().is_some());
        }
    }
}

#[cfg(windows)]
pub use windows::*;

#[cfg(unix)]
mod unix {
    use std::io;
    use std::path::Path;

    /// Held for the life of the desktop; the advisory lock is released when the process exits.
    pub struct DesktopInstance(#[allow(dead_code)] std::fs::File);

    impl DesktopInstance {
        pub fn acquire() -> io::Result<Option<Self>> {
            let folder = dirs::config_dir()
                .ok_or_else(|| io::Error::other("pasta de configuração indisponível"))?
                .join(crate::branding::NAME);
            Self::acquire_at(&folder.join("desktop.lock"))
        }

        fn acquire_at(path: &Path) -> io::Result<Option<Self>> {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            if let Some(parent) = path.parent() {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)?;
            }
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?;
            match file.try_lock() {
                Ok(()) => Ok(Some(Self(file))),
                Err(std::fs::TryLockError::WouldBlock) => Ok(None),
                Err(std::fs::TryLockError::Error(error)) => Err(error),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn desktop_instance_excludes_duplicates_and_releases_on_exit() {
            let dir = std::env::temp_dir().join(format!(
                "lanvox-instance-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            let path = dir.join("desktop.lock");
            let first = DesktopInstance::acquire_at(&path).unwrap().unwrap();
            assert!(DesktopInstance::acquire_at(&path).unwrap().is_none());
            drop(first);
            assert!(DesktopInstance::acquire_at(&path).unwrap().is_some());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[cfg(unix)]
pub use unix::*;

/// XDG autostart entry for the current user, started with `--autostart` like on Windows.
#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::path::PathBuf;

    fn entry() -> io::Result<PathBuf> {
        Ok(dirs::config_dir()
            .ok_or_else(|| io::Error::other("pasta de configuração indisponível"))?
            .join("autostart")
            .join(format!("{}.desktop", crate::branding::LINUX_APP_ID)))
    }

    pub fn enabled() -> io::Result<bool> {
        match std::fs::symlink_metadata(entry()?) {
            Ok(metadata) => Ok(metadata.is_file()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn set_enabled(enabled: bool) -> io::Result<()> {
        let path = entry()?;
        if !enabled {
            return match std::fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        let executable = std::env::current_exe()?;
        let executable = executable
            .to_str()
            .ok_or_else(|| io::Error::other("caminho do executável não é UTF-8"))?;
        let contents = format!(
            "[Desktop Entry]\nType=Application\nName=Lanvox\nExec={} --autostart\nIcon={}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            exec_argument(executable)?,
            crate::branding::LINUX_APP_ID,
        );
        std::fs::create_dir_all(
            path.parent()
                .ok_or_else(|| io::Error::other("pasta inválida"))?,
        )?;
        let temporary = path.with_extension("desktop.tmp");
        std::fs::write(&temporary, contents)?;
        std::fs::rename(&temporary, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
    }

    /// Quotes one argument of a desktop entry `Exec` line (Desktop Entry spec, "The Exec
    /// key"): inside double quotes, `"`, `` ` ``, `$` and `\` take a backslash, which the
    /// string-value escape applied first doubles (so `$` is written `\\$` and `\` as four);
    /// `%` is doubled so no field code is expanded.
    pub fn exec_argument(argument: &str) -> io::Result<String> {
        if argument.chars().any(|c| c.is_control()) {
            return Err(io::Error::other("caminho com caracteres de controle"));
        }
        let mut quoted = String::from("\"");
        for c in argument.chars() {
            match c {
                '"' | '`' | '$' => {
                    quoted.push_str("\\\\");
                    quoted.push(c);
                }
                '\\' => quoted.push_str("\\\\\\\\"),
                '%' => quoted.push_str("%%"),
                _ => quoted.push(c),
            }
        }
        quoted.push('"');
        Ok(quoted)
    }

    #[cfg(test)]
    mod tests {
        use super::exec_argument;

        #[test]
        fn exec_arguments_are_quoted_and_escaped() {
            assert_eq!(
                exec_argument("/opt/Lanvox/lanvox").unwrap(),
                "\"/opt/Lanvox/lanvox\""
            );
            assert_eq!(
                exec_argument("/home/a b/$x`y\"z%u").unwrap(),
                "\"/home/a b/\\\\$x\\\\`y\\\\\"z%%u\""
            );
            assert_eq!(exec_argument("/a\\b").unwrap(), "\"/a\\\\\\\\b\"");
            assert!(exec_argument("/a\nb").is_err());
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::{enabled, set_enabled};
