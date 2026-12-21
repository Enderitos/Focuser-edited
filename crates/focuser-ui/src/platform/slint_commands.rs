//! Translate Websites form selections into the existing engine commands.
use focuser_app::{Command, command::WebsiteRuleKind};
use focuser_common::host::{host_and_page, website_wildcard_for_matching};
use focuser_common::types::{EntityId, ExceptionType, WebsiteMatchType};
use serde::Deserialize;

pub(super) const WEBSITE_KINDS: [&str; 5] = [
    "Domain",
    "Keyword",
    "Wildcard",
    "URL path",
    "Entire internet",
];
pub(super) const EXCEPTION_KINDS: [&str; 4] = ["Domain", "Wildcard", "URL path", "Local files"];

fn website_kind(index: i32) -> Result<WebsiteRuleKind, &'static str> {
    match index {
        0 => Ok(WebsiteRuleKind::Domain),
        1 => Ok(WebsiteRuleKind::Keyword),
        2 => Ok(WebsiteRuleKind::Wildcard),
        3 => Ok(WebsiteRuleKind::UrlPath),
        _ => Err("Choose a website rule type."),
    }
}

fn address_parts(value: &str) -> (&str, &str) {
    let value = value.trim();
    let address = value
        .split_once("://")
        .filter(|(scheme, _)| !scheme.contains(['/', '?', '#']))
        .map_or(value, |(_, address)| address);
    let path = address.find(['/', '#']);
    // A question mark inside a hostname glob stands for one character. An
    // equals sign after it indicates a query pasted from a URL.
    let query = address
        .find('?')
        .filter(|&i| address[i + 1..].contains('='));
    let end = path.into_iter().chain(query).min().unwrap_or(address.len());
    address.split_at(end)
}

pub(super) fn detect_rule_kind(value: &str, exception: bool) -> i32 {
    if !exception && value.contains('*') && broad_pattern(value) {
        return 2;
    }
    let (host, path) = address_parts(value);
    if !path.is_empty() && path != "/" {
        if exception { 2 } else { 3 }
    } else if host.contains(['*', '?']) {
        if exception { 1 } else { 2 }
    } else {
        0
    }
}

fn validate_path(value: &str, exception: bool) -> Result<(), &'static str> {
    let (host, path) = address_parts(value);
    if host.contains(['*', '?']) {
        return Err("URL path rules need a specific hostname. Use Wildcard for hostname patterns.");
    }
    if path.contains('*') {
        // Blocked paths are substring matches. Exceptions match a page and
        // descendants on a boundary, and normalize away the final slash.
        // Neither matcher can encode an anchored slash followed by a glob.
        return Err(if path.ends_with("/*") && path.matches('*').count() == 1 {
            if exception {
                "This exception cannot match only descendants. Remove /* to allow the page itself and its subpages."
            } else {
                "URL path rules match text anywhere in the address. Remove * to use a URL path, or select Wildcard to keep the pattern."
            }
        } else if exception {
            "URL path exceptions do not support *. Enter a specific page address."
        } else {
            "URL path rules do not support *. Select Wildcard to keep the pattern."
        });
    }
    if exception && path.contains('#') {
        return Err(
            "URL path exceptions cannot match a fragment. Enter the page address without the # section.",
        );
    }
    if exception && host_and_page(value).is_none() {
        return Err(
            "Enter a hostname and a page path, such as example.com/messages. Use Domain to allow the entire site.",
        );
    }
    Ok(())
}

fn website_value(kind: WebsiteRuleKind, value: &str) -> Result<&str, &'static str> {
    match kind {
        WebsiteRuleKind::UrlPath => {
            // The official extension tests the full URL and its suffix forms.
            // A glob with stars on both ends and no interior wildcards is
            // already a substring match on that full URL. Limit conversion to
            // path-only patterns so host-only native checks stay equivalent.
            let value = value
                .strip_prefix('*')
                .and_then(|value| value.strip_suffix('*'))
                .filter(|inner| {
                    inner.starts_with('/') && !inner.contains(['*', '?']) && !broad_pattern(inner)
                })
                .unwrap_or(value);
            validate_path(value, false)?;
            Ok(value)
        }
        WebsiteRuleKind::Domain
            if address_parts(value).1.contains('*') && !broad_pattern(value) =>
        {
            Err("Select URL path for a page address or Wildcard to keep the pattern.")
        }
        _ => Ok(value),
    }
}

fn broad_pattern(value: &str) -> bool {
    let value = website_wildcard_for_matching(value);
    !value.is_empty()
        && value
            .chars()
            .all(|ch| matches!(ch, '*' | '.' | '?' | '/' | ':') || ch.is_whitespace())
}

pub(super) fn add_website(
    list_id: EntityId,
    index: i32,
    value: &str,
) -> Result<(Command, bool), &'static str> {
    let value = value.trim();
    let (rule, confirm) = if index == 4 {
        (WebsiteMatchType::EntireInternet, true)
    } else {
        if value.is_empty() {
            return Err("Enter a website rule.");
        }
        let kind = website_kind(index)?;
        let value = website_value(kind, value)?;
        let confirm = matches!(kind, WebsiteRuleKind::Domain | WebsiteRuleKind::Wildcard)
            && broad_pattern(value);
        (kind.rule(value).match_type, confirm)
    };
    Ok((Command::AddWebsiteRule { list_id, rule }, confirm))
}

pub(super) fn add_exception(
    list_id: EntityId,
    index: i32,
    value: &str,
) -> Result<Command, &'static str> {
    let value = value.trim().to_owned();
    if index != 3 && value.is_empty() {
        return Err("Enter an exception.");
    }
    if index == 0 && address_parts(&value).0.contains('*') {
        return Err("Select Wildcard for a hostname pattern.");
    }
    if index == 2 || (index == 0 && address_parts(&value).1.contains('*')) {
        validate_path(&value, true)?;
    }
    let exception = match index {
        0 => ExceptionType::Domain(value),
        1 => ExceptionType::Wildcard(value),
        2 => ExceptionType::UrlPath(value),
        3 => ExceptionType::LocalFiles,
        _ => return Err("Choose an exception type."),
    };
    Ok(Command::AddException { list_id, exception })
}

pub(super) fn bulk_import(
    list_id: EntityId,
    index: i32,
    text: &str,
) -> Result<(Command, bool), &'static str> {
    let kind = website_kind(index)?;
    let mut has_rules = false;
    let values: Vec<_> = text
        .lines()
        .map(|line| {
            let value = line.trim();
            if value.is_empty() || value.starts_with('#') {
                return Ok(line.to_owned());
            }
            has_rules = true;
            website_value(kind, value).map(str::to_owned)
        })
        .collect::<Result<_, _>>()?;
    if !has_rules {
        return Err("Enter at least one rule to import.");
    }
    let confirm = matches!(kind, WebsiteRuleKind::Domain | WebsiteRuleKind::Wildcard)
        && values.iter().any(|value| broad_pattern(value.trim()));
    Ok((
        Command::BulkImportWebsites {
            list_id,
            values,
            kind,
        },
        confirm,
    ))
}

pub(super) fn matches_rule(
    title: &str,
    kind: &str,
    query: &str,
    selected_kind: Option<&str>,
) -> bool {
    selected_kind.is_none_or(|selected| selected == kind)
        && (query.is_empty()
            || title.to_lowercase().contains(query)
            || kind.to_lowercase().contains(query))
}

#[derive(Deserialize)]
pub(super) struct Starter {
    pub name: String,
    pub domains: Vec<String>,
    pub wildcards: Vec<String>,
    pub description: String,
}

impl Starter {
    pub(super) fn commands(&self, list_id: EntityId) -> impl Iterator<Item = Command> + '_ {
        [
            (WebsiteRuleKind::Domain, &self.domains),
            (WebsiteRuleKind::Wildcard, &self.wildcards),
        ]
        .into_iter()
        .filter(|(_, values)| !values.is_empty())
        .map(move |(kind, values)| Command::BulkImportWebsites {
            list_id,
            values: values.clone(),
            kind,
        })
    }
}

pub(super) fn starter_lists() -> serde_json::Result<Vec<Starter>> {
    #[derive(Deserialize)]
    struct Catalog {
        categories: std::collections::BTreeMap<String, Starter>,
    }
    serde_json::from_str::<Catalog>(include_str!("../../frontend/public/premade-lists.json"))
        .map(|catalog| catalog.categories.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_app::{AppContext, CommandResult, execute};
    use focuser_core::{BlockEngine, Database};

    #[test]
    fn website_and_exception_forms_map_all_supported_types() {
        let list = EntityId::nil();
        for (index, label) in WEBSITE_KINDS.iter().enumerate() {
            let (command, confirm) = add_website(list, index as i32, " example.com/path ").unwrap();
            assert!(
                matches!(command, Command::AddWebsiteRule { list_id, .. } if list_id == list),
                "{label}"
            );
            assert_eq!(confirm, index == 4);
        }
        assert!(add_website(list, 2, "*.*").unwrap().1);
        assert!(add_website(list, 2, "https://*").unwrap().1);
        assert!(
            bulk_import(
                list,
                2,
                "example.test/*
http://*/*"
            )
            .unwrap()
            .1
        );
        assert!(add_website(list, 0, "").is_err());
        assert!(add_website(list, 5, "example.com").is_err());
        for index in 0..3 {
            assert!(add_exception(list, index, "").is_err());
        }
        assert!(matches!(
            add_exception(list, 3, "").unwrap(),
            Command::AddException {
                exception: ExceptionType::LocalFiles,
                ..
            }
        ));
    }

    #[test]
    fn native_rule_detection_distinguishes_hostname_globs_and_paths() {
        let id = EntityId::nil();
        for (value, blocked, exception) in [
            ("facebook.com", 0, 0),
            ("*.facebook.com", 2, 1),
            ("face?ook.com", 2, 1),
            ("https://*.facebook.com", 2, 1),
            ("*casino*", 2, 1),
            ("*.*", 2, 1),
            ("facebook.com/messages/", 3, 2),
            ("facebook.com/messages/*", 3, 2),
            (" https://www.facebook.com/messages/e2ee/t/* ", 3, 2),
        ] {
            assert_eq!(detect_rule_kind(value, false), blocked, "{value}");
            assert_eq!(detect_rule_kind(value, true), exception, "{value}");
        }

        let messenger = "https://www.facebook.com/messages/e2ee/t/*";
        assert!(
            add_exception(id, 2, messenger)
                .unwrap_err()
                .contains("page itself")
        );
        assert!(add_exception(id, 2, "facebook.com/*").is_err());
        assert!(add_exception(id, 2, "*.facebook.com/messages/").is_err());
        assert!(add_exception(id, 2, "facebook.com/messages/*/t").is_err());
        assert!(
            add_website(id, 3, messenger)
                .unwrap_err()
                .contains("Wildcard")
        );
        assert!(bulk_import(id, 3, "facebook.com/messages/\nfacebook.com/messages/*").is_err());
        for catch_all in ["*/*", "http://*/*"] {
            assert_eq!(detect_rule_kind(catch_all, false), 2);
            assert!(add_website(id, 2, catch_all).unwrap().1);
            assert!(add_website(id, 3, catch_all).is_err());
        }
        assert!(add_website(id, 2, messenger).is_ok());
        assert!(add_website(id, 1, messenger).is_ok());

        assert!(matches!(
            add_exception(id, 2, messenger.trim_end_matches("/*")).unwrap(),
            Command::AddException { exception, .. }
                if matches!(exception.clone().normalized(), Some(ExceptionType::UrlPath(value)) if value == "facebook.com/messages/e2ee/t")
        ));
        assert!(matches!(
            add_exception(id, 1, "*.facebook.com").unwrap(),
            Command::AddException { exception: ExceptionType::Wildcard(value), .. } if value == "*.facebook.com"
        ));
        assert!(matches!(
            add_website(id, 3, "*/messages/*").unwrap().0,
            Command::AddWebsiteRule { rule: WebsiteMatchType::UrlPath(value), .. } if value == "/messages/"
        ));
        assert!(matches!(
            bulk_import(id, 3, "*/messages/*").unwrap().0,
            Command::BulkImportWebsites { values, .. } if values == ["/messages/"]
        ));
    }

    #[test]
    fn imports_preserve_lines_and_require_confirmation_for_catch_all_patterns() {
        let list = EntityId::nil();
        let (cmd, confirm) = bulk_import(list, 2, "# comment\r\nexample.com\r\n*.*").unwrap();
        assert!(confirm);
        assert!(
            matches!(cmd, Command::BulkImportWebsites { list_id, values, kind: WebsiteRuleKind::Wildcard } if list_id == list && values == ["# comment", "example.com", "*.*"])
        );
        assert!(bulk_import(list, 0, "\n # comment").is_err());
        let catalog = starter_lists().unwrap();
        assert!(catalog.len() > 1);
        assert!(
            catalog
                .iter()
                .all(|item| !item.name.is_empty() && !item.description.is_empty())
        );
        assert!(catalog.iter().any(|item| item.commands(list).count() == 2));
        assert_eq!(EXCEPTION_KINDS.len(), 4);
        assert!(catalog.iter().all(|item| {
            item.commands(list).count() > 0
                && item
                    .domains
                    .iter()
                    .chain(&item.wildcards)
                    .all(|value| !broad_pattern(value))
        }));
    }

    #[test]
    fn search_and_type_filter_intersect() {
        assert!(matches_rule(
            "Example.COM",
            "Domain",
            "example",
            Some("Domain")
        ));
        assert!(matches_rule("Example.COM", "Domain", "domain", None));
        assert!(!matches_rule(
            "Example.COM",
            "Domain",
            "example",
            Some("Keyword")
        ));
        assert!(!matches_rule(
            "Example.COM",
            "Domain",
            "missing",
            Some("Domain")
        ));
    }

    #[test]
    fn forms_round_trip_through_the_engine() {
        let ctx = AppContext::new_headless(
            BlockEngine::new(Database::open_in_memory().unwrap()).unwrap(),
        );
        let CommandResult::BlockList(list) = execute(
            &ctx,
            Command::CreateBlockList {
                name: "Websites".into(),
            },
        )
        .unwrap() else {
            panic!("missing new list")
        };
        let id = list.id;
        let (cmd, _) = add_website(id, 0, "example.com").unwrap();
        let CommandResult::WebsiteRule(rule) = execute(&ctx, cmd).unwrap() else {
            panic!("missing website")
        };
        let cmd = bulk_import(id, 0, "example.com\n#comment\nexample.net")
            .unwrap()
            .0;
        assert!(matches!(
            execute(&ctx, cmd).unwrap(),
            CommandResult::Count(1)
        ));
        let CommandResult::Exception(exception) =
            execute(&ctx, add_exception(id, 2, "example.com/page").unwrap()).unwrap()
        else {
            panic!("missing exception")
        };
        execute(
            &ctx,
            Command::RemoveWebsiteRule {
                list_id: id,
                rule_id: rule.id,
            },
        )
        .unwrap();
        execute(
            &ctx,
            Command::RemoveException {
                list_id: id,
                exception_id: exception.id,
            },
        )
        .unwrap();
        execute(&ctx, Command::ToggleBlockList { id, enabled: false }).unwrap();
        let lists = execute(&ctx, Command::ListBlockLists).unwrap();
        let [list] = lists.as_block_lists().unwrap() else {
            panic!("expected one list")
        };
        assert!(!list.enabled);
        assert_eq!(list.websites.len(), 1);
        assert!(list.exceptions.is_empty());
        execute(&ctx, Command::DeleteBlockList { id }).unwrap();
        assert!(
            execute(&ctx, Command::ListBlockLists)
                .unwrap()
                .as_block_lists()
                .unwrap()
                .is_empty()
        );
    }
}
