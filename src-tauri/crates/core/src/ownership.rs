// SPDX-License-Identifier: MPL-2.0

//! OS-owned exclusive lock. Keep the inode/file: deleting a held lock can
//! create two independent locks on Unix. The OS releases it on process exit.
use anyhow::{Context, Result};
use std::{fs::{self, File, OpenOptions}, path::Path};

pub struct ServiceLock { _file: File }

impl ServiceLock {
    pub fn acquire(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(dir.join("service.lock"))?;
        file.try_lock().map_err(|_| anyhow::anyhow!(
            "保活实例已运行或无法锁定数据目录，请先退出其他实例"
        )).context("无法获取保活服务所有权")?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lock_survives_file_and_is_released_on_drop() {
        let dir = std::env::temp_dir().join(format!("tyut-lock-{}-{}", std::process::id(), rand::random::<u64>()));
        let first = ServiceLock::acquire(&dir).unwrap();
        assert!(ServiceLock::acquire(&dir).is_err());
        drop(first);
        let second = ServiceLock::acquire(&dir).unwrap();
        drop(second);
        assert!(dir.join("service.lock").is_file());
        fs::remove_dir_all(dir).unwrap();
    }
}
