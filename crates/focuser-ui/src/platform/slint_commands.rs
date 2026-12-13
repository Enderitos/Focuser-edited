//! Translate Websites form selections into the existing engine commands.
use focuser_app::{Command, command::WebsiteRuleKind};
use focuser_common::host::website_wildcard_for_matching;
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
    let values: Vec<_> = text.lines().map(str::to_owned).collect();
    if !values
        .iter()
        .any(|value| !value.trim().is_empty() && !value.trim_start().starts_with('#'))
    {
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
        && (title.to_lowercase().contains(query) || kind.to_lowercase().contains(query))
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
