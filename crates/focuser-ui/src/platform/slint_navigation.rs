//! Last main page for the on-demand UI. This is presentation state, kept out
//! of the protected blocking database and its portable configuration export.
use std::{fs, path::Path};

pub(super) const DASHBOARD: i32 = 3;

fn valid(page: i32) -> bool {
    matches!(page, 0..=5)
}

pub(super) fn saved_page(path: &Path) -> i32 {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .filter(|page| valid(*page))
        .unwrap_or(DASHBOARD)
}

pub(super) fn save_page(path: &Path, page: i32) -> std::io::Result<()> {
    if !valid(page) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Invalid navigation page",
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, page.to_string())
}

pub(super) fn path() -> Option<std::path::PathBuf> {
    directories::ProjectDirs::from("com", "focuser", "Focuser")
        .map(|dirs| dirs.data_local_dir().join("last-page"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_launch_and_invalid_values_fall_back_to_dashboard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last-page");
        assert_eq!(saved_page(&path), DASHBOARD);
        fs::write(&path, "unavailable").unwrap();
        assert_eq!(saved_page(&path), DASHBOARD);
        fs::write(&path, "42").unwrap();
        assert_eq!(saved_page(&path), DASHBOARD);
        fs::write(&path, "-1").unwrap();
        assert_eq!(saved_page(&path), DASHBOARD);
    }

    #[test]
    fn main_pages_survive_a_new_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last-page");
        for page in [0, 1, 2, 3, 4, 5] {
            save_page(&path, page).unwrap();
            assert_eq!(saved_page(&path), page);
        }
        assert!(save_page(&path, 9).is_err());
        assert_eq!(saved_page(&path), 5);
    }
}
