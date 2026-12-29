//! Applications state belongs to the temporary Slint child.
use super::*;
use crate::platform::slint_websites::ApplicationRow;
use focuser_common::types::{AppMatchType, AppRule};
use std::{collections::HashMap, path::PathBuf};

#[derive(Default)]
pub(super) struct Applications {
    rules: Vec<AppRule>,
    rows: Rc<VecModel<ApplicationRow>>,
    icons: HashMap<String, slint::Image>,
    discovered: Vec<String>,
    visible_discovery: Vec<String>,
    query: String,
}

impl Applications {
    pub(super) fn refresh(&mut self, view: &WebsitesWindow, state: &Backend, id: Option<EntityId>) {
        let result = id
            .map(|id| state.call(Request::ApplicationRules { id }))
            .transpose();
        match result {
            Ok(rules) => {
                self.rules = rules.unwrap_or_default();
                self.publish(view);
            }
            Err(error) => {
                self.rules.clear();
                self.publish(view);
                view.set_app_notice(error.into());
            }
        }
    }

    fn publish(&mut self, view: &WebsitesWindow) {
        let loader = focuser_common::appicon::Loader::new();
        let rows: Vec<_> = self
            .rules
            .iter()
            .filter_map(|rule| {
                let (mode, target) = describe(&rule.match_type);
                if !target.to_lowercase().contains(&self.query) {
                    return None;
                }
                let mut icon = slint::Image::default();
                if !matches!(
                    rule.match_type,
                    AppMatchType::WindowTitle(_) | AppMatchType::BundleId(_)
                ) {
                    if let Some(cached) = self.icons.get(target) {
                        icon = cached.clone();
                    } else if self.icons.len() < 64 {
                        if let Some(pixels) = loader.pixels_for(target) {
                            let buffer =
                                slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                                    &pixels.rgba,
                                    pixels.width,
                                    pixels.height,
                                );
                            icon = slint::Image::from_rgba8(buffer);
                        }
                        self.icons.insert(target.to_owned(), icon.clone());
                    }
                }
                Some(ApplicationRow {
                    id: rule.id.to_string().into(),
                    target: target.into(),
                    mode: mode.into(),
                    icon,
                })
            })
            .collect();
        super::sync_rows(&self.rows, rows, |a, b| a.id == b.id);
        view.set_application_rows(self.rows.clone().into());
        self.visible_discovery = self
            .discovered
            .iter()
            .filter(|s| s.to_lowercase().contains(&self.query))
            .cloned()
            .collect();
        view.set_discovered_apps(labels(self.visible_discovery.iter().map(String::as_str)));
    }

    pub(super) fn search(&mut self, view: &WebsitesWindow, query: &str) {
        self.query = query.trim().to_lowercase();
        self.publish(view);
    }

    pub(super) fn discover(&mut self, view: &WebsitesWindow) {
        // Synchronous bounded work cannot deliver a reply after navigation or close.
        // Never follow junctions/symlinks or execute anything found on disk.
        let roots = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(|key| {
                std::env::var_os(key).map(|v| {
                    let p = PathBuf::from(v);
                    if key == "LOCALAPPDATA" {
                        p.join("Programs")
                    } else {
                        p
                    }
                })
            })
            .collect();
        self.discovered = discover(roots);
        view.set_app_notice("Discovery is limited to 256 executables in standard install folders (depth 3). Use Browse for other locations. Allowances are managed in Block Lists / Allowances.".into());
        self.publish(view);
    }

    pub(super) fn choose(&self, view: &WebsitesWindow, index: i32) {
        if let Some(path) = usize::try_from(index)
            .ok()
            .and_then(|i| self.visible_discovery.get(i))
        {
            view.set_app_kind(1);
            view.set_app_value(path.into());
        }
    }
}

fn describe(rule: &AppMatchType) -> (&'static str, &str) {
    match rule {
        AppMatchType::ExecutableName(v) => ("Executable name", v),
        AppMatchType::ExecutablePath(v) => ("Full executable path", v),
        AppMatchType::WindowTitle(v) => ("Window title contains", v),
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
        _ => Err("Choose a supported matching mode."),
    }
}

fn discover(roots: Vec<PathBuf>) -> Vec<String> {
    let started = Instant::now();
    let mut pending: Vec<_> = roots.into_iter().map(|p| (p, 0)).collect();
    let mut results = Vec::new();
    let mut examined = 0;
    while let Some((directory, depth)) = pending.pop() {
        if examined >= 4096
            || results.len() >= 256
            || started.elapsed() >= Duration::from_millis(150)
        {
            break;
        }
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.take(4096 - examined).flatten() {
            examined += 1;
            if results.len() >= 256 || started.elapsed() >= Duration::from_millis(150) {
                break;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            // Windows junctions are reparse points, even when not reported as symlinks.
            use std::os::windows::fs::MetadataExt;
            if entry
                .metadata()
                .is_ok_and(|m| m.file_attributes() & 0x400 != 0)
            {
                continue;
            }
            if kind.is_dir() && depth < 3 {
                pending.push((path, depth + 1));
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                results.push(path.to_string_lossy().into_owned());
            }
        }
    }
    results.sort_by_key(|v| v.to_lowercase());
    results.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    results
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
        let rows = discover(vec![directory.path().to_owned()]);
        assert!(!rows.is_empty());
        assert!(rows.len() <= 256);
        assert!(rows.iter().all(|path| path.ends_with(".exe")));
        assert!(discover(vec![directory.path().join("missing")]).is_empty());
    }

    #[test]
    fn filtering_reuses_model_and_discovery_selection_uses_filtered_index() {
        use slint::platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow};
        struct TestPlatform;
        impl Platform for TestPlatform {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(Default::default()))
            }
        }
        slint::platform::set_platform(Box::new(TestPlatform)).unwrap();
        let view = WebsitesWindow::new().unwrap();
        let mut apps = Applications::default();
        apps.discovered = vec!["C:/a.exe".into(), "C:/b.exe".into()];
        let model = apps.rows.clone();
        apps.search(&view, "b.exe");
        apps.choose(&view, 0);
        assert_eq!(view.get_app_value(), "C:/b.exe");
        assert!(Rc::ptr_eq(&model, &apps.rows));
        apps.choose(&view, 99);
        assert_eq!(view.get_app_value(), "C:/b.exe");
    }
}
