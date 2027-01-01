use crate::host::{
    canonical_host, host_matches, website_wildcard_for_matching, website_wildcard_matches_url,
    wildcard_matches,
};
use crate::types::{
    AppMatchType, AppRule, BlockList, ExceptionType, WebsiteMatchType, WebsiteRule,
};

impl BlockList {
    /// Check if a domain should be blocked by this block list.
    /// Returns `true` if any website rule matches AND no exception overrides it.
    pub fn should_block_domain(&self, domain: &str) -> bool {
        if self.websites.is_empty() || !self.is_effectively_active() {
            return false;
        }

        let domain_lower = domain.to_lowercase();

        // Check exceptions first
        if self.is_excepted_domain(&domain_lower) {
            return false;
        }

        // Check each website rule
        self.websites
            .iter()
            .any(|rule| rule.enabled && rule.matches_domain(&domain_lower))
    }

    /// Check if an application should be blocked.
    ///
    /// Honors the schedule: a list whose schedule is set but not currently
    /// active will not block any app, even if `enabled` is true.
    pub fn should_block_app(
        &self,
        process_name: &str,
        exe_path: Option<&str>,
        window_title: Option<&str>,
    ) -> bool {
        // The rules go first. This runs for every process on the machine every
        // few seconds, nearly all of them match nothing, and working out the
        // hours is by far the slower half.
        self.enabled
            && self.applications.iter().any(|rule| {
                rule.enabled && rule.matches_process(process_name, exe_path, window_title)
            })
            && self.is_effectively_active()
    }

    fn is_excepted_domain(&self, domain: &str) -> bool {
        self.exceptions.iter().any(|exc| {
            if !exc.enabled {
                return false;
            }
            match &exc.exception_type {
                // One page is not the whole domain. Only the extension can
                // tell them apart, so at this level the domain stays blocked.
                ExceptionType::Domain(d) | ExceptionType::UrlPath(d) => {
                    exc.exception_type.page().is_none() && host_matches(d, domain)
                }
                ExceptionType::Wildcard(pattern) => wildcard_matches(pattern, domain),
                ExceptionType::LocalFiles => false, // N/A for domain checks
            }
        })
    }
}

impl WebsiteRule {
    /// Check if this rule matches a given domain.
    pub fn matches_domain(&self, domain: &str) -> bool {
        match &self.match_type {
            WebsiteMatchType::Domain(d) => host_matches(d, domain),
            WebsiteMatchType::Wildcard(pattern) => {
                wildcard_matches(website_wildcard_for_matching(pattern), domain)
            }
            WebsiteMatchType::Keyword(kw) => domain.contains(&kw.to_lowercase()),
            // Domain-only check, so only the host part of the pattern applies.
            WebsiteMatchType::UrlPath(path) => host_matches(path, domain),
            WebsiteMatchType::EntireInternet => true,
        }
    }

    /// Check if this rule matches a full URL.
    pub fn matches_url(&self, url: &str) -> bool {
        let url_lower = url.to_lowercase();

        match &self.match_type {
            // Compare hosts rather than searching the raw URL: `contains` would
            // also fire on notyoutube.com and on the domain appearing in a query
            // string.
            WebsiteMatchType::Domain(d) => host_matches(d, &url_lower),
            // Against the host as well as the URL, so `*.youtube.com` catches a
            // page on it. The extension matches both the same way.
            WebsiteMatchType::Wildcard(pattern) => {
                website_wildcard_matches_url(pattern, &canonical_host(&url_lower), &url_lower)
            }
            WebsiteMatchType::Keyword(kw) => url_lower.contains(&kw.to_lowercase()),
            WebsiteMatchType::UrlPath(path) => url_lower.contains(&path.to_lowercase()),
            WebsiteMatchType::EntireInternet => true,
        }
    }
}

impl AppRule {
    /// Check if this rule matches a running process.
    pub fn matches_process(
        &self,
        process_name: &str,
        exe_path: Option<&str>,
        window_title: Option<&str>,
    ) -> bool {
        self.match_type
            .matches_process(process_name, exe_path, window_title)
    }
}

// Preserve Unicode lowercasing (including multi-character mappings) for
// non-ASCII paths and names. Most process comparisons need no allocation.
fn same_app_text(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        left.eq_ignore_ascii_case(right)
    } else {
        left.to_lowercase() == right.to_lowercase()
    }
}

impl AppMatchType {
    pub fn matches_process(
        &self,
        process_name: &str,
        exe_path: Option<&str>,
        window_title: Option<&str>,
    ) -> bool {
        match self {
            AppMatchType::ExecutableName(name) => {
                same_app_text(process_name, crate::process::running_name(name))
            }
            AppMatchType::ExecutablePath(path) => exe_path.is_some_and(|p| same_app_text(p, path)),
            AppMatchType::ExecutableFolder {
                path,
                include_subfolders,
            } => exe_path.is_some_and(|exe| matches_windows_folder(path, exe, *include_subfolders)),
            AppMatchType::WindowTitle(title) => window_title
                .map(|t| t.to_lowercase().contains(&title.to_lowercase()))
                .unwrap_or(false),
            AppMatchType::BundleId(_) => false, // macOS only, handled separately
        }
    }
}

/// Normalize lexical Windows paths without resolving or scanning the filesystem.
pub fn normalized_windows_path(value: &str) -> Option<String> {
    fn nonempty_component(part: &&str) -> bool {
        !part.is_empty()
    }
    let path = value.trim().replace('/', "\\").to_lowercase();
    let (mut root, mut parts) = if let Some(unc) = path.strip_prefix(r"\\?\unc\").or_else(|| {
        path.strip_prefix(r"\\")
            .filter(|tail| !tail.starts_with(['?', '.']))
    }) {
        let mut parts = unc.split('\\').filter(nonempty_component);
        let (server, share) = (parts.next()?, parts.next()?);
        if [server, share]
            .iter()
            .any(|part| part.contains(['\0', ':', '*', '?']) || matches!(*part, "." | ".."))
        {
            return None;
        }
        (format!(r"\\{server}\{share}"), parts)
    } else {
        let drive = path.strip_prefix(r"\\?\").unwrap_or(&path);
        let bytes = drive.as_bytes();
        if !bytes.first()?.is_ascii_alphabetic()
            || bytes.get(1) != Some(&b':')
            || bytes.get(2) != Some(&b'\\')
        {
            return None;
        }
        (
            drive[..2].to_owned(),
            drive[3..].split('\\').filter(nonempty_component),
        )
    };
    let mut components = Vec::new();
    for part in &mut parts {
        match part {
            "." => {}
            ".." => {
                components.pop()?;
            }
            _ if part.contains(['\0', ':', '*', '?']) => return None,
            _ => components.push(part),
        }
    }
    for part in components {
        root.push('\\');
        root.push_str(part);
    }
    Some(root)
}

fn matches_windows_folder(folder: &str, executable: &str, include_subfolders: bool) -> bool {
    let Some(folder) = normalized_windows_path(folder) else {
        return false;
    };
    let Some(executable) = normalized_windows_path(executable) else {
        return false;
    };
    let Some((parent, _)) = executable.rsplit_once('\\') else {
        return false;
    };
    parent == folder
        || (include_subfolders
            && parent
                .strip_prefix(&folder)
                .is_some_and(|rest| rest.starts_with('\\')))
}

impl AppMatchType {
    pub fn needs_executable_path(&self) -> bool {
        matches!(
            self,
            Self::ExecutablePath(_) | Self::ExecutableFolder { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_folder_matching_checks_component_boundaries_and_subfolders() {
        assert!(matches_windows_folder(
            r"C:\Apps\Editor",
            r"\\?\c:\apps\EDITOR\one.exe",
            false
        ));
        assert!(!matches_windows_folder(
            r"C:\Apps\Editor",
            r"C:\Apps\Editor\tools\one.exe",
            false
        ));
        assert!(matches_windows_folder(
            "C:/Apps/Editor/",
            r"C:\Apps\Editor\tools\one.exe",
            true
        ));
        assert!(!matches_windows_folder(
            r"C:\Apps\Editor",
            r"C:\Apps\Editor2\one.exe",
            true
        ));
        assert!(!matches_windows_folder(
            r"C:\Apps\Editor",
            r"C:\Apps\Editor\..\one.exe",
            true
        ));
        assert!(matches_windows_folder(
            r"\\server\share\apps",
            r"\\?\UNC\SERVER\share\apps\one.exe",
            false
        ));
        assert!(normalized_windows_path("C:Editor").is_none());
        assert!(normalized_windows_path("C:").is_none());
        assert!(matches_windows_folder(r"C:\", r"C:\one.exe", false));
    }

    #[test]
    fn test_domain_blocking() {
        let mut list = BlockList::new("Test");
        list.websites.push(WebsiteRule::domain("reddit.com"));
        list.websites.push(WebsiteRule::keyword("game"));

        assert!(list.should_block_domain("reddit.com"));
        assert!(list.should_block_domain("www.reddit.com"));
        assert!(list.should_block_domain("old.reddit.com"));
        assert!(!list.should_block_domain("redditor.com"));

        assert!(list.should_block_domain("steamgames.com"));
        assert!(list.should_block_domain("game.co"));
        assert!(!list.should_block_domain("example.com"));
    }

    #[test]
    fn test_exception_overrides_block() {
        let mut list = BlockList::new("Test");
        list.websites.push(WebsiteRule::entire_internet());
        list.exceptions
            .push(crate::types::ExceptionRule::domain("example.com"));

        assert!(list.should_block_domain("reddit.com"));
        assert!(!list.should_block_domain("example.com"));
        assert!(!list.should_block_domain("sub.example.com"));
    }

    #[test]
    fn a_page_exception_does_not_free_the_whole_domain() {
        // #21: the path was dropped, so allowing one subreddit allowed reddit.
        let mut list = BlockList::new("Test");
        list.websites.push(WebsiteRule::domain("youtube.com"));
        list.websites.push(WebsiteRule::domain("reddit.com"));
        // Typed as a domain, which is how lists from before 0.8.1 hold them.
        for page in [
            "https://www.youtube.com/@YouTube",
            "reddit.com/r/programming",
        ] {
            list.exceptions
                .push(crate::types::ExceptionRule::domain(page));
        }

        assert!(list.should_block_domain("youtube.com"));
        assert!(list.should_block_domain("www.reddit.com"));
    }

    #[test]
    fn test_wildcard_rule() {
        let rule = WebsiteRule::wildcard("*.social.*");
        assert!(rule.matches_domain("www.social.network"));
    }

    #[test]
    fn app_names_and_paths_handle_unicode_case_mappings() {
        assert!(AppMatchType::ExecutableName("K.exe".into()).matches_process("k.EXE", None, None));
        let path = AppMatchType::ExecutablePath("C:/Édit/İ.exe".into());
        assert!(path.matches_process("", Some("c:/édit/i\u{307}.EXE"), None));
        assert!(!path.matches_process("", Some("c:/édit/i.exe"), None));
    }

    #[test]
    fn test_app_blocking() {
        let mut list = BlockList::new("Apps");
        list.applications.push(AppRule::executable("steam.exe"));
        list.applications.push(AppRule::window_title("YouTube"));

        assert!(list.should_block_app("steam.exe", None, None));
        assert!(!list.should_block_app("chrome.exe", None, None));
        assert!(list.should_block_app("chrome.exe", None, Some("YouTube - Google Chrome")));
    }

    #[test]
    fn test_disabled_list_blocks_nothing() {
        let mut list = BlockList::new("Disabled");
        list.enabled = false;
        list.websites.push(WebsiteRule::domain("reddit.com"));
        list.applications.push(AppRule::executable("steam.exe"));

        assert!(!list.should_block_domain("reddit.com"));
        assert!(!list.should_block_app("steam.exe", None, None));
    }

    /// Build a schedule with non-empty time slots that never match the
    /// current time, so `is_active_now()` is deterministically false.
    /// A zero-length slot away from midnight never matches (midnight to
    /// midnight is the schedule grid's full-day representation), and
    /// every weekday is covered so the result doesn't depend on when the
    /// test runs.
    fn never_active_schedule() -> crate::types::Schedule {
        use chrono::{NaiveTime, Weekday};
        let zero = NaiveTime::from_hms_opt(12, 0, 0).unwrap();
        let days = [
            Weekday::Mon,
            Weekday::Tue,
            Weekday::Wed,
            Weekday::Thu,
            Weekday::Fri,
            Weekday::Sat,
            Weekday::Sun,
        ];
        crate::types::Schedule {
            id: crate::types::new_id(),
            name: "NeverActive".into(),
            time_slots: days
                .iter()
                .map(|d| crate::types::TimeSlot::new(*d, zero, zero))
                .collect(),
            enabled: true,
        }
    }

    /// Regression: a scheduled list whose schedule is currently inactive
    /// must not block apps. Previously `should_block_app` only consulted
    /// `enabled` and ignored the schedule, so apps got force-closed even
    /// outside the configured time slots (issue #1).
    #[test]
    fn test_scheduled_inactive_does_not_block_app() {
        let mut list = BlockList::new("Scheduled");
        list.enabled = true;
        list.applications.push(AppRule::executable("discord.exe"));
        list.schedule = Some(never_active_schedule());

        assert!(!list.is_effectively_active());
        assert!(!list.should_block_app("discord.exe", None, None));
    }

    /// Regression: same fix applied to `should_block_domain` for symmetry.
    /// Domain blocking through the hosts file already used
    /// `is_effectively_active`, but the in-memory `should_block_domain`
    /// path (used by other callers) was inconsistent.
    #[test]
    fn test_scheduled_inactive_does_not_block_domain() {
        let mut list = BlockList::new("Scheduled");
        list.enabled = true;
        list.websites.push(WebsiteRule::domain("reddit.com"));
        list.schedule = Some(never_active_schedule());

        assert!(!list.should_block_domain("reddit.com"));
    }

    /// A schedule with no time slots is treated as "always active" while
    /// the list is enabled — make sure the fix didn't regress that case.
    #[test]
    fn test_schedule_no_slots_still_blocks() {
        use crate::types::Schedule;

        let mut list = BlockList::new("AlwaysOn");
        list.enabled = true;
        list.applications.push(AppRule::executable("discord.exe"));
        list.websites.push(WebsiteRule::domain("reddit.com"));
        list.schedule = Some(Schedule {
            id: crate::types::new_id(),
            name: "Test".into(),
            time_slots: vec![],
            enabled: true,
        });

        assert!(list.is_effectively_active());
        assert!(list.should_block_app("discord.exe", None, None));
        assert!(list.should_block_domain("reddit.com"));
    }

    /// Linux reports a running program under its first 15 characters, so a
    /// rule typed in full has to be cut the same way to match it (#56).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_long_program_name_typed_in_full_matches_on_linux() {
        let rule = AppRule::executable("gnome-calculator");
        assert!(rule.matches_process("gnome-calculato", None, None));
        assert!(!rule.matches_process("gnome-calc", None, None));
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_long_program_name_is_compared_whole_elsewhere() {
        let rule = AppRule::executable("gnome-calculator");
        assert!(rule.matches_process("gnome-calculator", None, None));
        assert!(!rule.matches_process("gnome-calculato", None, None));
    }
}
