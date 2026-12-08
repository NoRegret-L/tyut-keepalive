// SPDX-License-Identifier: MPL-2.0

//! Platform secret storage. Only the scheduler thread accesses the store.
//! Windows/macOS use native keyrings. Linux uses an owner-only persistent file.
//! Protocol XOR is reversible, not encryption. Linux relies on OS file permissions.
use anyhow::{anyhow, bail, Result};
use std::{fs, path::Path};
use super::config::{self, Credentials};

const SERVICE: &str = crate::APP_IDENTIFIER;
const RECORD: &str = "campus-credentials";

trait Store {
    fn read(&self) -> Result<Option<String>>;
    fn write(&self, value: &str) -> Result<()>;
    fn delete(&self) -> Result<()>;
}

struct NativeStore(keyring::Entry);

impl NativeStore {
    fn open() -> Result<Self> {
        // Explicit native backend features are enabled in Cargo.toml.
        // Do not silently use keyring's mock store on unsupported platforms.
        #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        bail!("此平台没有配置系统凭据库");
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        {
            Ok(Self(keyring::Entry::new(SERVICE, RECORD)
                .map_err(|_| anyhow!("无法打开系统凭据库"))?))
        }
    }
}

impl Store for NativeStore {
    fn read(&self) -> Result<Option<String>> {
        match self.0.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => bail!("无法读取系统凭据库，请检查是否已解锁"),
        }
    }
    fn write(&self, value: &str) -> Result<()> {
        self.0.set_password(value).map_err(|_| anyhow!("系统凭据库保存失败"))
    }
    fn delete(&self) -> Result<()> {
        match self.0.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => bail!("系统凭据库删除失败，凭据可能仍然存在"),
        }
    }
}

#[cfg(target_os = "linux")]
mod local {
    use super::*;
    use anyhow::{ensure, Context};
    use std::{io::{Read, Write}, os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt}, path::PathBuf};

    pub(super) struct FileStore { dir: PathBuf }

    fn uid() -> u32 {
        // SAFETY: geteuid takes no arguments and returns the effective user ID.
        unsafe { libc::geteuid() }
    }

    fn sync_dir(dir: &Path) -> Result<()> {
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    impl FileStore {
        pub(super) fn open(legacy: &Path) -> Result<Self> {
            let parent = legacy.parent().context("缺少应用数据目录")?;
            let meta = fs::symlink_metadata(parent)?;
            ensure!(meta.is_dir() && meta.uid() == uid() && meta.mode() & 0o022 == 0,
                "应用数据目录所有权或权限不安全");
            let dir = parent.join("credentials");
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&dir) {
                Ok(()) => sync_dir(parent)?,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.into()),
            }
            let meta = fs::symlink_metadata(&dir)?;
            ensure!(meta.is_dir() && meta.uid() == uid() && meta.mode() & 0o777 == 0o700,
                "凭据目录必须归当前用户所有且权限为 700");
            Ok(Self { dir })
        }

        fn path(&self) -> PathBuf { self.dir.join("credentials.json") }

        fn check_file(meta: &fs::Metadata) -> Result<()> {
            ensure!(meta.is_file() && meta.uid() == uid() && meta.mode() & 0o777 == 0o600
                && meta.nlink() == 1, "凭据文件必须为当前用户独占的普通文件且权限为 600");
            Ok(())
        }

        fn validate_existing(&self) -> Result<()> {
            match fs::symlink_metadata(self.path()) {
                Ok(meta) => Self::check_file(&meta),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.into()),
            }
        }
    }

    impl Store for FileStore {
        fn read(&self) -> Result<Option<String>> {
            // Never follow a symlink or block on a substituted FIFO.
            let mut file = match fs::OpenOptions::new().read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(self.path()) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e).context("无法打开本地凭据文件"),
            };
            Self::check_file(&file.metadata()?)?;
            let mut value = String::new();
            file.read_to_string(&mut value).context("无法读取本地凭据文件")?;
            Ok(Some(value))
        }

        fn write(&self, value: &str) -> Result<()> {
            self.validate_existing()?;
            let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
            file.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(value.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(self.path()).map_err(|e| e.error)?;
            sync_dir(&self.dir)?;
            Ok(())
        }

        fn delete(&self) -> Result<()> {
            self.validate_existing()?;
            match fs::remove_file(self.path()) {
                Ok(()) => sync_dir(&self.dir),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.into()),
            }
        }
    }
}

fn decode(value: &str) -> Result<Credentials> {
    let value: Credentials = serde_json::from_str(value)
        .map_err(|_| anyhow!("系统凭据记录格式无效"))?;
    config::validate(&value)?;
    Ok(value)
}

fn remove_legacy(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => bail!("旧凭据文件删除失败，请检查文件权限后重试"),
    }
}

fn write_verified(store: &impl Store, value: &Credentials) -> Result<()> {
    config::validate(value)?;
    let serialized = serde_json::to_string(value)?;
    store.write(&serialized)?;
    let stored = store.read()?.ok_or_else(|| anyhow!("系统凭据保存后无法读取"))?;
    if stored != serialized {
        bail!("系统凭据写入校验失败");
    }
    Ok(())
}

fn clear_marker(legacy: &Path) -> std::path::PathBuf {
    legacy.with_file_name("credentials-clear-pending")
}
fn marker_present(legacy: &Path) -> Result<bool> {
    match fs::symlink_metadata(clear_marker(legacy)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => bail!("无法检查凭据清除状态，已停止自动认证"),
    }
}
fn mark_clear(legacy: &Path) -> Result<()> {
    // The marker contains no secret. create_new also avoids following symlinks.
    if marker_present(legacy)? { return Ok(()); }
    let file = fs::OpenOptions::new().write(true).create_new(true).open(clear_marker(legacy))
        .map_err(|_| anyhow!("无法保存清除意图，请检查文件权限"))?;
    file.sync_all().map_err(|_| anyhow!("无法持久化清除意图"))?;
    // On Unix persist the new directory entry as well.
    #[cfg(unix)]
    if let Some(dir) = legacy.parent() {
        fs::File::open(dir).and_then(|file| file.sync_all())
            .map_err(|_| anyhow!("无法持久化凭据清除状态"))?;
    }
    Ok(())
}
fn load_from(store: &impl Store, legacy: &Path) -> Result<Option<Credentials>> {
    if marker_present(legacy)? {
        // Do not retry authentication with a record the user tried to erase.
        bail!("上次凭据清除未完成，请再次清除或重新设置凭据");
    }
    if let Some(value) = store.read()? {
        let secure = decode(&value)?;
        // Resume a partially completed migration only if both records agree.
        // A conflicting legacy record requires explicit user action.
        if let Some(old) = config::read_credentials(legacy)? {
            if old.account != secure.account || old.password != secure.password {
                bail!("新旧凭据冲突，请重新设置凭据或清除凭据");
            }
            remove_legacy(legacy)?;
        }
        return Ok(Some(secure));
    }
    if let Some(old) = config::read_credentials(legacy)? {
        write_verified(store, &old)?;
        remove_legacy(legacy)?;
        return Ok(Some(old));
    }
    Ok(None)
}

fn save_to(store: &impl Store, legacy: &Path, value: &Credentials) -> Result<()> {
    write_verified(store, value)?;
    remove_legacy(legacy)?;
    remove_legacy(&clear_marker(legacy))
}

fn clear_from(store: &impl Store, legacy: &Path) -> Result<()> {
    // Remove the legacy file first, otherwise a subsequent start could migrate
    // it back into the store after a successful keyring deletion.
    mark_clear(legacy)?;
    remove_legacy(legacy)?;
    store.delete()?;
    if store.read()?.is_some() {
        bail!("凭据删除校验失败，请重新清除");
    }
    remove_legacy(&clear_marker(legacy))
}

#[cfg(not(target_os = "linux"))]
pub fn load(legacy: &Path) -> Result<Option<Credentials>> {
    load_from(&NativeStore::open()?, legacy)
}
#[cfg(not(target_os = "linux"))]
pub fn save(legacy: &Path, value: &Credentials) -> Result<()> {
    save_to(&NativeStore::open()?, legacy, value)
}
#[cfg(not(target_os = "linux"))]
pub fn clear(legacy: &Path) -> Result<()> {
    mark_clear(legacy)?;
    clear_from(&NativeStore::open()?, legacy)
}

// Linux never queries Secret Service on startup or during normal setup/clear.
// Do not automatically resurrect old keyring/config.enc records after clear.
#[cfg(target_os = "linux")]
pub fn load(legacy: &Path) -> Result<Option<Credentials>> {
    let store = local::FileStore::open(legacy)?;
    if marker_present(legacy)? {
        bail!("上次凭据清除未完成，请再次清除或重新设置凭据");
    }
    store.read()?.map(|value| decode(&value)).transpose()
}
#[cfg(target_os = "linux")]
pub fn save(legacy: &Path, value: &Credentials) -> Result<()> {
    save_to(&local::FileStore::open(legacy)?, legacy, value)
}
#[cfg(target_os = "linux")]
pub fn clear(legacy: &Path) -> Result<()> {
    let store = local::FileStore::open(legacy)?;
    clear_from(&store, legacy)
}

// Explicit offline migration only. The user may instead run setup without
// touching the old keyring. Never overwrite a new-format record or revive a
// pending clear. Delete the source only after durable verified destination.
#[cfg(target_os = "linux")]
pub fn migrate_native(legacy: &Path) -> Result<()> {
    use anyhow::Context;
    let store = local::FileStore::open(legacy)?;
    anyhow::ensure!(!marker_present(legacy)?, "存在未完成的清除操作，请使用 setup");
    anyhow::ensure!(store.read()?.is_none(), "本地凭据已存在，不允许迁移覆盖");
    let native = NativeStore::open()?;
    let raw = native.read()?.context("旧密钥库中没有凭据，请使用 setup")?;
    let value = decode(&raw)?;
    if let Some(old) = config::read_credentials(legacy)? {
        anyhow::ensure!(old.account == value.account && old.password == value.password,
            "旧凭据记录冲突，请使用 setup");
    }
    save_to(&store, legacy, &value)?;
    native.delete().context("本地凭据已迁移，但旧密钥库记录未删除；可稍后执行 clear-legacy-credentials")?;
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn clear_native() -> Result<()> {
    let store = NativeStore::open()?;
    store.delete()?;
    anyhow::ensure!(store.read()?.is_none(), "旧密钥库记录删除校验失败");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    #[derive(Default)]
    struct FakeStore {
        value: RefCell<Option<String>>,
        fail_write: Cell<bool>,
        wrong_readback: Cell<bool>,
        fail_delete: Cell<bool>,
    }
    impl Store for FakeStore {
        fn read(&self) -> Result<Option<String>> {
            Ok(self.value.borrow().clone())
        }
        fn write(&self, value: &str) -> Result<()> {
            if self.fail_write.get() { bail!("test store unavailable"); }
            *self.value.borrow_mut() = Some(if self.wrong_readback.get() {
                "{}".into()
            } else { value.into() });
            Ok(())
        }
        fn delete(&self) -> Result<()> {
            if self.fail_delete.get() { bail!("test delete failed"); }
            *self.value.borrow_mut() = None;
            Ok(())
        }
    }
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "tyut-credential-test-{}-{}", std::process::id(), rand::random::<u64>()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn legacy(&self) -> std::path::PathBuf { self.0.join("config.enc") }
    }
    impl Drop for Temp {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    fn credential(account: &str) -> Credentials {
        Credentials {
            account: config::xor_encode(account),
            password: config::xor_encode("test-password"),
            saved_at: None,
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_private_file_persists_and_clear_never_resurrects_legacy() {
        use std::os::unix::fs::MetadataExt;
        let temp = Temp::new();
        let legacy = temp.legacy();
        let old = credential("old-account");
        fs::write(&legacy, serde_json::to_string(&old).unwrap()).unwrap();
        assert!(load(&legacy).unwrap().is_none()); // no implicit migration
        let value = credential("new-account");
        save(&legacy, &value).unwrap();
        let path = temp.0.join("credentials/credentials.json");
        assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert!(load(&legacy).unwrap().as_ref() == Some(&value));
        assert!(!legacy.exists());
        save(&legacy, &old).unwrap();
        assert!(load(&legacy).unwrap().as_ref() == Some(&old));
        clear(&legacy).unwrap();
        assert!(!path.exists());
        fs::write(&legacy, serde_json::to_string(&old).unwrap()).unwrap();
        assert!(load(&legacy).unwrap().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_rejects_unsafe_permissions_and_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let temp = Temp::new();
        let legacy = temp.legacy();
        let value = credential("test-account");
        save(&legacy, &value).unwrap();
        let path = temp.0.join("credentials/credentials.json");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load(&legacy).is_err());
        assert!(save(&legacy, &value).is_err());
        assert!(clear(&legacy).is_err());
        fs::remove_file(&path).unwrap();
        let target = temp.0.join("target");
        fs::write(&target, b"untouched").unwrap();
        symlink(&target, &path).unwrap();
        assert!(load(&legacy).is_err());
        assert!(save(&legacy, &value).is_err());
        assert!(clear(&legacy).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"untouched");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_refuses_symlinked_credential_directory() {
        use std::os::unix::fs::symlink;
        let temp = Temp::new();
        let target = tempfile::tempdir().unwrap();
        symlink(target.path(), temp.0.join("credentials")).unwrap();
        assert!(load(&temp.legacy()).is_err());
        assert!(save(&temp.legacy(), &credential("test")).is_err());
    }

    #[test]
    fn migration_verifies_then_removes_legacy() {
        let temp = Temp::new();
        let legacy = temp.legacy();
        let old = credential("old-account");
        fs::write(&legacy, serde_json::to_string(&old).unwrap()).unwrap();
        let store = FakeStore::default();
        assert!(load_from(&store, &legacy).unwrap().as_ref() == Some(&old));
        assert!(!legacy.exists());
        assert!(load_from(&store, &legacy).unwrap().as_ref() == Some(&old));
    }
    #[test]
    fn failed_migration_preserves_original() {
        let temp = Temp::new();
        let legacy = temp.legacy();
        let raw = serde_json::to_string(&credential("old-account")).unwrap();
        fs::write(&legacy, &raw).unwrap();
        let store = FakeStore::default();
        store.fail_write.set(true);
        assert!(load_from(&store, &legacy).is_err());
        assert_eq!(fs::read_to_string(&legacy).unwrap(), raw);
        store.fail_write.set(false);
        store.wrong_readback.set(true);
        assert!(load_from(&store, &legacy).is_err());
        assert_eq!(fs::read_to_string(&legacy).unwrap(), raw);
    }
    #[test]
    fn interrupted_clear_blocks_load_until_explicit_retry() {
        let temp = Temp::new();
        let legacy = temp.legacy();
        let store = FakeStore::default();
        save_to(&store, &legacy, &credential("old-account")).unwrap();
        store.fail_delete.set(true);
        assert!(clear_from(&store, &legacy).is_err());
        assert!(marker_present(&legacy).unwrap());
        assert!(load_from(&store, &legacy).is_err());
        store.fail_delete.set(false);
        clear_from(&store, &legacy).unwrap();
        assert!(load_from(&store, &legacy).unwrap().is_none());
        assert!(!marker_present(&legacy).unwrap());
    }
    #[test]
    fn explicit_save_resolves_interrupted_clear() {
        let temp = Temp::new();
        let legacy = temp.legacy();
        let store = FakeStore::default();
        mark_clear(&legacy).unwrap();
        let new = credential("new-account");
        save_to(&store, &legacy, &new).unwrap();
        assert!(load_from(&store, &legacy).unwrap().as_ref() == Some(&new));
    }
    #[test]
    fn account_switch_replaces_record_and_clear_does_not_resurrect_it() {
        let temp = Temp::new();
        let legacy = temp.legacy();
        let store = FakeStore::default();
        let old = credential("old-account");
        let new = credential("new-account");
        fs::write(&legacy, serde_json::to_string(&old).unwrap()).unwrap();
        save_to(&store, &legacy, &new).unwrap();
        assert!(load_from(&store, &legacy).unwrap().as_ref() == Some(&new));
        clear_from(&store, &legacy).unwrap();
        assert!(load_from(&store, &legacy).unwrap().is_none());
    }
}
