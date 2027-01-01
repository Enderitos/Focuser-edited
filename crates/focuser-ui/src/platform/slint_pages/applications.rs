//! Applications state belongs to the temporary Slint child.
use super::*;
use crate::platform::slint_websites::{ApplicationRow, DiscoveredApp};
use focuser_common::{
    appicon::{Icon, Loader},
    types::{AppMatchType, AppRule},
};
use std::{
    collections::{HashMap, HashSet},
    os::windows::fs::MetadataExt,
    path::{Component, Path, Prefix},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

const MAX_ICONS: usize = 48;
const MAX_RESULTS: usize = 256;
type Scan = Result<Vec<String>, &'static str>;
type IconReplies = Arc<Mutex<Vec<(String, ExecutableMetadata)>>>;

#[derive(Default)]
struct ExecutableMetadata {
    description: Option<String>,
    icon: Option<Icon>,
}

#[derive(Default)]
pub(super) struct Applications {
    rules: Vec<AppRule>,
    rows: Rc<VecModel<ApplicationRow>>,
    discovery_rows: Rc<VecModel<DiscoveredApp>>,
    icons: HashMap<String, slint::Image>,
    descriptions: HashMap<String, String>,
    icon_requests: Option<mpsc::Sender<String>>,
    icons_ready: IconReplies,
    discovered: Vec<String>,
    scan_ready: Arc<Mutex<Option<Scan>>>,
    cancelled: Arc<AtomicBool>,
    query: String,
    discovery_query: String,
}

impl Drop for Applications {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Applications {
    pub(super) fn refresh(&mut self, view: &WebsitesWindow, state: &Backend, id: Option<EntityId>) {
        view.set_application_rows(self.rows.clone().into());
        view.set_discovered_apps(self.discovery_rows.clone().into());
        let result = id
            .map(|id| state.call(Request::ApplicationRules { id }))
            .transpose();
        view.set_app_rules_error(
            result
                .as_ref()
                .err()
                .map_or_else(Default::default, |error| error.as_str().into()),
        );
        self.rules = result.ok().flatten().unwrap_or_default();
        self.publish(view);
    }

    fn publish(&self, view: &WebsitesWindow) {
        self.publish_rules();
        self.publish_discovery(view);
    }

    fn publish_rules(&self) {
        let rows = self
            .rules
            .iter()
            .filter_map(|rule| {
                let (mode, target) = describe(&rule.match_type);
                let name = match rule.match_type {
                    AppMatchType::ExecutablePath(_) | AppMatchType::ExecutableName(_) => {
                        display_name(target)
                    }
                    _ => target,
                };
                let key = match rule.match_type {
                    AppMatchType::ExecutablePath(_) => self
                        .discovered
                        .iter()
                        .find(|path| path.eq_ignore_ascii_case(target))
                        .cloned()
                        .unwrap_or_default(),
                    AppMatchType::ExecutableName(_) => {
                        system_executable(target).unwrap_or_default()
                    }
                    _ => String::new(),
                };
                let name = self.descriptions.get(&key).map_or(name, String::as_str);
                if !self.query.is_empty()
                    && !target.to_lowercase().contains(&self.query)
                    && !name.to_lowercase().contains(&self.query)
                {
                    return None;
                }
                Some(ApplicationRow {
                    id: rule.id.to_string().into(),
                    target: target.into(),
                    name: name.into(),
                    mode: if rule.enabled {
                        mode.into()
                    } else {
                        format!("{mode} · Disabled").into()
                    },
                    allowance_kind: match rule.match_type {
                        AppMatchType::ExecutableName(_) => 0,
                        AppMatchType::ExecutablePath(_) => 1,
                        AppMatchType::WindowTitle(_) => 2,
                        AppMatchType::ExecutableFolder {
                            include_subfolders, ..
                        } => {
                            if include_subfolders {
                                4
                            } else {
                                3
                            }
                        }
                        AppMatchType::BundleId(_) => -1,
                    },
                    icon: self.icons.get(&key).cloned().unwrap_or_default(),
                    icon_key: key.into(),
                })
            })
            .collect();
        super::sync_rows(&self.rows, rows, |a, b| a.id == b.id);
    }

    fn publish_discovery(&self, view: &WebsitesWindow) {
        if self.discovered.is_empty() {
            if self.discovery_rows.row_count() > 0 {
                self.discovery_rows.set_vec(Vec::new());
            }
            return;
        }
        let mut paths = HashMap::new();
        let mut names = HashSet::new();
        for rule in &self.rules {
            match &rule.match_type {
                AppMatchType::ExecutablePath(path) => {
                    *paths.entry(path.to_lowercase()).or_insert(false) |= rule.enabled;
                }
                AppMatchType::ExecutableName(name) if rule.enabled => {
                    names.insert(focuser_common::process::running_name(name).to_lowercase());
                }
                _ => {}
            }
        }
        let discovery = self
            .discovered
            .iter()
            .filter_map(|path| {
                let folded_path = path.to_lowercase();
                let name = self
                    .descriptions
                    .get(path)
                    .map_or_else(|| display_name(path), String::as_str);
                if !self.discovery_query.is_empty()
                    && !folded_path.contains(&self.discovery_query)
                    && !name.to_lowercase().contains(&self.discovery_query)
                {
                    return None;
                }
                let exe_name = Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("");
                let path_rule = paths.get(&folded_path);
                Some(DiscoveredApp {
                    path: path.as_str().into(),
                    name: name.into(),
                    covered: path_rule.copied().unwrap_or(false)
                        || names.contains(&exe_name.to_lowercase())
                        || self.rules.iter().any(|rule| {
                            rule.enabled
                                && matches!(rule.match_type, AppMatchType::ExecutableFolder { .. })
                                && rule.matches_process(exe_name, Some(path), None)
                        }),
                    duplicate: path_rule.is_some(),
                    icon: self.icons.get(path).cloned().unwrap_or_default(),
                })
            })
            .collect();
        super::sync_rows(&self.discovery_rows, discovery, |a, b| a.path == b.path);
        // Keep the view's status and result model independent of rule filtering.
        debug_assert!(view.get_discovered_apps().row_count() <= MAX_RESULTS);
    }

    pub(super) fn has_rule(&self, rule: &AppMatchType) -> bool {
        self.rules
            .iter()
            .any(|existing| equivalent(&existing.match_type, rule))
    }

    pub(super) fn search(&mut self, view: &WebsitesWindow, query: &str, discovery: bool) {
        let query = query.trim().to_lowercase();
        if discovery {
            if self.discovery_query != query {
                self.discovery_query = query;
                self.publish_discovery(view);
            }
        } else if self.query != query {
            self.query = query;
            self.publish_rules();
        }
    }

    pub(super) fn discover(&mut self, view: &WebsitesWindow) {
        if view.get_app_discovery_busy() {
            return;
        }
        let weak = view.as_weak();
        let ready = self.scan_ready.clone();
        let cancelled = self.cancelled.clone();
        view.set_app_discovery_busy(true);
        view.set_app_discovery_notice("Scanning standard install folders…".into());
        let result = std::thread::Builder::new()
            .name("focuser-app-discovery".into())
            .spawn(move || {
                let result = discover(discovery_roots(), &cancelled);
                if !cancelled.load(Ordering::Relaxed) {
                    *ready.lock().unwrap_or_else(|error| error.into_inner()) = Some(result);
                    let _ = weak.upgrade_in_event_loop(|view| view.invoke_app_discovery_ready());
                }
            });
        if result.is_err() {
            view.set_app_discovery_busy(false);
            view.set_app_discovery_notice(
                "Could not start discovery. Try Refresh again or use Browse.".into(),
            );
        }
    }

    pub(super) fn finish_discovery(&mut self, view: &WebsitesWindow) {
        let result = self
            .scan_ready
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let Some(result) = result else { return };
        view.set_app_discovery_busy(false);
        match result {
            Ok(paths) => {
                self.discovered = paths;
                view.set_app_discovery_notice(if self.discovered.is_empty() {
                    "No executables found in standard install folders. Use Browse for other locations."
                } else {
                    "Scans standard install folders only. Use Browse for other locations."
                }.into());
                if view.get_page() == navigation::APPLICATIONS {
                    self.publish(view);
                }
            }
            Err(error) => view.set_app_discovery_notice(error.into()),
        }
    }

    pub(super) fn discovered_rule(&self, path: &str) -> Option<AppMatchType> {
        self.discovered
            .iter()
            .find(|entry| entry.as_str() == path)
            .map(|entry| AppMatchType::ExecutablePath(entry.clone()))
    }

    pub(super) fn request_icon(&mut self, view: &WebsitesWindow, key: &str) {
        if key.is_empty() || self.icons.len() >= MAX_ICONS || self.icons.contains_key(key) {
            return;
        }
        if !self.discovered.iter().any(|path| path == key)
            && system_executable(
                Path::new(key)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(""),
            )
            .as_deref()
                != Some(key)
        {
            return;
        }
        if self.icon_requests.is_none() {
            let (send, receive) = mpsc::channel::<String>();
            let ready = self.icons_ready.clone();
            let cancelled = self.cancelled.clone();
            let weak = view.as_weak();
            if std::thread::Builder::new()
                .name("focuser-app-icons".into())
                .spawn(move || {
                    while let Ok(key) = receive.recv() {
                        if cancelled.load(Ordering::Relaxed) {
                            break;
                        }
                        let metadata = executable_metadata(Path::new(&key)).unwrap_or_default();
                        let mut messages = ready.lock().unwrap_or_else(|error| error.into_inner());
                        messages.push((key, metadata));
                        if messages.len() == 1 {
                            let _ =
                                weak.upgrade_in_event_loop(|view| view.invoke_app_icons_ready());
                        }
                    }
                })
                .is_err()
            {
                return;
            }
            self.icon_requests = Some(send);
        }
        if self
            .icon_requests
            .as_ref()
            .is_some_and(|send| send.send(key.to_owned()).is_ok())
        {
            // Cache misses as well as hits. At most 48 requests per window.
            self.icons.insert(key.to_owned(), slint::Image::default());
        }
    }

    pub(super) fn finish_icons(&mut self, view: &WebsitesWindow) {
        let messages = std::mem::take(
            &mut *self
                .icons_ready
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        let mut changed = false;
        for (key, metadata) in messages {
            if let Some(description) = metadata.description {
                self.descriptions.insert(key.clone(), description);
                changed = true;
            }
            if let Some(icon) = metadata.icon {
                let pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                    &icon.rgba,
                    icon.width,
                    icon.height,
                );
                self.icons.insert(key, slint::Image::from_rgba8(pixels));
                changed = true;
            }
        }
        if changed && view.get_page() == navigation::APPLICATIONS {
            self.publish(view);
        }
    }
}

fn display_name(target: &str) -> &str {
    Path::new(target)
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or(target)
}

fn equivalent(a: &AppMatchType, b: &AppMatchType) -> bool {
    match (a, b) {
        (AppMatchType::ExecutableName(a), AppMatchType::ExecutableName(b)) => {
            focuser_common::process::running_name(a).to_lowercase()
                == focuser_common::process::running_name(b).to_lowercase()
        }
        (AppMatchType::ExecutablePath(a), AppMatchType::ExecutablePath(b))
        | (AppMatchType::WindowTitle(a), AppMatchType::WindowTitle(b)) => {
            a.to_lowercase() == b.to_lowercase()
        }
        (
            AppMatchType::ExecutableFolder {
                path: a,
                include_subfolders: sa,
            },
            AppMatchType::ExecutableFolder {
                path: b,
                include_subfolders: sb,
            },
        ) => {
            sa == sb
                && focuser_common::block::normalized_windows_path(a)
                    .zip(focuser_common::block::normalized_windows_path(b))
                    .is_some_and(|(a, b)| a == b)
        }
        _ => false,
    }
}

fn system_executable(target: &str) -> Option<String> {
    let path = Path::new(target);
    if path.file_name()?.to_str()? != target || !path.extension()?.eq_ignore_ascii_case("exe") {
        return None;
    }
    Some(
        PathBuf::from(std::env::var_os("SystemRoot")?)
            .join("System32")
            .join(path)
            .into_os_string()
            .into_string()
            .ok()?,
    )
}

fn discovery_roots() -> Vec<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(|key| {
            let path = PathBuf::from(std::env::var_os(key)?);
            Some(if key == "LOCALAPPDATA" {
                path.join("Programs")
            } else {
                path
            })
        })
        .collect()
}

fn verified_local_path(path: &Path, directory: bool) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::{
        Storage::FileSystem::GetDriveTypeW, System::WindowsProgramming::DRIVE_FIXED,
    };
    use windows::core::PCWSTR;
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else {
        return None;
    };
    if !matches!(prefix.kind(), Prefix::Disk(_)) || parts.next()? != Component::RootDir {
        return None;
    }
    let mut local = PathBuf::from(prefix.as_os_str());
    local.push(r"\");
    let drive: Vec<_> = local.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: The NUL-terminated root points to an ordinary drive letter.
    if unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) } != DRIVE_FIXED {
        return None;
    }
    for part in parts {
        let Component::Normal(name) = part else {
            return None;
        };
        if name.to_string_lossy().contains([':', '\0']) {
            return None;
        }
        local.push(name);
        let metadata = std::fs::symlink_metadata(&local).ok()?;
        if metadata.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    let metadata = std::fs::symlink_metadata(&local).ok()?;
    (if directory {
        metadata.is_dir()
    } else {
        metadata.is_file() && local.extension()?.eq_ignore_ascii_case("exe")
    })
    .then_some(local)
}

fn executable_metadata(path: &Path) -> Option<ExecutableMetadata> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let path = verified_local_path(path, false)?;
    // Pin the directory entries while the resource APIs use the validated path.
    // Open reparse points themselves and fail closed if any entry changed.
    let mut handles = Vec::new();
    for entry in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .share_mode(if entry == path {
                FILE_SHARE_READ.0
            } else {
                (FILE_SHARE_READ | FILE_SHARE_WRITE).0
            })
            .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
            .open(entry)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if metadata.file_attributes() & 0x400 != 0 || (entry == path && !metadata.is_file()) {
            return None;
        }
        handles.push(file);
    }
    Some(ExecutableMetadata {
        description: file_description(&path),
        icon: Loader::local_executable_pixels(&path),
    })
}

fn file_description(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_VER_GET_NEUTRAL, GetFileVersionInfoExW, GetFileVersionInfoSizeExW, VerQueryValueW,
    };
    use windows::core::{PCWSTR, w};
    let filename: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut unused = 0;
    // SAFETY: The local filename is NUL terminated. Only resources in this
    // file are requested. The second call writes to a sized, aligned buffer.
    let size = unsafe {
        GetFileVersionInfoSizeExW(FILE_VER_GET_NEUTRAL, PCWSTR(filename.as_ptr()), &mut unused)
    };
    if !(1..=64 * 1024).contains(&size) {
        return None;
    }
    let mut buffer = vec![0u32; (size as usize).div_ceil(4)];
    unsafe {
        GetFileVersionInfoExW(
            FILE_VER_GET_NEUTRAL,
            PCWSTR(filename.as_ptr()),
            0,
            size,
            buffer.as_mut_ptr().cast(),
        )
    }
    .ok()?;
    let query = |key: PCWSTR, unit_size: usize| {
        let mut pointer = std::ptr::null_mut();
        let mut length = 0;
        // SAFETY: The version buffer and terminated key live through the call.
        let ok = unsafe { VerQueryValueW(buffer.as_ptr().cast(), key, &mut pointer, &mut length) };
        let start = pointer as usize;
        let byte_count = (length as usize).checked_mul(unit_size)?;
        let base = buffer.as_ptr() as usize;
        if !ok.as_bool() || start < base || start.checked_add(byte_count)? > base + size as usize {
            return None;
        }
        // SAFETY: The reported byte range was checked against the live buffer.
        Some(unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), byte_count) })
    };
    let translations = query(w!(r"\VarFileInfo\Translation"), 1).unwrap_or_default();
    translations
        .chunks_exact(4)
        .take(4)
        .map(|pair| {
            (
                u16::from_le_bytes([pair[0], pair[1]]),
                u16::from_le_bytes([pair[2], pair[3]]),
            )
        })
        .chain([(0x0409, 0x04b0)])
        .find_map(|(language, codepage)| {
            let key: Vec<_> =
                format!(r"\StringFileInfo\{language:04x}{codepage:04x}\FileDescription")
                    .encode_utf16()
                    .chain([0])
                    .collect();
            let text = query(PCWSTR(key.as_ptr()), 2)?;
            let units = text
                .chunks_exact(2)
                .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
                .take_while(|&unit| unit != 0)
                .take(128);
            let text: String = char::decode_utf16(units)
                .flatten()
                .filter(|ch| !ch.is_control())
                .collect();
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        })
}

fn describe(rule: &AppMatchType) -> (&'static str, &str) {
    match rule {
        AppMatchType::ExecutableName(v) => ("Executable name", v),
        AppMatchType::ExecutablePath(v) => ("Full executable path", v),
        AppMatchType::WindowTitle(v) => ("Window title contains", v),
        AppMatchType::ExecutableFolder {
            path,
            include_subfolders,
        } => (
            if *include_subfolders {
                "Executable folder and subfolders"
            } else {
                "Executable folder"
            },
            path,
        ),
        AppMatchType::BundleId(v) => ("Unsupported legacy bundle ID", v),
    }
}

pub(super) fn rule(kind: i32, value: &str) -> Result<AppMatchType, &'static str> {
    let value = value.trim();
    if value.is_empty() || value.len() > 32768 || value.contains('\0') {
        return Err("Enter a valid application target.");
    }
    match kind {
        0 => Ok(AppMatchType::ExecutableName(value.to_owned())),
        1 => Ok(AppMatchType::ExecutablePath(value.to_owned())),
        2 => Ok(AppMatchType::WindowTitle(value.to_owned())),
        3 | 4 => {
            focuser_common::block::normalized_windows_path(value)
                .ok_or("Enter an absolute Windows executable folder.")?;
            Ok(AppMatchType::ExecutableFolder {
                path: value.to_owned(),
                include_subfolders: kind == 4,
            })
        }
        _ => Err("Choose a supported matching mode."),
    }
}

fn discover(roots: Vec<PathBuf>, cancelled: &AtomicBool) -> Scan {
    let started = Instant::now();
    let roots: Vec<_> = roots
        .into_iter()
        .filter_map(|path| verified_local_path(&path, true))
        .collect();
    let mut pending: Vec<_> = roots.into_iter().map(|p| (p, 0)).collect();
    let mut results = Vec::new();
    let mut examined = 0;
    let mut read_any = false;
    let stop =
        || cancelled.load(Ordering::Relaxed) || started.elapsed() >= Duration::from_millis(150);
    while let Some((directory, depth)) = pending.pop() {
        if examined >= 4096 || results.len() >= MAX_RESULTS || stop() {
            break;
        }
        let Some(directory) = verified_local_path(&directory, true) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        read_any = true;
        for entry in entries.take(4096 - examined).flatten() {
            examined += 1;
            if results.len() >= MAX_RESULTS || stop() {
                break;
            }
            let path = entry.path();
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.file_attributes() & 0x400 != 0 {
                continue;
            }
            if metadata.is_dir() && depth < 3 {
                pending.push((path, depth + 1));
            } else if metadata.is_file()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
                && let Ok(path) = path.into_os_string().into_string()
            {
                results.push(path);
            }
        }
    }
    if !read_any {
        return Err("Could not read standard install folders. Use Browse to select an executable.");
    }
    results.sort_by_cached_key(|v| v.to_lowercase());
    results.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_modes_reject_unsupported_and_empty_targets() {
        assert!(rule(3, "bundle").is_err());
        assert!(rule(0, " ").is_err());
        assert!(rule(0, "bad\0.exe").is_err());
        assert!(
            matches!(rule(0, " Game.exe ").unwrap(), AppMatchType::ExecutableName(v) if v == "Game.exe")
        );
        assert!(matches!(
            rule(1, "C:/Games/game.exe").unwrap(),
            AppMatchType::ExecutablePath(_)
        ));
        assert!(matches!(
            rule(2, "Solitaire").unwrap(),
            AppMatchType::WindowTitle(_)
        ));
    }

    #[test]
    fn discovery_is_bounded_and_does_not_execute_files() {
        let directory = tempfile::tempdir().unwrap();
        for i in 0..300 {
            std::fs::write(
                directory.path().join(format!("app-{i}.exe")),
                b"harmless fixture",
            )
            .unwrap();
        }
        let rows = discover(vec![directory.path().to_owned()], &AtomicBool::new(false)).unwrap();
        assert!(!rows.is_empty());
        assert!(rows.len() <= 256);
        assert!(rows.iter().all(|path| path.ends_with(".exe")));
        assert!(
            discover(
                vec![directory.path().join("missing")],
                &AtomicBool::new(false)
            )
            .is_err()
        );
    }

    #[test]
    fn discovery_rules_use_exact_paths_and_distinct_matching_semantics() {
        let mut apps = Applications::default();
        apps.discovered = vec![r"C:\Apps\Game.exe".into()];
        let rule = apps.discovered_rule(r"C:\Apps\Game.exe").unwrap();
        assert!(apps.discovered_rule(r"C:\unknown.exe").is_none());
        assert!(equivalent(
            &rule,
            &AppMatchType::ExecutablePath(r"c:\apps\game.exe".into())
        ));
        assert!(!equivalent(
            &rule,
            &AppMatchType::ExecutableName("game.exe".into())
        ));
        assert!(verified_local_path(Path::new(r"\\server\share\game.exe"), false).is_none());
        assert!(verified_local_path(Path::new(r"\\?\C:\game.exe"), false).is_none());
        assert!(verified_local_path(Path::new(r"C:\game.exe:stream"), false).is_none());
        let cancel = apps.cancelled.clone();
        drop(apps);
        assert!(cancel.load(Ordering::Relaxed));
    }
}
