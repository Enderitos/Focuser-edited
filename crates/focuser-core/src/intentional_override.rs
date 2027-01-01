use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use focuser_common::error::Result;
use focuser_common::extension::ExtensionRuleSet;
use focuser_common::host::{
    any_host_matches, canonical_host, host_matches, website_wildcard_matches_url, wildcard_matches,
};
use focuser_common::types::{BlockList, EntityId, IntentionalOverride, new_id};
use serde::{Deserialize, Serialize};

use crate::BlockEngine;
use crate::engine::ExtensionRuleInputs;

const CHALLENGE_LIFETIME: Duration = Duration::from_secs(5 * 60);

#[derive(Deserialize)]
pub struct OverrideRequest {
    url: String,
    #[serde(flatten)]
    action: OverrideAction,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum OverrideAction {
    Question,
    #[serde(skip)]
    QuestionWithStatus,
    Answer {
        list_id: EntityId,
        answer: String,
    },
    Grant {
        list_id: EntityId,
        ticket: EntityId,
        minutes: String,
    },
}

impl OverrideRequest {
    pub fn question(url: String) -> Self {
        Self {
            url,
            action: OverrideAction::Question,
        }
    }

    pub fn question_with_status(url: String) -> Self {
        Self {
            url,
            action: OverrideAction::QuestionWithStatus,
        }
    }

    pub fn answer(url: String, list_id: EntityId, answer: String) -> Self {
        Self {
            url,
            action: OverrideAction::Answer { list_id, answer },
        }
    }

    pub fn grant(url: String, list_id: EntityId, ticket: EntityId, minutes: String) -> Self {
        Self {
            url,
            action: OverrideAction::Grant {
                list_id,
                ticket,
                minutes,
            },
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OverrideReply {
    Unavailable,
    #[serde(skip)]
    AlreadyActive {
        hostname: String,
        expires_at_ms: i64,
        still_blocked: bool,
    },
    Question {
        list_id: EntityId,
        list_name: String,
        question: String,
    },
    IncorrectAnswer,
    Verified {
        ticket: EntityId,
    },
    InvalidDuration,
    Granted,
}

/// A persisted website override with its UTC expiry in Unix milliseconds.
#[derive(Debug, PartialEq, Eq)]
pub struct SiteGrant {
    pub hostname: String,
    pub expires_at_ms: i64,
}

pub(crate) type OverrideChallenges = HashMap<(EntityId, String), Challenge>;

pub(crate) struct Challenge {
    ticket: EntityId,
    pub(crate) config: IntentionalOverride,
    created: Instant,
}

impl BlockEngine {
    /// List the unexpired grants on currently active lists with IOV enabled.
    pub fn active_website_overrides(&self, now: DateTime<Local>) -> Result<Vec<SiteGrant>> {
        Ok(self
            .active_website_overrides_by_list(now)?
            .into_iter()
            .map(|(_, grant)| grant)
            .collect())
    }

    pub fn active_website_overrides_by_list(
        &self,
        now: DateTime<Local>,
    ) -> Result<Vec<(&BlockList, SiteGrant)>> {
        let mut candidates = self
            .block_lists()
            .iter()
            .filter(|list| {
                list.enabled
                    && list
                        .intentional_override
                        .as_ref()
                        .is_some_and(|config| config.enabled)
            })
            .peekable();
        if candidates.peek().is_none() {
            return Ok(Vec::new());
        }
        let grants = self.db().unexpired_site_grants(now.timestamp_millis())?;
        if grants.is_empty() {
            return Ok(Vec::new());
        }
        // The tray checks on every enforcement refresh. Only evaluate
        // schedules for lists with a live grant, once per list.
        let owners: HashMap<_, _> = candidates
            .map(|list| (list.id.to_string(), (list, std::cell::OnceCell::new())))
            .collect();
        Ok(grants
            .into_iter()
            .filter_map(|(id, grant)| {
                let &(list, ref active) = owners.get(&id)?;
                active
                    .get_or_init(|| list.is_effectively_active_at(now))
                    .then_some((list, grant))
            })
            .collect())
    }

    /// Revoke only the grants represented by the selected tray menu entries.
    /// Expiry is part of the match so a stale menu cannot delete a replacement.
    #[tracing::instrument(skip_all)]
    pub fn cancel_website_overrides<'a>(
        &self,
        grants: impl IntoIterator<Item = (EntityId, &'a SiteGrant)>,
        now: DateTime<Local>,
    ) -> Result<()> {
        self.db().cancel_site_grants(grants, now.timestamp_millis())
    }

    #[tracing::instrument(skip_all)]
    pub fn intentional_override(
        &mut self,
        request: OverrideRequest,
        allowance_domains: &[String],
    ) -> Result<OverrideReply> {
        self.respond_to_override(
            request,
            allowance_domains,
            focuser_common::blocking_time::local_now(),
            Instant::now(),
        )
    }

    fn respond_to_override(
        &mut self,
        request: OverrideRequest,
        allowance_domains: &[String],
        now: DateTime<Local>,
        instant: Instant,
    ) -> Result<OverrideReply> {
        use OverrideReply::*;

        self.override_challenges
            .retain(|_, c| instant.duration_since(c.created) < CHALLENGE_LIFETIME);
        let Some(site) = Site::parse(&request.url) else {
            return Ok(Unavailable);
        };
        let inputs = self.rule_inputs_at(now);
        let report_status = matches!(request.action, OverrideAction::QuestionWithStatus);
        let list_id = match &request.action {
            OverrideAction::Question | OverrideAction::QuestionWithStatus => None,
            OverrideAction::Answer { list_id, .. } | OverrideAction::Grant { list_id, .. } => {
                Some(*list_id)
            }
        };
        let grants = self.db().active_site_grants(now.timestamp_millis())?;
        let matching: Vec<_> = inputs
            .website_scopes()
            .filter(|(list, scope)| {
                site.blocked_by(&scope.rules)
                    && !(list
                        .intentional_override
                        .as_ref()
                        .is_some_and(|config| config.enabled)
                        && grants
                            .get(&list.id.to_string())
                            .is_some_and(|entries| entries.contains(&site.hostname)))
            })
            .collect();
        let shared = matching
            .iter()
            .any(|(_, scope)| scope.shared_permits.is_some());
        let has_allowance = !shared && any_host_matches(allowance_domains, &site.hostname);
        let mut still_blocked = false;
        let eligible = matching.into_iter().find_map(|(list, scope)| {
            if scope.shared_permits == Some(true) || (has_allowance && !scope.scheduled) {
                return None;
            }
            let config = list.intentional_override.as_ref().filter(|c| c.enabled);
            still_blocked = true;
            if list_id.is_some_and(|id| id != list.id) {
                return None;
            }
            Some((list.id, list.name.clone(), config?.clone()))
        });
        let Some((id, list_name, config)) = eligible else {
            if report_status
                && let Some(expires_at_ms) = self
                    .active_website_overrides(now)?
                    .into_iter()
                    .filter(|grant| grant.hostname == site.hostname)
                    .map(|grant| grant.expires_at_ms)
                    .min()
            {
                return Ok(AlreadyActive {
                    hostname: site.hostname,
                    expires_at_ms,
                    still_blocked,
                });
            }
            return Ok(Unavailable);
        };

        match request.action {
            OverrideAction::Question | OverrideAction::QuestionWithStatus => Ok(Question {
                list_id: id,
                list_name,
                question: config.question,
            }),
            OverrideAction::Answer { answer, .. } => {
                if !config.accepts(&answer) {
                    return Ok(IncorrectAnswer);
                }
                let ticket = new_id();
                self.override_challenges.insert(
                    (id, site.hostname),
                    Challenge {
                        ticket,
                        config,
                        created: instant,
                    },
                );
                Ok(Verified { ticket })
            }
            OverrideAction::Grant {
                ticket, minutes, ..
            } => {
                let key = (id, site.hostname);
                if !self.override_challenges.get(&key).is_some_and(|challenge| {
                    challenge.ticket == ticket && challenge.config == config
                }) {
                    return Ok(Unavailable);
                }
                let Some(expires_at) = expiration(now.timestamp_millis(), &minutes) else {
                    return Ok(InvalidDuration);
                };
                if !self.db().save_site_grant(
                    id,
                    &config,
                    &key.1,
                    expires_at,
                    now.timestamp_millis(),
                )? {
                    return Ok(Unavailable);
                }
                self.override_challenges.remove(&key);
                Ok(Granted)
            }
        }
    }

    /// Compile temporary grants into the existing per-list rules understood by
    /// the official clients. The flat fields are kept for older readers.
    pub fn extension_rules_with_overrides(
        &self,
        allowance_domains: &[String],
        spent_domains: &[String],
    ) -> Result<ExtensionRuleSet> {
        self.extension_rules_with_overrides_at(
            allowance_domains,
            spent_domains,
            focuser_common::blocking_time::local_now(),
        )
    }

    fn extension_rules_with_overrides_at(
        &self,
        allowance_domains: &[String],
        spent_domains: &[String],
        now: DateTime<Local>,
    ) -> Result<ExtensionRuleSet> {
        Ok(self
            .rule_inputs_with_overrides_at(now)?
            .compile(allowance_domains, spent_domains))
    }

    pub(crate) fn rule_inputs_with_overrides_at(
        &self,
        now: DateTime<Local>,
    ) -> Result<ExtensionRuleInputs> {
        let mut inputs = self.rule_inputs_at(now);
        if inputs.active_lists().any(|(list, _)| {
            list.intentional_override
                .as_ref()
                .is_some_and(|config| config.enabled)
        }) {
            inputs.grants = self.db().active_site_grants(now.timestamp_millis())?;
        }
        Ok(inputs)
    }
}

fn expiration(now: i64, minutes: &str) -> Option<i64> {
    let digits = minutes.trim();
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return None;
    }
    let minutes = digits.parse::<i64>().unwrap_or(i64::MAX);
    Some(
        now.saturating_add(minutes.saturating_mul(60_000))
            .min(DateTime::<Utc>::MAX_UTC.timestamp_millis()),
    )
}

pub(crate) struct Site<'a> {
    url: &'a str,
    raw_host: &'a str,
    hostname: String,
    path: String,
}

impl<'a> Site<'a> {
    pub(crate) fn parse(url: &'a str) -> Option<Self> {
        // The browser supplies a serialized URL. Keep the authority and path
        // separate so a hostname mentioned in a query can never name a grant.
        let (scheme, bare) = url.split_once("://")?;
        if !matches!(scheme, "http" | "https") || url.chars().any(char::is_whitespace) {
            return None;
        }
        let boundary = bare.find(['/', '?', '#']).unwrap_or(bare.len());
        let host_port = bare[..boundary].rsplit('@').next()?;
        let raw_host = if host_port.starts_with('[') {
            let end = host_port.find(']')?;
            host_port[1..end].parse::<std::net::Ipv6Addr>().ok()?;
            &host_port[..=end]
        } else {
            let host = host_port.split(':').next()?;
            if host.is_empty() || host.contains(['\\', '%', '[', ']']) {
                return None;
            }
            host
        };
        let hostname = if raw_host.starts_with('[') {
            raw_host.to_ascii_lowercase()
        } else {
            canonical_host(raw_host)
        };
        if hostname.is_empty()
            || (!hostname.starts_with('[')
                && !hostname
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.' | b'_')))
        {
            return None;
        }
        let path = bare[boundary..].split('#').next()?.to_lowercase();
        let path = if path.starts_with('/') {
            path
        } else {
            format!("/{path}")
        };
        Some(Self {
            url,
            raw_host,
            hostname,
            path,
        })
    }

    fn allowed_by(&self, rules: &ExtensionRuleSet) -> bool {
        any_host_matches(&rules.allowed_domains, self.raw_host)
            || rules
                .allowed_wildcards
                .iter()
                .any(|rule| wildcard_matches(rule, self.raw_host))
            || rules.allowed_url_paths.iter().any(|entry| {
                entry.find('/').is_some_and(|split| {
                    let (host, path) = entry.split_at(split);
                    self.matches_page(host, path)
                })
            })
    }

    pub(crate) fn matches_page(&self, host: &str, path: &str) -> bool {
        host_matches(host, self.raw_host)
            && self
                .path
                .strip_prefix(&path.to_lowercase())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '&']))
    }

    fn blocked_by(&self, rules: &ExtensionRuleSet) -> bool {
        if self.allowed_by(rules) {
            return false;
        }
        let url = self.url.to_lowercase();
        rules.block_entire_internet
            || any_host_matches(&rules.blocked_domains, self.raw_host)
            || rules
                .blocked_keywords
                .iter()
                .chain(&rules.blocked_url_paths)
                .any(|rule| url.contains(&rule.to_lowercase()))
            || rules
                .blocked_wildcards
                .iter()
                .any(|pattern| website_wildcard_matches_url(pattern, self.raw_host, &url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;
    use focuser_common::types::{BlockList, ExceptionRule, WebsiteRule};
    use serde_json::{Value, json};

    const URL: &str = "https://www.example.com/watch";

    fn configured_list(db: &Database) -> BlockList {
        let mut list = BlockList::new("Focus");
        list.websites.push(WebsiteRule::domain("example.com"));
        list.intentional_override = Some(IntentionalOverride {
            enabled: true,
            question: "Why open this?".into(),
            answer_hash: IntentionalOverride::hash_answer("  Planned Research ").unwrap(),
        });
        db.create_block_list(&list).unwrap();
        list
    }

    fn respond(engine: &mut BlockEngine, action: Value, now: DateTime<Local>) -> OverrideReply {
        engine
            .respond_to_override(
                serde_json::from_value(action).unwrap(),
                &[],
                now,
                Instant::now(),
            )
            .unwrap()
    }

    #[test]
    fn exact_answer_and_site_bound_ticket_are_required_and_reusable_after_expiry() {
        let db = Database::open_in_memory().unwrap();
        let list = configured_list(&db);
        let mut engine = BlockEngine::new(db).unwrap();
        let now = Local::now();
        let answer = |value: &str| json!({"url": URL, "action": "answer", "list_id": list.id, "answer": value});
        for wrong in ["Research", "Planned  Research", "Planned Research!"] {
            assert!(matches!(
                respond(&mut engine, answer(wrong), now),
                OverrideReply::IncorrectAnswer
            ));
        }
        let OverrideReply::Verified { ticket } =
            respond(&mut engine, answer("\tPLANned reSEARCH\n"), now)
        else {
            panic!("normalization should preserve the correct answer")
        };
        let grant = |url: &str, ticket, minutes: &str| json!({"url": url, "action": "grant", "list_id": list.id, "ticket": ticket, "minutes": minutes});
        for action in [
            grant(URL, new_id(), "2"),
            grant("https://mail.example.com/", ticket, "2"),
        ] {
            assert!(matches!(
                respond(&mut engine, action, now),
                OverrideReply::Unavailable
            ));
        }
        for minutes in ["0", "-1", "1.5", "1e2", "", "+1"] {
            assert!(matches!(
                respond(&mut engine, grant(URL, ticket, minutes), now),
                OverrideReply::InvalidDuration
            ));
        }
        assert!(matches!(
            respond(&mut engine, grant(URL, ticket, " 002 "), now),
            OverrideReply::Granted
        ));
        let expires = now + chrono::Duration::minutes(2);
        assert_eq!(
            engine
                .active_website_overrides(expires - chrono::Duration::milliseconds(1))
                .unwrap(),
            [SiteGrant {
                hostname: "example.com".into(),
                expires_at_ms: expires.timestamp_millis()
            }]
        );
        assert!(engine.active_website_overrides(expires).unwrap().is_empty());
        let rules = engine
            .extension_rules_with_overrides_at(&[], &[], now)
            .unwrap();
        assert_eq!(rules.scopes[0].rules.allowed_wildcards, ["example.com"]);
        assert!(rules.allowed_domains.is_empty());
        assert!(
            engine
                .extension_rules_with_overrides_at(&[], &[], expires)
                .unwrap()
                .scopes
                .is_empty()
        );
        assert!(matches!(
            respond(&mut engine, grant(URL, ticket, "2"), expires),
            OverrideReply::Unavailable
        ));
        assert!(matches!(
            respond(&mut engine, answer("planned research"), expires),
            OverrideReply::Verified { .. }
        ));
    }

    #[test]
    fn grant_survives_reopening_the_db_and_is_removed_when_settings_change() {
        use chrono::{Datelike, NaiveTime};
        use focuser_common::{
            allowance::{Allowance, AllowanceMatch},
            types::{Protection, Schedule, TimeSlot},
        };

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("focuser.db");
        let db = Database::open(&file).unwrap();
        let mut list = configured_list(&db);
        let mut overlap = BlockList::new("Independent");
        overlap.websites.push(WebsiteRule::keyword("watch"));
        let now = Local::now();
        overlap.protection = Some(Protection::for_duration(30));
        overlap.schedule = Some(Schedule {
            id: overlap.id,
            name: "Today".into(),
            enabled: true,
            time_slots: vec![TimeSlot::new(now.weekday(), NaiveTime::MIN, NaiveTime::MIN)],
        });
        let allowance = Allowance::new(AllowanceMatch::Domain("spent.test".into()), 10, false);
        db.create_allowance(&allowance).unwrap();
        db.increment_allowance_usage_on(allowance.id, 10, now.date_naive())
            .unwrap();
        db.create_block_list(&overlap).unwrap();
        let mut engine = BlockEngine::new(db).unwrap();
        let OverrideReply::Verified { ticket } = respond(
            &mut engine,
            json!({
                "url":URL, "action":"answer", "list_id":list.id, "answer":"planned research"
            }),
            now,
        ) else {
            panic!("expected a ticket")
        };
        assert!(matches!(
            respond(
                &mut engine,
                json!({
                    "url":URL, "action":"grant", "list_id":list.id, "ticket":ticket, "minutes":"9999999999999999999999999"
                }),
                now
            ),
            OverrideReply::Granted
        ));
        drop(engine);

        let mut reopened = BlockEngine::new(Database::open(&file).unwrap()).unwrap();
        let first_poll = reopened
            .browser_rule_inputs_at(now, true)
            .unwrap()
            .browser_rules()
            .unwrap();
        assert!(first_poll.locked);
        assert!(first_poll.blocked_domains.contains(&"spent.test".into()));
        let rules = reopened
            .extension_rules_with_overrides_at(&[], &[], now)
            .unwrap();
        assert_eq!(rules.scopes.len(), 2);
        assert!(
            rules
                .scopes
                .iter()
                .any(|s| s.rules.allowed_wildcards.is_empty()
                    && s.rules.blocked_keywords == ["watch"])
        );
        assert!(
            rules
                .scopes
                .iter()
                .any(|s| s.rules.allowed_wildcards == ["example.com"])
        );
        assert_eq!(
            expiration(now.timestamp_millis(), "9999999999999999999999999"),
            Some(DateTime::<Utc>::MAX_UTC.timestamp_millis())
        );
        assert_eq!(reopened.active_website_overrides(now).unwrap().len(), 1);
        for enabled in [false, true] {
            list.intentional_override.as_mut().unwrap().enabled = enabled;
            reopened.db().update_block_list(&list).unwrap();
            reopened.refresh().unwrap();
            assert!(reopened.active_website_overrides(now).unwrap().is_empty());
            assert!(
                reopened
                    .extension_rules_with_overrides_at(&[], &[], now)
                    .unwrap()
                    .scopes
                    .is_empty()
            );
        }
    }

    #[test]
    fn browser_inputs_track_grants_expiry_and_revocation_without_releasing_other_lists() {
        use chrono::{Datelike, NaiveTime, TimeZone};
        use focuser_common::types::{Schedule, TimeSlot};
        let db = Database::open_in_memory().unwrap();
        let list = configured_list(&db);
        let mut other = BlockList::new("Independent");
        other.websites.push(WebsiteRule::domain("example.com"));
        db.create_block_list(&other).unwrap();
        let now = Local.with_ymd_and_hms(2026, 9, 28, 12, 0, 0).unwrap();
        let mut shared = BlockList::new("Shared");
        shared.websites.push(WebsiteRule::domain("separate.test"));
        shared.schedule = Some(Schedule {
            id: shared.id,
            name: "Monday".into(),
            enabled: true,
            time_slots: vec![TimeSlot::new(now.weekday(), NaiveTime::MIN, NaiveTime::MIN)],
        });
        shared.shared_allowance =
            Some(focuser_common::allowance::SharedAllowanceConfig { minutes: 1 });
        db.create_block_list(&shared).unwrap();
        let engine = BlockEngine::new(db).unwrap();
        let expires = now + chrono::Duration::minutes(1);
        let poll = |at| engine.browser_rule_inputs_at(at, true).unwrap();
        let before = poll(now);
        assert!(
            engine
                .db()
                .save_site_grant(
                    list.id,
                    list.intentional_override.as_ref().unwrap(),
                    "example.com",
                    expires.timestamp_millis(),
                    now.timestamp_millis()
                )
                .unwrap()
        );
        let granted = poll(expires - chrono::Duration::milliseconds(1));
        assert!(granted != before && granted == poll(now));
        let rules = granted.browser_rules().unwrap();
        let site = Site::parse(URL).unwrap();
        assert_eq!(rules.scopes.len(), 3);
        assert!(rules.scopes.iter().any(|s| s.shared_permits == Some(true)));
        assert_eq!(
            rules
                .scopes
                .iter()
                .filter(|s| site.blocked_by(&s.rules))
                .count(),
            1
        );
        assert!(poll(expires) == before);
        assert_eq!(
            before
                .browser_rules()
                .unwrap()
                .scopes
                .iter()
                .filter(|s| site.blocked_by(&s.rules))
                .count(),
            2
        );
        let grants = engine.active_website_overrides_by_list(now).unwrap();
        engine
            .cancel_website_overrides(grants.iter().map(|(list, grant)| (list.id, grant)), now)
            .unwrap();
        assert!(poll(now) == before);
    }

    #[test]
    fn cancelling_overlapping_grants_preserves_other_lists_and_newly_issued_grants() {
        let db = Database::open_in_memory().unwrap();
        let first = configured_list(&db);
        let mut second = configured_list(&db);
        second.websites.push(WebsiteRule::domain("other.test"));
        db.update_block_list(&second).unwrap();
        let engine = BlockEngine::new(db).unwrap();
        let now = Local::now();
        let save = |list: &BlockList, hostname, minutes| {
            assert!(
                engine
                    .db()
                    .save_site_grant(
                        list.id,
                        list.intentional_override.as_ref().unwrap(),
                        hostname,
                        (now + chrono::Duration::minutes(minutes)).timestamp_millis(),
                        now.timestamp_millis(),
                    )
                    .unwrap()
            );
        };
        save(&first, "example.com", 1);
        save(&second, "example.com", 1);
        save(&second, "other.test", 1);
        let read = || engine.active_website_overrides_by_list(now).unwrap();
        let snapshot = read();
        assert_eq!(snapshot.len(), 3);
        let cancel = |grants: &[(&BlockList, SiteGrant)]| {
            engine
                .cancel_website_overrides(grants.iter().map(|(list, grant)| (list.id, grant)), now)
                .unwrap();
        };
        let first_grant = snapshot
            .iter()
            .find(|(list, _)| list.id == first.id)
            .unwrap();
        cancel(std::slice::from_ref(first_grant));
        assert!(read().iter().all(|(list, _)| list.id == second.id));
        assert_eq!(read().len(), 2);
        save(&first, "example.com", 2);
        cancel(&snapshot);
        let remaining = read();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].0.id, first.id);
        cancel(&remaining);
        assert!(read().is_empty());
        assert_eq!(engine.block_lists().len(), 2);
    }

    #[test]
    fn projection_keeps_other_lists_exceptions_and_allowances_independent() {
        let db = Database::open_in_memory().unwrap();
        let mut list = configured_list(&db);
        list.websites.push(WebsiteRule::domain("unrelated.test"));
        db.update_block_list(&list).unwrap();
        let mut other = BlockList::new("Independent");
        other.websites.push(WebsiteRule::keyword("restricted"));
        other
            .exceptions
            .push(ExceptionRule::domain("unrelated.test/allowed"));
        db.create_block_list(&other).unwrap();
        let engine = BlockEngine::new(db).unwrap();
        let now = Local::now();
        let allowances = vec!["metered.test".into()];
        let spent = vec!["example.com".into(), "exhausted.test".into()];
        assert!(
            engine
                .db()
                .save_site_grant(
                    list.id,
                    list.intentional_override.as_ref().unwrap(),
                    "example.com",
                    now.timestamp_millis() + 1000,
                    now.timestamp_millis()
                )
                .unwrap()
        );
        let rules = engine
            .extension_rules_with_overrides_at(&allowances, &spent, now)
            .unwrap();
        let granting = rules
            .scopes
            .iter()
            .find(|s| s.rules.allowed_wildcards == ["example.com"])
            .unwrap();
        assert!(granting.rules.allowed_domains.is_empty());
        assert!(granting.rules.allowed_url_paths.is_empty());
        assert_eq!(rules.allowance_domains, ["metered.test"]);
        assert!(
            rules
                .allowed_url_paths
                .contains(&"unrelated.test/allowed".into())
        );
        for site in [
            "https://example.com/restricted",
            "https://music.example.com/",
            "https://exhausted.test/",
        ] {
            assert!(
                rules
                    .scopes
                    .iter()
                    .any(|s| Site::parse(site).unwrap().blocked_by(&s.rules))
            );
        }
        assert!(rules.scopes.iter().any(|s| {
            Site::parse("https://unrelated.test/allowed")
                .unwrap()
                .blocked_by(&s.rules)
        }));
        let expired = now + chrono::Duration::seconds(1);
        assert_eq!(
            serde_json::to_value(
                engine
                    .extension_rules_with_overrides_at(&allowances, &spent, expired)
                    .unwrap()
            )
            .unwrap(),
            serde_json::to_value(engine.compile_extension_rules_at(&allowances, &spent, expired))
                .unwrap()
        );
    }

    #[test]
    fn independent_schedule_blocks_a_page_through_another_lists_exceptions() {
        use chrono::{Datelike, NaiveTime, TimeZone};
        use focuser_common::types::{Schedule, TimeSlot};

        let db = Database::open_in_memory().unwrap();
        let mut general = BlockList::new("General");
        general.websites.push(WebsiteRule::domain("example.com"));
        general
            .exceptions
            .push(ExceptionRule::domain("example.com/allowed"));
        db.create_block_list(&general).unwrap();

        let at = |hour| {
            Local
                .with_ymd_and_hms(2026, 9, 21, hour, 0, 0)
                .single()
                .unwrap()
        };
        let mut work = BlockList::new("Scheduled");
        work.websites.push(WebsiteRule::keyword("allowed"));
        work.schedule = Some(Schedule {
            id: work.id,
            name: "Work".into(),
            enabled: true,
            time_slots: vec![TimeSlot::new(
                at(9).weekday(),
                NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
            )],
        });
        db.create_block_list(&work).unwrap();

        let engine = BlockEngine::new(db).unwrap();
        let site = Site::parse("https://example.com/allowed").unwrap();
        let allowance = ["example.com".to_owned()];
        let before = engine.compile_extension_rules_at(&allowance, &[], at(8));
        assert!(!site.blocked_by(&before));
        let active = engine.compile_extension_rules_at(&allowance, &[], at(9));
        assert_eq!(active.allowance_domains, allowance);
        assert_eq!(active.scopes.len(), 2);
        assert!(
            active
                .scopes
                .iter()
                .all(|scope| site.blocked_by(&scope.rules) == scope.scheduled)
        );
        let after = engine.compile_extension_rules_at(&allowance, &[], at(17));
        assert!(!site.blocked_by(&after));
        assert_ne!(before.version, active.version);
        assert_eq!(before.version, after.version);
    }

    #[test]
    fn scheduled_list_and_active_allowance_control_eligibility() {
        use chrono::{Datelike, NaiveTime, TimeZone};
        use focuser_common::types::{Schedule, TimeSlot};
        let db = Database::open_in_memory().unwrap();
        let mut list = configured_list(&db);
        let now = Local.with_ymd_and_hms(2026, 12, 11, 12, 0, 0).unwrap();
        list.schedule = Some(Schedule {
            id: new_id(),
            name: "Work".into(),
            enabled: true,
            time_slots: vec![TimeSlot {
                day: now.weekday(),
                start: NaiveTime::from_hms_opt(11, 0, 0).unwrap(),
                end: NaiveTime::from_hms_opt(13, 0, 0).unwrap(),
            }],
        });
        db.update_block_list(&list).unwrap();
        let mut engine = BlockEngine::new(db).unwrap();
        let question = || OverrideRequest::question(URL.into());
        assert!(matches!(
            engine
                .respond_to_override(question(), &[], now, Instant::now())
                .unwrap(),
            OverrideReply::Question { .. }
        ));
        assert!(matches!(
            engine
                .respond_to_override(
                    question(),
                    &[],
                    now + chrono::Duration::hours(2),
                    Instant::now()
                )
                .unwrap(),
            OverrideReply::Unavailable
        ));
        assert!(matches!(
            engine
                .respond_to_override(question(), &["example.com".into()], now, Instant::now())
                .unwrap(),
            OverrideReply::Question { .. }
        ));
        assert!(
            engine
                .db()
                .save_site_grant(
                    list.id,
                    list.intentional_override.as_ref().unwrap(),
                    "example.com",
                    (now + chrono::Duration::hours(4)).timestamp_millis(),
                    now.timestamp_millis()
                )
                .unwrap()
        );
        assert!(
            engine
                .extension_rules_with_overrides_at(&[], &[], now)
                .unwrap()
                .scopes[0]
                .scheduled
        );
        assert_eq!(engine.active_website_overrides(now).unwrap().len(), 1);
        assert!(
            engine
                .active_website_overrides(now + chrono::Duration::hours(2))
                .unwrap()
                .is_empty()
        );
        assert!(
            engine
                .extension_rules_with_overrides_at(&[], &[], now + chrono::Duration::hours(2))
                .unwrap()
                .scopes
                .is_empty()
        );
    }

    #[test]
    fn active_override_status_preserves_independent_blockers_and_challenges() {
        let db = Database::open_in_memory().unwrap();
        let granted = configured_list(&db);
        let mut overlap = BlockList::new("Independent");
        overlap.websites.push(WebsiteRule::domain("example.com"));
        db.create_block_list(&overlap).unwrap();
        let mut engine = BlockEngine::new(db).unwrap();
        let now = Local::now();
        let expiry = now.timestamp_millis() + 60_000;
        assert!(
            engine
                .db()
                .save_site_grant(
                    granted.id,
                    granted.intentional_override.as_ref().unwrap(),
                    "example.com",
                    expiry,
                    now.timestamp_millis()
                )
                .unwrap()
        );
        let status = |engine: &mut BlockEngine, now| {
            engine
                .respond_to_override(
                    OverrideRequest::question_with_status(URL.into()),
                    &[],
                    now,
                    Instant::now(),
                )
                .unwrap()
        };
        assert!(
            matches!(status(&mut engine, now), OverrideReply::AlreadyActive {
            hostname, expires_at_ms, still_blocked: true
        } if hostname == "example.com" && expires_at_ms == expiry)
        );
        assert!(matches!(
            engine
                .intentional_override(OverrideRequest::question(URL.into()), &[])
                .unwrap(),
            OverrideReply::Unavailable
        ));
        overlap.intentional_override = granted.intentional_override;
        engine.db().update_block_list(&overlap).unwrap();
        engine.refresh().unwrap();
        assert!(
            matches!(status(&mut engine, now), OverrideReply::Question { list_id, .. } if list_id == overlap.id)
        );
        overlap.enabled = false;
        engine.db().update_block_list(&overlap).unwrap();
        engine.refresh().unwrap();
        assert!(matches!(
            status(&mut engine, now),
            OverrideReply::AlreadyActive {
                still_blocked: false,
                ..
            }
        ));
        assert!(
            matches!(status(&mut engine, now + chrono::Duration::minutes(1)), OverrideReply::Question { list_id, .. } if list_id == granted.id)
        );
    }

    #[test]
    fn only_matching_active_lists_offer_questions() {
        let db = Database::open_in_memory().unwrap();
        let mut list = configured_list(&db);
        list.websites = vec![WebsiteRule::wildcard("example.com/watch*")];
        list.exceptions
            .push(ExceptionRule::domain("example.com/watch/allowed"));
        db.update_block_list(&list).unwrap();
        let mut engine = BlockEngine::new(db).unwrap();
        let now = Local::now();
        let question = |url| json!({"url":url,"action":"question"});
        for url in [
            "file:///example.com/watch",
            "https://other.test/?next=example.com/watch",
            "https://example.com/watch/allowed?foo=bar",
        ] {
            assert!(matches!(
                respond(&mut engine, question(url), now),
                OverrideReply::Unavailable
            ));
        }
        assert!(matches!(
            respond(&mut engine, question(URL), now),
            OverrideReply::Question { .. }
        ));
        list.enabled = false;
        engine.db().update_block_list(&list).unwrap();
        engine.refresh().unwrap();
        assert!(matches!(
            respond(&mut engine, question(URL), now),
            OverrideReply::Unavailable
        ));
    }
}
