use chrono::{DateTime, Local, Utc};
use focuser_common::error::Result;
use focuser_common::extension::ExtensionRuleSet;
use focuser_common::host::{hosts_entries, name_patterns, website_wildcard_for_matching};
use focuser_common::ipc::ProtectionInfo;
use focuser_common::types::{BlockList, EntityId, ExceptionType, WebsiteMatchType};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::{debug, info};

use crate::db::Database;

/// The blocking engine evaluates rules against domains and processes.
///
/// It loads block lists from the database and determines what should be blocked.
pub struct BlockEngine {
    pub(crate) override_challenges: crate::intentional_override::OverrideChallenges,
    db: Database,
    /// Cached block lists for fast evaluation (refreshed periodically).
    cached_lists: Arc<[BlockList]>,
    /// The list of a focus session that is locked, and its rounds to go.
    locked_session: Option<(EntityId, u32)>,
}

/// Inputs to the browser projection. Keep the Stage 1 snapshot alive so its
/// identity cannot be reused while a response still references it.
pub struct ExtensionRuleInputs {
    lists: Arc<[BlockList]>,
    // Index in the snapshot and the current shared allowance decision.
    active: Vec<(usize, Option<bool>)>,
    pub locked: bool,
    pub(crate) grants: HashMap<String, Vec<String>>,
    daily: Vec<(String, bool)>,
    exemptions_enabled: bool,
}

impl PartialEq for ExtensionRuleInputs {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.lists, &other.lists)
            && self.active == other.active
            && self.locked == other.locked
            && self.grants == other.grants
            && self.daily == other.daily
            && self.exemptions_enabled == other.exemptions_enabled
    }
}

impl BlockEngine {
    pub fn new(db: Database) -> Result<Self> {
        upgrade_exceptions(&db)?;
        let cached_lists = db.block_lists_snapshot()?;
        let locked_session = locked_session(&db)?;
        info!(count = cached_lists.len(), "Block engine initialized");
        Ok(Self {
            override_challenges: Default::default(),
            db,
            cached_lists,
            locked_session,
        })
    }

    /// Refresh list data after a commit. Time-dependent enforcement is
    /// evaluated by the callers even when the stored lists are unchanged.
    pub fn refresh(&mut self) -> Result<()> {
        let lists = self.db.block_lists_snapshot()?;
        if !Arc::ptr_eq(&self.cached_lists, &lists) {
            self.cached_lists = lists;
            self.override_challenges.retain(|(id, _), challenge| {
                self.cached_lists.iter().any(|list| {
                    list.id == *id && list.intentional_override.as_ref() == Some(&challenge.config)
                })
            });
            debug!(count = self.cached_lists.len(), "Refreshed block lists");
        }
        self.locked_session = locked_session(&self.db)?;
        Ok(())
    }

    /// The list of a focus session that is locked, and its rounds to go (#47).
    pub fn locked_focus_session(&self) -> Option<(EntityId, u32)> {
        self.locked_session
    }

    /// Check if a domain should be blocked.
    /// Returns the name of the first matching block list, or None.
    pub fn check_domain(&self, domain: &str) -> Option<&str> {
        for list in self.cached_lists.iter() {
            if list.should_block_domain(domain)
                && !self
                    .db
                    .shared_permits_at(list, focuser_common::blocking_time::local_now())
            {
                return Some(&list.name);
            }
        }
        None
    }

    /// Check if an app should be blocked.
    /// Returns the name of the first matching block list, or None.
    pub fn check_app(
        &self,
        process_name: &str,
        exe_path: Option<&str>,
        window_title: Option<&str>,
    ) -> Option<&str> {
        self.check_app_with_allowance(process_name, exe_path, window_title, false)
    }

    pub fn check_app_with_allowance(
        &self,
        process_name: &str,
        exe_path: Option<&str>,
        window_title: Option<&str>,
        daily_allowance: bool,
    ) -> Option<&str> {
        let mut now = None;
        for list in self.cached_lists.iter() {
            if list.enabled
                && !list.applications.is_empty()
                && (!daily_allowance
                    || has_hours(list)
                    || list.shared_allowance.is_some()
                    || list.effective_protection().is_some())
                && list.should_block_app(process_name, exe_path, window_title)
                && !(list.shared_allowance.is_some()
                    && focuser_common::session::app_usage_measurable()
                    && self.db.shared_permits_at(
                        list,
                        *now.get_or_insert_with(focuser_common::blocking_time::local_now),
                    ))
            {
                return Some(&list.name);
            }
        }
        None
    }

    /// Whether a list with set hours is blocking this domain right now. Those
    /// hours are a hard block, so an allowance does not reach through them (#17).
    pub fn scheduled_block_on_domain(&self, domain: &str) -> bool {
        self.cached_lists
            .iter()
            .any(|l| has_hours(l) && l.should_block_domain(domain))
    }

    /// The app half of [`Self::scheduled_block_on_domain`].
    pub fn scheduled_block_on_app(&self, exe: &str) -> bool {
        self.cached_lists
            .iter()
            .any(|l| has_hours(l) && l.should_block_app(exe, None, None))
    }

    pub fn shared_covers_app(&self, exe: &str) -> bool {
        self.shared_covers_process(exe, None, None)
    }

    pub fn shared_covers_process(
        &self,
        exe: &str,
        path: Option<&str>,
        title: Option<&str>,
    ) -> bool {
        self.cached_lists.iter().any(|list| {
            list.shared_allowance.is_some()
                && list.should_block_app(exe, path, title)
                && crate::shared_allowance::occurrence(
                    list,
                    focuser_common::blocking_time::local_now(),
                )
                .is_some()
        })
    }

    pub fn shared_covers_domain(&self, domain: &str) -> bool {
        self.cached_lists.iter().any(|l| {
            l.enabled
                && l.shared_allowance.is_some()
                && crate::shared_allowance::covers(l, Some(domain), None, None)
                && crate::shared_allowance::occurrence(
                    l,
                    focuser_common::blocking_time::local_now(),
                )
                .is_some()
        })
    }

    /// Collect all domains that need to be blocked (for hosts file generation).
    pub fn collect_blocked_domains(&self) -> Vec<String> {
        let mut domains = Vec::new();
        for list in self.cached_lists.iter() {
            if list.websites.is_empty() || !list.is_effectively_active() {
                continue;
            }
            for rule in &list.websites {
                if !rule.enabled {
                    continue;
                }
                match &rule.match_type {
                    focuser_common::types::WebsiteMatchType::Domain(d) => {
                        // A hosts file has no wildcards, so both forms are listed.
                        domains.extend(hosts_entries(d));
                    }
                    _ => {
                        // Wildcard, keyword, URL path, and entire internet
                        // can't be represented in hosts file alone.
                        // These need DNS proxy or browser extension support.
                        debug!("Hosts file only supports exact domains");
                    }
                }
            }
        }
        domains.sort();
        domains.dedup();
        domains
    }

    /// Compile all active rules into an `ExtensionRuleSet` that can be pushed
    /// to a connected browser extension.
    ///
    /// This separates rules by type: domains go to both hosts file AND extension,
    /// while keywords/wildcards/URL paths are extension-only.
    pub fn compile_extension_rules(&self) -> ExtensionRuleSet {
        self.compile_extension_rules_with_allowances(&[], &[])
    }

    /// Same as `compile_extension_rules`, with what the allowances say on top.
    ///
    /// `extra_allowed_domains` still have time left today: they act as
    /// temporary exceptions until the daily quota is hit. `spent_domains` have
    /// none left and are blocked for the rest of the day, whether or not a
    /// list names them.
    pub fn compile_extension_rules_with_allowances(
        &self,
        extra_allowed_domains: &[String],
        spent_domains: &[String],
    ) -> ExtensionRuleSet {
        self.compile_extension_rules_at(
            extra_allowed_domains,
            spent_domains,
            focuser_common::blocking_time::local_now(),
        )
    }

    pub(crate) fn compile_extension_rules_at(
        &self,
        extra_allowed_domains: &[String],
        spent_domains: &[String],
        now: chrono::DateTime<chrono::Local>,
    ) -> ExtensionRuleSet {
        self.rule_inputs_at(now)
            .compile(extra_allowed_domains, spent_domains)
    }

    pub(crate) fn rule_inputs_at(&self, now: DateTime<Local>) -> ExtensionRuleInputs {
        let active = self
            .cached_lists
            .iter()
            .enumerate()
            .filter(|(_, list)| list.is_effectively_active_at(now))
            .map(|(index, list)| {
                let permits = self.db.shared_decision_at(list, now);
                (index, permits)
            })
            .collect();
        let locked = self.locked_session.is_some()
            || self.cached_lists.iter().any(|list| {
                list.manual_protection_at(now.with_timezone(&Utc))
                    .is_some_and(|p| p.prevent_modification)
                    || list
                        .scheduled_protection_at(now)
                        .is_some_and(|p| p.prevent_modification)
            });
        ExtensionRuleInputs {
            lists: Arc::clone(&self.cached_lists),
            active,
            locked,
            grants: HashMap::new(),
            daily: Vec::new(),
            exemptions_enabled: false,
        }
    }

    /// Evaluate time and mutable state on every poll. No timestamp or database
    /// revision alone can represent a schedule, unlock, grant or budget.
    pub fn browser_rule_inputs_at(
        &self,
        now: DateTime<Local>,
        connected: bool,
    ) -> Result<ExtensionRuleInputs> {
        let mut inputs = self.rule_inputs_with_overrides_at(now)?;
        inputs.daily = self.db.domain_budgets(now.date_naive())?;
        inputs.exemptions_enabled = !inputs.daily.is_empty()
            && connected
            && !crate::allowance::is_pomodoro_work_phase(&self.db);
        Ok(inputs)
    }
}

impl ExtensionRuleInputs {
    pub(crate) fn active_lists(&self) -> impl Iterator<Item = (&BlockList, Option<bool>)> {
        self.active
            .iter()
            .map(|&(index, permits)| (&self.lists[index], permits))
    }

    pub fn browser_rules(&self) -> Result<ExtensionRuleSet> {
        use crate::shared_allowance::covers;
        use focuser_common::host::canonical_host;
        let mut allowed = Vec::new();
        let mut exhausted = std::collections::BTreeSet::new();
        for (domain, spent) in &self.daily {
            let host = canonical_host(domain);
            if *spent {
                exhausted.insert(host);
            } else if self.exemptions_enabled {
                allowed.push(host);
            }
        }
        // A spent duplicate wins. Scheduled rules take precedence per URL
        // in the scoped projection, including keyword and page rules.
        allowed.retain(|host| !exhausted.contains(host));
        let spent: Vec<_> = exhausted
            .iter()
            .flat_map(|host| hosts_entries(host))
            .filter(|host| {
                !self.active_lists().any(|(list, permits)| {
                    permits.is_some() && covers(list, Some(host), None, None)
                })
            })
            .collect();
        Ok(self.compile(&allowed, &spent))
    }

    pub(crate) fn compile(
        &self,
        extra_allowed_domains: &[String],
        spent_domains: &[String],
    ) -> ExtensionRuleSet {
        let mut rules = ExtensionRuleSet::empty();
        rules.locked = self.locked;
        for (list, _) in self.active_lists() {
            // Compile website rules by type
            for rule in &list.websites {
                if !rule.enabled {
                    continue;
                }
                match &rule.match_type {
                    WebsiteMatchType::Domain(d) => {
                        rules.blocked_domains.extend(hosts_entries(d));
                        rules
                            .blocked_wildcards
                            .extend(name_patterns(d).into_iter().flatten());
                    }
                    WebsiteMatchType::Keyword(kw) => {
                        rules.blocked_keywords.push(kw.clone());
                    }
                    WebsiteMatchType::Wildcard(pat) => {
                        rules
                            .blocked_wildcards
                            .push(website_wildcard_for_matching(pat).into());
                    }
                    WebsiteMatchType::UrlPath(path) => {
                        rules.blocked_url_paths.push(path.clone());
                    }
                    WebsiteMatchType::EntireInternet => {
                        rules.block_entire_internet = true;
                    }
                }
            }

            // Compile exceptions
            for exc in &list.exceptions {
                if !exc.enabled {
                    continue;
                }
                match &exc.exception_type {
                    ExceptionType::Domain(d) | ExceptionType::UrlPath(d) => {
                        match exc.exception_type.page() {
                            Some((host, page)) => {
                                rules.allowed_url_paths.push(format!("{host}{page}"));
                            }
                            // Both forms, for the same reason as blocked domains —
                            // an exception must release whichever one is listed.
                            None => {
                                rules.allowed_domains.extend(hosts_entries(d));
                                rules
                                    .allowed_wildcards
                                    .extend(name_patterns(d).into_iter().flatten());
                            }
                        }
                    }
                    ExceptionType::Wildcard(pat) => {
                        rules.allowed_wildcards.push(pat.clone());
                    }
                    ExceptionType::LocalFiles => {
                        // Extension handles this natively via URL scheme check
                    }
                }
            }
        }

        let has_list_exceptions = !rules.allowed_domains.is_empty()
            || !rules.allowed_wildcards.is_empty()
            || !rules.allowed_url_paths.is_empty();

        // The flat projection remains usable by older clients. Do not let
        // its domain-wide allowance open a scheduled domain rule.
        for domain in extra_allowed_domains {
            if !self.active_lists().any(|(list, _)| {
                (has_hours(list) || list.shared_allowance.is_some())
                    && crate::shared_allowance::covers(list, Some(domain), None, None)
            }) {
                rules.allowed_domains.extend(hosts_entries(domain));
            }
        }
        for d in spent_domains {
            rules.blocked_domains.extend(hosts_entries(d));
        }

        rules.blocked_domains.sort();
        rules.blocked_domains.dedup();
        rules.blocked_keywords.sort();
        rules.blocked_keywords.dedup();
        rules.blocked_wildcards.sort();
        rules.blocked_wildcards.dedup();
        rules.blocked_url_paths.sort();
        rules.blocked_url_paths.dedup();
        rules.allowed_domains.sort();
        rules.allowed_domains.dedup();
        rules.allowed_wildcards.sort();
        rules.allowed_wildcards.dedup();
        rules.allowed_url_paths.sort();
        rules.allowed_url_paths.dedup();

        let has_grants = !self.grants.is_empty()
            && self
                .active_lists()
                .any(|(list, _)| self.site_grants(list).is_some());
        let has_scoped_allowances = self.active.iter().any(|(_, permits)| permits.is_some())
            || (!extra_allowed_domains.is_empty()
                && self.active_lists().any(|(list, _)| has_hours(list)));
        let needs_exceptions = has_list_exceptions && self.active.len() > 1
            || (!spent_domains.is_empty()
                && (has_list_exceptions || !extra_allowed_domains.is_empty()));
        if has_grants || has_scoped_allowances || needs_exceptions {
            rules.scopes = self
                .website_scopes()
                .map(|(list, mut scope)| {
                    if let Some(grants) = self.site_grants(list) {
                        // A literal wildcard field entry matches exactly the canonical host.
                        scope.rules.allowed_wildcards.extend(grants.iter().cloned());
                    }
                    scope
                })
                .collect();
            // Scoped matching keeps each list's exceptions to that list, so the
            // allowances travel on their own instead of in the flat exceptions.
            rules.allowance_domains = extra_allowed_domains.to_vec();
            // With scopes present nothing outside them is read, so the spent
            // sites get one. Marked as hours so no allowance reaches through.
            if !spent_domains.is_empty() {
                let mut spent = ExtensionRuleSet::empty();
                spent.blocked_domains = spent_domains.to_vec();
                rules
                    .scopes
                    .push(focuser_common::extension::ExtensionListScope {
                        rules: spent,
                        shared_permits: None,
                        scheduled: true,
                    });
            }
        }

        // Stable content-based version hash. Only changes when rules actually
        // change — NOT on every call. This prevents the extension from treating
        // every poll response as a rules update and re-running enforcement.
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        rules.blocked_domains.hash(&mut hasher);
        rules.blocked_keywords.hash(&mut hasher);
        rules.blocked_wildcards.hash(&mut hasher);
        rules.blocked_url_paths.hash(&mut hasher);
        rules.block_entire_internet.hash(&mut hasher);
        rules.allowed_domains.hash(&mut hasher);
        rules.allowed_wildcards.hash(&mut hasher);
        rules.allowed_url_paths.hash(&mut hasher);
        rules.allowance_domains.hash(&mut hasher);
        serde_json::to_string(&rules.scopes)
            .unwrap_or_default()
            .hash(&mut hasher);
        rules.version = hasher.finish();

        rules
    }

    fn site_grants(&self, list: &BlockList) -> Option<&[String]> {
        if self.grants.is_empty()
            || !list
                .intentional_override
                .as_ref()
                .is_some_and(|config| config.enabled)
        {
            return None;
        }
        self.grants.get(&list.id.to_string()).map(Vec::as_slice)
    }

    pub(crate) fn website_scopes(
        &self,
    ) -> impl Iterator<Item = (&BlockList, focuser_common::extension::ExtensionListScope)> {
        self.active_lists().map(|(list, shared_permits)| {
            let scope = focuser_common::extension::ExtensionListScope {
                rules: website_rules(list),
                shared_permits,
                scheduled: has_hours(list),
            };
            (list, scope)
        })
    }
}

impl BlockEngine {
    /// Check if any active rules require the browser extension to be enforced.
    pub fn has_extension_only_rules(&self) -> bool {
        self.compile_extension_rules().requires_extension()
    }

    // ─── Protection ──────────────────────────────────────────

    pub fn has_uninstall_protection(&self) -> bool {
        self.cached_lists
            .iter()
            .any(|l| l.has_uninstall_protection())
    }

    /// Focuser may not be quit: a list's lock says so, or a focus session is
    /// locked.
    pub fn has_service_protection(&self) -> bool {
        self.locked_session.is_some()
            || self.cached_lists.iter().any(|l| l.has_service_protection())
    }

    pub fn has_any_active_protection(&self) -> bool {
        self.cached_lists.iter().any(|l| l.has_active_protection())
    }

    /// The list may not be loosened: its own lock, or a locked focus session
    /// running on it.
    pub fn is_block_list_protected(&self, id: EntityId) -> bool {
        self.locked_session.is_some_and(|(list, _)| list == id)
            || self
                .cached_lists
                .iter()
                .find(|l| l.id == id)
                .is_some_and(|l| l.is_modification_protected())
    }

    pub fn active_protection_info(&self) -> Vec<ProtectionInfo> {
        self.cached_lists
            .iter()
            .filter(|l| l.enabled)
            .filter_map(|l| {
                let p = l.effective_protection()?;
                Some(ProtectionInfo {
                    block_list_id: l.id,
                    block_list_name: l.name.clone(),
                    prevent_uninstall: p.prevent_uninstall,
                    prevent_service_stop: p.prevent_service_stop,
                    prevent_modification: p.prevent_modification,
                    remaining_seconds: p.remaining_seconds(),
                    expires_at: p.expires_at,
                })
            })
            .collect()
    }

    /// Record a blocked attempt in the database (daily aggregate + individual event).
    pub fn record_blocked(&self, domain_or_app: &str) -> Result<()> {
        self.db.record_blocked_attempt(domain_or_app)?;
        let _ = self.db.record_blocked_event(domain_or_app);
        Ok(())
    }

    /// Get a reference to the database.
    pub fn db(&self) -> &Database {
        &self.db
    }

    /// Get cached block lists.
    pub fn block_lists(&self) -> &[BlockList] {
        &self.cached_lists
    }
}

/// Before 0.8.1 an exception typed with a path was stored as a domain and
/// allowed the whole site (#21). Rewritten once, so the list shows what the
/// exception allows now.
fn upgrade_exceptions(db: &Database) -> Result<()> {
    // Almost all launches see already migrated lists. Keep the shared
    // snapshot and copy only a list that actually needs a rewrite.
    for list in db.block_lists_snapshot()?.iter() {
        let mut updated = std::borrow::Cow::Borrowed(list);
        for (index, exc) in list.exceptions.iter().enumerate() {
            if matches!(exc.exception_type, ExceptionType::Domain(_))
                && exc.exception_type.page().is_some()
                && let Some(page) = exc.exception_type.clone().normalized()
            {
                updated.to_mut().exceptions[index].exception_type = page;
            }
        }
        if let std::borrow::Cow::Owned(list) = updated {
            db.update_block_list(&list)?;
        }
    }
    Ok(())
}

/// A list with no time slots is always on, not scheduled.
fn website_rules(list: &BlockList) -> ExtensionRuleSet {
    let mut scoped = ExtensionRuleSet::empty();
    for r in list.websites.iter().filter(|r| r.enabled) {
        match &r.match_type {
            WebsiteMatchType::Domain(d) => {
                scoped.blocked_domains.push(d.clone());
                scoped
                    .blocked_wildcards
                    .extend(name_patterns(d).into_iter().flatten());
            }
            WebsiteMatchType::Keyword(k) => scoped.blocked_keywords.push(k.clone()),
            WebsiteMatchType::Wildcard(w) => scoped
                .blocked_wildcards
                .push(website_wildcard_for_matching(w).into()),
            WebsiteMatchType::UrlPath(p) => scoped.blocked_url_paths.push(p.clone()),
            WebsiteMatchType::EntireInternet => scoped.block_entire_internet = true,
        }
    }
    for e in list.exceptions.iter().filter(|e| e.enabled) {
        match &e.exception_type {
            ExceptionType::Domain(d) | ExceptionType::UrlPath(d) => match e.exception_type.page() {
                Some((host, page)) => {
                    scoped.allowed_url_paths.push(format!("{host}{page}"));
                }
                None => {
                    scoped.allowed_domains.push(d.clone());
                    scoped
                        .allowed_wildcards
                        .extend(name_patterns(d).into_iter().flatten());
                }
            },
            ExceptionType::Wildcard(w) => scoped.allowed_wildcards.push(w.clone()),
            ExceptionType::LocalFiles => {}
        }
    }
    scoped
}

fn has_hours(list: &BlockList) -> bool {
    list.schedule
        .as_ref()
        .is_some_and(|s| !s.time_slots.is_empty())
}

/// The locked focus session, if one is running and has rounds to go.
fn locked_session(db: &Database) -> Result<Option<(EntityId, u32)>> {
    Ok(db
        .get_active_pomodoro_session()?
        .map(|s| (s.block_list_id, s.locked_rounds_left()))
        .filter(|(_, left)| *left > 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use focuser_common::types::{AppRule, BlockList, WebsiteRule};

    #[test]
    fn refresh_reuses_lists_until_local_or_external_configuration_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lists.db");
        let mut engine = BlockEngine::new(Database::open(&path).unwrap()).unwrap();
        let cli = Database::open(&path).unwrap();

        let mut list = BlockList::new("Games");
        list.applications.push(AppRule::executable("game.exe"));
        cli.create_block_list(&list).unwrap();
        engine.refresh().unwrap();
        assert_eq!(engine.check_app("game.exe", None, None), Some("Games"));

        let snapshot = Arc::clone(&engine.cached_lists);
        engine.record_blocked("game.exe").unwrap();
        engine.refresh().unwrap();
        assert!(Arc::ptr_eq(&snapshot, &engine.cached_lists));

        list.enabled = false;
        // Some writes leave the timestamp untouched. Invalidation follows commits.
        engine.db().update_block_list(&list).unwrap();
        engine.refresh().unwrap();
        assert_eq!(engine.check_app("game.exe", None, None), None);
        assert!(!Arc::ptr_eq(&snapshot, &engine.cached_lists));

        list.enabled = true;
        cli.update_block_list(&list).unwrap();
        engine.refresh().unwrap();
        assert_eq!(engine.check_app("game.exe", None, None), Some("Games"));

        engine.db().delete_block_list(list.id).unwrap();
        engine.refresh().unwrap();
        assert!(engine.block_lists().is_empty());

        engine
            .db()
            .restore_configuration(&[list], None, None, &[], |_, _| Ok(()))
            .unwrap();
        engine.refresh().unwrap();
        assert_eq!(engine.check_app("game.exe", None, None), Some("Games"));

        engine.db().delete_all_data().unwrap();
        engine.refresh().unwrap();
        assert!(engine.block_lists().is_empty());
    }

    #[test]
    fn browser_inputs_follow_external_commits_and_local_day_in_both_directions() {
        use chrono::TimeZone;
        use focuser_common::allowance::{Allowance, AllowanceMatch};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rules.db");
        let mut engine = BlockEngine::new(Database::open(&path).unwrap()).unwrap();
        let cli = Database::open(&path).unwrap();
        let day = Local.with_ymd_and_hms(2026, 9, 28, 12, 0, 0).unwrap();
        let tomorrow = day + chrono::Days::new(1);
        let mut poll = |now, connected| {
            engine.refresh().unwrap();
            engine.browser_rule_inputs_at(now, connected).unwrap()
        };
        let empty = poll(day, true);
        let mut list = BlockList::new("External");
        list.websites.push(WebsiteRule::domain("original.test"));
        cli.create_block_list(&list).unwrap();
        let created = poll(day, true);
        assert!(created != empty);
        list.websites[0] = WebsiteRule::domain("edited.test");
        cli.update_block_list(&list).unwrap();
        let edited = poll(day, true);
        assert!(edited != created);
        assert_eq!(
            edited.browser_rules().unwrap().blocked_domains,
            ["edited.test", "www.edited.test"]
        );
        list.enabled = false;
        cli.update_block_list(&list).unwrap();
        let disabled = poll(day, true);
        assert!(disabled != edited && disabled.browser_rules().unwrap().blocked_domains.is_empty());
        cli.delete_block_list(list.id).unwrap();
        assert!(poll(day, true) != disabled);

        let budget = Allowance::new(AllowanceMatch::Domain("metered.test".into()), 60, true);
        cli.create_allowance(&budget).unwrap();
        let available = poll(day, true);
        assert!(
            !available
                .browser_rules()
                .unwrap()
                .allowed_domains
                .is_empty()
        );
        assert!(
            poll(day, false)
                .browser_rules()
                .unwrap()
                .allowed_domains
                .is_empty()
        );
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute("INSERT INTO allowance_usage (allowance_id, usage_date, used_secs) VALUES (?1, ?2, 60)",
            [budget.id.to_string(), day.date_naive().to_string()]).unwrap();
        let spent = poll(day, true);
        assert!(spent != available);
        let rules = spent.browser_rules().unwrap();
        assert!(rules.allowed_domains.is_empty());
        assert_eq!(rules.blocked_domains, ["metered.test", "www.metered.test"]);
        let reset = poll(tomorrow, true);
        assert!(reset != spent && poll(day, true) == spent);
        assert_eq!(
            reset.browser_rules().unwrap().allowed_domains,
            ["metered.test", "www.metered.test"]
        );
        other.execute("DELETE FROM allowance_usage", []).unwrap();
        assert!(
            !poll(day, true)
                .browser_rules()
                .unwrap()
                .allowed_domains
                .is_empty()
        );
    }

    fn setup_engine() -> BlockEngine {
        let db = Database::open_in_memory().unwrap();

        let mut social = BlockList::new("Social Media");
        social.websites.push(WebsiteRule::domain("reddit.com"));
        social.websites.push(WebsiteRule::domain("twitter.com"));
        social.websites.push(WebsiteRule::domain("facebook.com"));
        db.create_block_list(&social).unwrap();

        let mut games = BlockList::new("Games");
        games.applications.push(AppRule::executable("steam.exe"));
        games
            .websites
            .push(WebsiteRule::domain("store.steampowered.com"));
        db.create_block_list(&games).unwrap();

        BlockEngine::new(db).unwrap()
    }

    #[test]
    fn a_site_typed_as_a_bare_name_is_blocked_and_reaches_the_extension() {
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Anime");
        list.websites.push(WebsiteRule::domain("crunchyroll"));
        db.create_block_list(&list).unwrap();
        let engine = BlockEngine::new(db).unwrap();

        assert_eq!(engine.check_domain("www.crunchyroll.com"), Some("Anime"));

        // Sent as host patterns, which every published extension matches. A
        // hosts file cannot express them, so the UI has to say so.
        let rules = engine.compile_extension_rules();
        assert_eq!(
            rules.blocked_wildcards,
            ["*.crunchyroll.*", "crunchyroll.*"]
        );
        assert!(engine.has_extension_only_rules());
    }

    /// The extension keeps the browser's extensions page shut while this is on.
    #[test]
    fn the_extension_hears_while_a_list_is_locked() {
        let mut engine = setup_engine();
        assert!(!engine.compile_extension_rules().locked);

        let now = chrono::Utc::now();
        let mut list = engine.block_lists()[0].clone();
        list.protection = Some(focuser_common::types::Protection {
            prevent_uninstall: false,
            prevent_service_stop: false,
            prevent_modification: true,
            started_at: now,
            expires_at: Some(now + chrono::Duration::hours(1)),
        });
        engine.db().update_block_list(&list).unwrap();
        engine.refresh().unwrap();
        assert!(engine.compile_extension_rules().locked);
    }

    #[test]
    fn test_check_domain() {
        let engine = setup_engine();
        assert_eq!(engine.check_domain("reddit.com"), Some("Social Media"));
        assert_eq!(engine.check_domain("www.reddit.com"), Some("Social Media"));
        assert_eq!(engine.check_domain("example.com"), None);
    }

    #[test]
    fn test_check_app() {
        let engine = setup_engine();
        assert_eq!(engine.check_app("steam.exe", None, None), Some("Games"));
        assert_eq!(engine.check_app("chrome.exe", None, None), None);
    }

    #[test]
    fn test_collect_blocked_domains() {
        let engine = setup_engine();
        let domains = engine.collect_blocked_domains();
        assert!(domains.contains(&"reddit.com".to_string()));
        assert!(domains.contains(&"www.reddit.com".to_string()));
        assert!(domains.contains(&"twitter.com".to_string()));
        assert!(domains.contains(&"store.steampowered.com".to_string()));
    }

    #[test]
    fn test_extension_rules_domain_only() {
        let engine = setup_engine();
        let rules = engine.compile_extension_rules();

        // Domain-only rules don't require the extension
        assert!(!rules.requires_extension());
        assert!(rules.blocked_domains.contains(&"reddit.com".to_string()));
        assert!(rules.blocked_keywords.is_empty());
        assert!(rules.blocked_wildcards.is_empty());
        assert!(!rules.block_entire_internet);
    }

    #[test]
    fn legacy_wildcards_keep_their_paths_in_both_extension_rule_formats() {
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Legacy");
        let original = "https://*.example.test/blocked";
        let rule = WebsiteRule::wildcard(original);
        assert!(rule.matches_url("http://www.example.test/blocked"));
        assert!(!rule.matches_url("http://www.example.test/other"));
        assert!(!rule.matches_domain("www.example.test"));
        assert!(
            WebsiteRule::wildcard("https://example.test/media/*")
                .matches_url("http://example.test/media/nested/watch")
        );
        list.websites.push(rule);
        db.create_block_list(&list).unwrap();

        let engine = BlockEngine::new(db).unwrap();
        let rules = engine.compile_extension_rules();
        assert_eq!(rules.blocked_wildcards, ["*.example.test/blocked"]);
        assert_eq!(
            engine
                .rule_inputs_at(chrono::Local::now())
                .website_scopes()
                .next()
                .unwrap()
                .1
                .rules
                .blocked_wildcards,
            ["*.example.test/blocked"]
        );
        assert!(matches!(
            &engine.db().get_block_list(list.id).unwrap().websites[0].match_type,
            WebsiteMatchType::Wildcard(pattern) if pattern == original
        ));
    }

    #[test]
    fn test_extension_rules_with_keywords() {
        let db = Database::open_in_memory().unwrap();

        let mut list = BlockList::new("Mixed");
        list.websites.push(WebsiteRule::domain("reddit.com"));
        list.websites.push(WebsiteRule::keyword("gambling"));
        list.websites.push(WebsiteRule::wildcard("*.tiktok.*"));
        list.websites
            .push(WebsiteRule::url_path("youtube.com/shorts"));
        db.create_block_list(&list).unwrap();

        let engine = BlockEngine::new(db).unwrap();
        let rules = engine.compile_extension_rules();

        assert!(rules.requires_extension());
        assert!(rules.blocked_domains.contains(&"reddit.com".to_string()));
        assert!(rules.blocked_keywords.contains(&"gambling".to_string()));
        assert!(rules.blocked_wildcards.contains(&"*.tiktok.*".to_string()));
        assert!(
            rules
                .blocked_url_paths
                .contains(&"youtube.com/shorts".to_string())
        );
    }

    #[test]
    fn test_extension_rules_entire_internet_with_exceptions() {
        let db = Database::open_in_memory().unwrap();

        let mut list = BlockList::new("Nuclear");
        list.websites.push(WebsiteRule::entire_internet());
        list.exceptions
            .push(focuser_common::types::ExceptionRule::domain("github.com"));
        db.create_block_list(&list).unwrap();

        let engine = BlockEngine::new(db).unwrap();
        let rules = engine.compile_extension_rules();

        assert!(rules.requires_extension());
        assert!(rules.block_entire_internet);
        assert!(rules.allowed_domains.contains(&"github.com".to_string()));
    }

    #[test]
    fn test_has_extension_only_rules() {
        // Domain-only engine
        let engine = setup_engine();
        assert!(!engine.has_extension_only_rules());

        // Engine with keyword rule
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Keywords");
        list.websites.push(WebsiteRule::keyword("game"));
        db.create_block_list(&list).unwrap();
        let engine = BlockEngine::new(db).unwrap();
        assert!(engine.has_extension_only_rules());
    }

    fn engine_blocking(domain: &str) -> BlockEngine {
        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("Videos");
        list.websites.push(WebsiteRule::domain(domain));
        db.create_block_list(&list).unwrap();
        BlockEngine::new(db).unwrap()
    }

    #[test]
    fn hosts_and_extension_rules_list_both_www_forms_whichever_was_typed() {
        for typed in ["youtube.com", "www.youtube.com"] {
            let engine = engine_blocking(typed);

            let hosts = engine.collect_blocked_domains();
            assert!(
                hosts.contains(&"youtube.com".to_string()),
                "typed {typed:?}"
            );
            assert!(
                hosts.contains(&"www.youtube.com".to_string()),
                "typed {typed:?}"
            );

            let rules = engine.compile_extension_rules();
            assert!(rules.blocked_domains.contains(&"youtube.com".to_string()));
            assert!(
                rules
                    .blocked_domains
                    .contains(&"www.youtube.com".to_string())
            );
        }
    }

    #[test]
    fn a_page_exception_is_sent_as_a_page_not_as_its_domain() {
        // #21: the path was dropped and the whole of youtube.com was allowed.
        let mut engine = engine_blocking("youtube.com");
        let mut list = engine.block_lists()[0].clone();
        for typed in ["https://www.youtube.com/@YouTube", "docs.youtube.com"] {
            list.exceptions
                .push(focuser_common::types::ExceptionRule::domain(typed));
        }
        engine.db().update_block_list(&list).unwrap();
        engine.refresh().unwrap();

        let rules = engine.compile_extension_rules();
        assert_eq!(rules.allowed_url_paths, ["youtube.com/@YouTube"]);
        assert_eq!(
            rules.allowed_domains,
            ["docs.youtube.com", "www.docs.youtube.com"]
        );
        assert!(engine.check_domain("youtube.com").is_some());
    }

    #[test]
    fn an_exception_saved_with_a_path_becomes_a_page_on_load() {
        use focuser_common::types::ExceptionRule;

        let db = Database::open_in_memory().unwrap();
        let mut list = BlockList::new("From 0.8.0");
        for typed in ["https://docs.google.com/document/u/0/", "example.com"] {
            list.exceptions.push(ExceptionRule::domain(typed));
        }
        db.create_block_list(&list).unwrap();

        let engine = BlockEngine::new(db).unwrap();
        let stored = &engine.db().list_block_lists().unwrap()[0].exceptions;
        assert!(matches!(
            &stored[0].exception_type,
            ExceptionType::UrlPath(page) if page == "docs.google.com/document/u/0"
        ));
        assert!(matches!(
            &stored[1].exception_type,
            ExceptionType::Domain(host) if host == "example.com"
        ));
    }

    #[test]
    fn an_exception_releases_both_www_forms() {
        let mut engine = engine_blocking("youtube.com");
        {
            let mut list = engine.block_lists()[0].clone();
            list.exceptions.push(focuser_common::types::ExceptionRule {
                id: focuser_common::types::new_id(),
                exception_type: focuser_common::types::ExceptionType::Domain(
                    "www.youtube.com".into(),
                ),
                enabled: true,
            });
            engine.db().update_block_list(&list).unwrap();
        }
        engine.refresh().unwrap();

        let rules = engine.compile_extension_rules();
        assert!(rules.allowed_domains.contains(&"youtube.com".to_string()));
        assert!(
            rules
                .allowed_domains
                .contains(&"www.youtube.com".to_string())
        );

        // And the engine itself stops blocking either form.
        assert!(engine.check_domain("youtube.com").is_none());
        assert!(engine.check_domain("www.youtube.com").is_none());
    }
}
