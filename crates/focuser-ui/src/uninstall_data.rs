//! Per-account data removal. Invoked by the verified unelevated desktop child.

use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Component, Path, PathBuf, Prefix},
};

use anyhow::{Context, Result, ensure};
use windows::Win32::{
    Foundation::{BOOLEAN, HANDLE},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FileDispositionInfo, GetFileInformationByHandle,
        SetFileInformationByHandle,
    },
};

pub(super) fn remove() -> Result<()> {
    let profile = directories::BaseDirs::new().context("Windows profile is unavailable")?;
    let project = directories::ProjectDirs::from("com", "focuser", "Focuser")
        .context("Focuser's application data folder is unavailable")?;
    let data = project.data_dir();
    ensure!(
        data.starts_with(profile.home_dir()) && data != profile.home_dir(),
        "Focuser's application data is redirected outside the Windows profile"
    );
    remove_owned_files(data)
}

fn open_verified(path: &Path, directory: bool) -> Result<Option<File>> {
    let access = FILE_READ_ATTRIBUTES.0 | if directory { 0 } else { DELETE.0 };
    let file = match OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("Could not open {}", path.display()));
        }
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The file owns this handle and info is valid writable storage.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }?;
    ensure!(
        info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
            && file.metadata()?.is_dir() == directory
            && (directory || info.nNumberOfLinks == 1),
        "Unexpected item type, reparse point, or hard link at {}",
        path.display()
    );
    Ok(Some(file))
}

fn is_automatic_backup(path: &Path) -> bool {
    if !matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("json" | "tmp")
    ) {
        return false;
    }
    let Some((time, id)) = path
        .file_stem()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("Focuser-before-import-"))
        .and_then(|name| name.split_once('-'))
    else {
        return false;
    };
    time.len() == 16
        && chrono::NaiveDateTime::parse_from_str(time, "%Y%m%dT%H%M%SZ").is_ok()
        && uuid::Uuid::parse_str(id).is_ok_and(|id| id.get_version_num() == 4)
}

fn remove_owned_files(data: &Path) -> Result<()> {
    let mut components = data.components();
    ensure!(
        matches!(components.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            && components.next() == Some(Component::RootDir)
            && components
                .clone()
                .all(|part| matches!(part, Component::Normal(_))),
        "Expected a local absolute application data path"
    );

    // Hold every ancestor without write or delete sharing, and open each leaf
    // without following reparse points. Keep the verified handles until deletion.
    let mut directories = Vec::new();
    for path in data.ancestors().collect::<Vec<_>>().into_iter().rev() {
        if !path.has_root() {
            continue;
        }
        let Some(handle) = open_verified(path, true)? else {
            return Ok(());
        };
        directories.push(handle);
    }

    let backups = data.join("backups");
    let mut paths: Vec<PathBuf> = [
        "focuser.db-shm",
        "focuser.db-wal",
        "focuser.db-journal",
        "focuser.db",
        "focuser-native.log",
    ]
    .into_iter()
    .map(|name| data.join(name))
    .collect();
    if let Some(handle) = open_verified(&backups, true)? {
        directories.push(handle);
        for entry in fs::read_dir(&backups)? {
            let path = entry?.path();
            if is_automatic_backup(&path) {
                paths.push(path);
            }
        }
    }

    let mut files = Vec::new();
    for path in paths {
        if let Some(handle) = open_verified(&path, false)? {
            files.push((path, handle));
        }
    }
    for (path, file) in files {
        let disposition = FILE_DISPOSITION_INFO {
            DeleteFile: BOOLEAN(1),
        };
        // SAFETY: The verified file handle and disposition buffer remain live
        // through the call. Closing this handle completes deletion.
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        }
        .with_context(|| format!("Could not remove {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Result<Self> {
            let path =
                std::env::temp_dir().join(format!("Focuser-removal-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn removes_only_owned_files() -> Result<()> {
        let fixture = Fixture::new()?;
        let data = fixture.0.join("data");
        fs::create_dir_all(data.join("backups"))?;
        let backup = format!(
            "backups/Focuser-before-import-20261220T120000Z-{}.json",
            uuid::Uuid::new_v4()
        );
        let owned = [
            "focuser.db",
            "focuser.db-wal",
            "focuser-native.log",
            &backup,
        ];
        let unrelated = ["notes.txt", "backups/my-export.json", "../focuser.db"];
        for name in owned.into_iter().chain(unrelated) {
            fs::write(data.join(name), "fixture")?;
        }
        remove_owned_files(&data)?;
        remove_owned_files(&data)?;
        for name in owned {
            assert!(!data.join(name).try_exists()?);
        }
        for name in unrelated {
            assert!(data.join(name).try_exists()?);
        }
        Ok(())
    }

    #[test]
    fn rejects_links_before_removing_data() -> Result<()> {
        let fixture = Fixture::new()?;
        let data = fixture.0.join("data");
        let outside = fixture.0.join("outside");
        fs::create_dir(&data)?;
        fs::create_dir(&outside)?;
        let db = data.join("focuser.db");
        let other = outside.join("focuser.db");
        fs::write(&db, "Focuser")?;
        fs::write(&other, "unrelated")?;
        let junction = data.join("backups");
        let status = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "New-Item -ErrorAction Stop -ItemType Junction -Path $env:FOCUSER_TEST_LINK -Target $env:FOCUSER_TEST_DEST"])
            .env("FOCUSER_TEST_LINK", &junction)
            .env("FOCUSER_TEST_DEST", &outside)
            .status()?;
        assert!(status.success());
        assert!(remove_owned_files(&data).is_err());
        assert!(remove_owned_files(&junction.join("child")).is_err());
        fs::remove_dir(junction)?;
        fs::hard_link(&other, data.join("focuser-native.log"))?;
        assert!(remove_owned_files(&data).is_err());
        assert_eq!(fs::read_to_string(db)?, "Focuser");
        assert_eq!(fs::read_to_string(other)?, "unrelated");
        Ok(())
    }
}
