//! Conservative intersection checks for allowance mutations. These run only on writes.
use focuser_common::{
    allowance::AllowanceMatch,
    block::normalized_windows_path,
    host::{canonical_host, host_matches, website_wildcard_for_matching},
    types::{AppMatchType, BlockList, WebsiteMatchType},
};

pub(super) fn list_may_overlap(list: &BlockList, target: &AllowanceMatch) -> bool {
    if let AllowanceMatch::Domain(domain) = target {
        return list
            .websites
            .iter()
            .filter(|rule| rule.enabled)
            .any(|rule| {
                match &rule.match_type {
                    WebsiteMatchType::Domain(other) => domains_may_overlap(domain, other),
                    WebsiteMatchType::Wildcard(pattern) => {
                        let pattern = website_wildcard_for_matching(pattern);
                        // Globs are tested against full URLs as well as hostnames. Only a
                        // literal authority followed by a slash bounds a URL glob to that host.
                        pattern.split_once('/').is_none_or(|(host, _)| {
                            !valid_domain(host) || domains_may_overlap(domain, host)
                        })
                    }
                    // Extensions match these anywhere in the URL, including in a query.
                    WebsiteMatchType::Keyword(_)
                    | WebsiteMatchType::UrlPath(_)
                    | WebsiteMatchType::EntireInternet => true,
                }
            });
    }
    target.app_match().is_some_and(|target| {
        list.applications
            .iter()
            .any(|rule| rule.enabled && apps_may_overlap(&target, &rule.match_type))
    })
}

pub(super) fn targets_may_overlap(a: &AllowanceMatch, b: &AllowanceMatch) -> bool {
    match (a, b) {
        (AllowanceMatch::Domain(a), AllowanceMatch::Domain(b)) => domains_may_overlap(a, b),
        (a, b) => a
            .app_match()
            .zip(b.app_match())
            .is_some_and(|(a, b)| apps_may_overlap(&a, &b)),
    }
}

fn valid_domain(domain: &str) -> bool {
    domain.split('.').all(|label| {
        !label.is_empty()
            && label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    })
}

pub(super) fn domains_may_overlap(a: &str, b: &str) -> bool {
    let a = canonical_host(a);
    let b = canonical_host(b);
    // Different browser and hosts projections canonicalize at different points.
    let a = a.trim_start_matches("www.");
    let b = b.trim_start_matches("www.");
    !valid_domain(a)
        || !valid_domain(b)
        // A single label can appear on a subdomain of any other target.
        || !a.contains('.')
        || !b.contains('.')
        || host_matches(a, b)
        || host_matches(b, a)
}

fn apps_may_overlap(a: &AppMatchType, b: &AppMatchType) -> bool {
    use AppMatchType::*;
    match (a, b) {
        (ExecutableName(a), ExecutableName(b)) => ExecutableName(a.clone()).matches_process(
            &focuser_common::process::running_name(b),
            None,
            None,
        ),
        (ExecutablePath(a), ExecutablePath(b)) => a.to_lowercase() == b.to_lowercase(),
        (ExecutablePath(exe), folder @ ExecutableFolder { .. })
        | (folder @ ExecutableFolder { .. }, ExecutablePath(exe)) => {
            folder.matches_process("", Some(exe), None)
        }
        (
            ExecutableFolder {
                path: a,
                include_subfolders: a_sub,
            },
            ExecutableFolder {
                path: b,
                include_subfolders: b_sub,
            },
        ) => normalized_windows_path(a)
            .zip(normalized_windows_path(b))
            .is_none_or(|(a, b)| {
                a == b || (*a_sub && descendant(&b, &a)) || (*b_sub && descendant(&a, &b))
            }),
        // A title can occur on any executable. Process name and executable path
        // are separate observations, and either may use a different spelling.
        _ => true,
    }
}

fn descendant(path: &str, parent: &str) -> bool {
    path.strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with('\\'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::types::WebsiteRule;

    #[test]
    fn allowance_website_rules_follow_the_browser_projection() {
        let target = AllowanceMatch::Domain("https://www.docs.example.com/feed".into());
        let mut list = BlockList::new("Focus");
        for (rule, expected) in [
            (WebsiteMatchType::Domain("example.com".into()), true),
            (WebsiteMatchType::Domain("other.example".into()), false),
            (WebsiteMatchType::Domain("other".into()), true),
            (WebsiteMatchType::Keyword("other.example".into()), true),
            (
                WebsiteMatchType::UrlPath("other.example/welcome".into()),
                true,
            ),
            (
                WebsiteMatchType::Wildcard("https://other.example/path*".into()),
                false,
            ),
            (
                WebsiteMatchType::Wildcard("https://example.com/path*".into()),
                true,
            ),
            (WebsiteMatchType::Wildcard("*.other.example".into()), true),
            (WebsiteMatchType::Wildcard("*/other.example".into()), true),
            (WebsiteMatchType::EntireInternet, true),
        ] {
            list.websites = vec![WebsiteRule {
                id: focuser_common::types::new_id(),
                match_type: rule.clone(),
                enabled: true,
            }];
            assert_eq!(list_may_overlap(&list, &target), expected, "{rule:?}");
            list.websites[0].enabled = false;
            assert!(!list_may_overlap(&list, &target));
        }
    }

    #[test]
    fn allowance_app_intersections_use_path_boundaries_and_fail_closed_on_titles() {
        let folder = |path: &str, include_subfolders| AllowanceMatch::AppFolder {
            path: path.into(),
            include_subfolders,
        };
        let file = |path: &str| AllowanceMatch::AppPath(path.into());
        let direct = folder(r"C:\Games", false);
        let tree = folder(r"C:\Games", true);
        for (a, b, expected) in [
            (direct.clone(), file(r"c:/games/game.exe"), true),
            (direct.clone(), file(r"C:\Games\DLC\game.exe"), false),
            (tree.clone(), file(r"C:\Games\DLC\game.exe"), true),
            (tree.clone(), file(r"C:\GamesPlus\game.exe"), false),
            (tree.clone(), folder(r"\\?\c:\games\DLC", false), true),
            (direct, folder(r"C:\Games\DLC", true), false),
            (
                tree,
                AllowanceMatch::AppWindowTitle("Any title".into()),
                true,
            ),
            (
                file(r"C:\game.exe"),
                AllowanceMatch::AppExecutable("other.exe".into()),
                true,
            ),
            (file(r"C:\game.exe"), file(r"C:\other.exe"), false),
            (
                AllowanceMatch::AppExecutable("GAME.EXE".into()),
                AllowanceMatch::AppExecutable("game.exe".into()),
                true,
            ),
        ] {
            assert_eq!(targets_may_overlap(&a, &b), expected, "{a:?} and {b:?}");
            assert_eq!(targets_may_overlap(&b, &a), expected, "{b:?} and {a:?}");
        }
    }
}
