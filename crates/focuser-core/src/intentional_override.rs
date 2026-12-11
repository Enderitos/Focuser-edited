use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use focuser_common::error::Result;
use focuser_common::extension::{ExtensionListScope, ExtensionRuleSet};
use focuser_common::host::{any_host_matches, canonical_host, host_matches, wildcard_matches};
use focuser_common::types::{EntityId, IntentionalOverride, new_id};
use serde::{Deserialize, Serialize};

use crate::BlockEngine;

const CHALLENGE_LIFETIME: Duration = Duration::from_secs(5 * 60);

#[derive(Deserialize)]
pub struct OverrideRequest {
    url: String,
    // When YouTube reports a channel rule, the extension supplies the channel
    // URL as well as the actual navigation. The grant is tied to the latter.
    channel_url: Option<String>,
    #[serde(flatten)]
    action: OverrideAction,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum OverrideAction {
    Question,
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

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum OverrideReply {
    Unavailable,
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

pub(crate) type OverrideChallenges = HashMap<(EntityId, String), Challenge>;

pub(crate) struct Challenge {
    ticket: EntityId,
    pub(crate) config: IntentionalOverride,
    created: Instant,
}

#[derive(Serialize)]
pub(crate) struct SiteGrant {
    pub hostname: String,
    /// UTC milliseconds, within the range of JavaScript's exact integers.
    pub expires_at: i64,
}

/// This data travels only on the desktop HTTP API, outside the legacy rule
/// fields. A grant can affect one list and one exact host.
#[derive(Serialize)]
pub struct OverrideScope {
    #[serde(flatten)]
    scope: ExtensionListScope,
    grants: Vec<SiteGrant>,
}

impl BlockEngine {
    #[tracing::instrument(skip_all)]
    pub fn intentional_override(
        &mut self,
        request: OverrideRequest,
        allowance_domains: &[String],
    ) -> Result<OverrideReply> {
        self.respond_to_override(request, allowance_domains, Local::now(), Instant::now())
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
        let channel = request
            .channel_url
            .as_deref()
            .and_then(Site::parse)
            .filter(|channel| {
                matches!(
                    site.hostname.as_str(),
                    "youtube.com" | "m.youtube.com" | "youtu.be"
                ) && channel.hostname == "youtube.com"
                    && ["/@", "/channel/", "/c/", "/user/"]
                        .iter()
                        .any(|prefix| channel.path.starts_with(prefix))
            });
        let list_id = match &request.action {
            OverrideAction::Question => None,
            OverrideAction::Answer { list_id, .. } | OverrideAction::Grant { list_id, .. } => {
                Some(*list_id)
            }
        };
        let grants = self.db().active_site_grants(now.timestamp_millis())?;
        let matching: Vec<_> = self
            .website_scopes_at(now)
            .filter(|(_, scope)| {
                site.blocked_by(&scope.rules)
                    || channel
                        .as_ref()
                        .is_some_and(|site| site.blocked_by(&scope.rules))
            })
            .collect();
        let shared = matching
            .iter()
            .any(|(_, scope)| scope.shared_permits.is_some());
        let has_allowance = !shared && any_host_matches(allowance_domains, &site.hostname);
        let eligible = matching.into_iter().find_map(|(list, scope)| {
            let config = list.intentional_override.as_ref().filter(|c| c.enabled)?;
            let already_granted = grants
                .get(&list.id.to_string())
                .is_some_and(|grants| grants.iter().any(|grant| grant.hostname == site.hostname));
            if list_id.is_some_and(|id| id != list.id)
                || already_granted
                || scope.shared_permits == Some(true)
                || (has_allowance && !scope.scheduled)
            {
                return None;
            }
            Some((list.id, list.name.clone(), config.clone()))
        });
        let Some((id, list_name, config)) = eligible else {
            return Ok(Unavailable);
        };

        match request.action {
            OverrideAction::Question => Ok(Question {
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

    /// An empty array advertises support without changing blocking. Scoped
    /// rules are sent only when at least one currently active list has a grant.
    #[tracing::instrument(skip_all)]
    pub fn intentional_override_scopes(
        &self,
        spent_domains: &[String],
    ) -> Result<Option<Vec<OverrideScope>>> {
        self.intentional_override_scopes_at(spent_domains, Local::now())
    }

    fn intentional_override_scopes_at(
        &self,
        spent_domains: &[String],
        now: DateTime<Local>,
    ) -> Result<Option<Vec<OverrideScope>>> {
        let enabled = |list: &focuser_common::types::BlockList| {
            list.intentional_override
                .as_ref()
                .is_some_and(|config| config.enabled)
        };
        if !self
            .block_lists()
            .iter()
            .any(|list| enabled(list) && list.is_effectively_active_at(now))
        {
            return Ok(None);
        }
        let mut grants = self.db().active_site_grants(now.timestamp_millis())?;
        let mut scopes = Vec::new();
        if !grants.is_empty() {
            for (list, scope) in self.website_scopes_at(now) {
                let list_grants = if enabled(list) {
                    grants.remove(&list.id.to_string()).unwrap_or_default()
                } else {
                    Vec::new()
                };
                scopes.push(OverrideScope {
                    scope,
                    grants: list_grants,
                });
            }
            if scopes.iter().all(|scope| scope.grants.is_empty()) {
                scopes.clear();
            } else if !spent_domains.is_empty() {
                let mut rules = ExtensionRuleSet::empty();
                rules.blocked_domains = spent_domains.to_vec();
                scopes.push(OverrideScope {
                    scope: ExtensionListScope {
                        rules,
                        shared_permits: None,
                        scheduled: true,
                    },
                    grants: Vec::new(),
                });
            }
        }
        Ok(Some(scopes))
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

struct Site<'a> {
    url: &'a str,
    bare: &'a str,
    raw_host: &'a str,
    hostname: String,
    path: String,
}

impl<'a> Site<'a> {
    fn parse(url: &'a str) -> Option<Self> {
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
        if hostname.is_empty() {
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
            bare,
            raw_host,
            hostname,
            path,
        })
    }

    fn blocked_by(&self, rules: &ExtensionRuleSet) -> bool {
        if any_host_matches(&rules.allowed_domains, self.raw_host)
            || rules
                .allowed_wildcards
                .iter()
                .any(|rule| wildcard_matches(rule, self.raw_host))
            || rules.allowed_url_paths.iter().any(|entry| {
                entry.split_once('/').is_some_and(|(host, path)| {
                    host_matches(host, self.raw_host)
                        && self
                            .path
                            .strip_prefix(&format!("/{}", path.to_lowercase()))
                            .is_some_and(|rest| {
                                rest.is_empty() || rest.starts_with(['/', '?', '&'])
                            })
                })
            })
        {
            return false;
        }
        let url = self.url.to_lowercase();
        let bare = self.bare.to_lowercase();
        rules.block_entire_internet
            || any_host_matches(&rules.blocked_domains, self.raw_host)
            || rules
                .blocked_keywords
                .iter()
                .chain(&rules.blocked_url_paths)
                .any(|rule| url.contains(&rule.to_lowercase()))
            || rules.blocked_wildcards.iter().any(|pattern| {
                let regex = regex::escape(&pattern.to_lowercase())
                    .replace(r"\*", ".*")
                    .replace(r"\?", ".");
                wildcard_matches(pattern, self.raw_host)
                    || regex::Regex::new(&format!("^(?:{regex})$")).is_ok_and(|re| {
                        re.is_match(&url)
                            || re.is_match(&bare)
                            || bare
                                .strip_prefix("www.")
                                .is_some_and(|bare| re.is_match(bare))
                    })
            })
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
        let rules = engine
            .intentional_override_scopes_at(&[], now)
            .unwrap()
            .unwrap();
        assert_eq!(rules[0].grants[0].hostname, "example.com");
        assert_eq!(rules[0].grants[0].expires_at, expires.timestamp_millis());
        assert!(
            engine
                .intentional_override_scopes_at(&[], expires)
                .unwrap()
                .unwrap()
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
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("focuser.db");
        let db = Database::open(&file).unwrap();
        let mut list = configured_list(&db);
        let mut overlap = BlockList::new("Independent");
        overlap.websites.push(WebsiteRule::keyword("watch"));
        db.create_block_list(&overlap).unwrap();
        let mut engine = BlockEngine::new(db).unwrap();
        let now = Local::now();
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
        let scopes = reopened
            .intentional_override_scopes_at(&[], now)
            .unwrap()
            .unwrap();
        assert_eq!(scopes.len(), 2);
        assert!(
            scopes
                .iter()
                .any(|s| s.grants.is_empty() && s.scope.rules.blocked_keywords == ["watch"])
        );
        let grant = scopes.iter().find_map(|s| s.grants.first()).unwrap();
        assert_eq!(
            grant.expires_at,
            DateTime::<Utc>::MAX_UTC.timestamp_millis()
        );
        list.intentional_override.as_mut().unwrap().enabled = false;
        reopened.db().update_block_list(&list).unwrap();
        reopened.refresh().unwrap();
        assert!(
            reopened
                .intentional_override_scopes_at(&[], now)
                .unwrap()
                .is_none()
        );
        list.intentional_override.as_mut().unwrap().enabled = true;
        reopened.db().update_block_list(&list).unwrap();
        reopened.refresh().unwrap();
        assert!(
            reopened
                .intentional_override_scopes_at(&[], now)
                .unwrap()
                .unwrap()
                .is_empty()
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
