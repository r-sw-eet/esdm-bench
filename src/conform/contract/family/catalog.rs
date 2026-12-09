//! The black-box tests of the family test catalog (`esdm-extensions/blueprint/tests.json`): one check per id,
//! each run by its id. Checks that can share a running stack do; see `Lab`.

use super::*;
use std::future::Future;
use std::pin::Pin;

mod boundary;
mod config;
mod console;
mod external;
mod golden;
mod lab;
mod operations;
mod process;
mod query;
mod raw;
mod repair;
mod runtime;
mod shape;

pub use lab::Lab;

type Running<'b> = Pin<Box<dyn Future<Output = Result<Outcome>> + 'b>>;

pub struct Check {
    pub id: &'static str,
    /// The apps the check runs on; with several, each app covers its part.
    pub apps: &'static [&'static str],
    pub run: for<'a, 'b> fn(&'b Lab<'a>) -> Running<'b>,
}

/// What the catalog says about one id.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Entry {
    pub id: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub proposal: String,
    pub tier: String,
    pub stores: Vec<String>,
    pub then: String,
    pub level: String,
    /// The black-box form of an entry of another level.
    pub blackbox: Option<String>,
}

impl Entry {
    pub fn is_blackbox(&self) -> bool {
        self.level == "blackbox" || self.blackbox.is_some()
    }
}

/// The older contract checks that are the test of an id: (check name, id).
pub const NAMED: &[(&str, &str)] = &[
    ("exactly-once", "R5-1.kills-under-load-lose-and-repeat-nothing"),
    ("pm-concurrent-steps", "R6-1.stale-step-keeps-queued-command"),
    ("pm-timer-without-position", "R6-2f.timer-fires-on-record-without-position"),
    ("pm-send-halts-instance-only", "R6-6.send-throw-counts-on-instance"),
    ("feed-transport-cut", "R6-7.feed-transport-failure-is-transient"),
];

macro_rules! check {
    ($id:literal, [$($app:literal),+], $f:path) => {
        Check { id: $id, apps: &[$($app),+], run: |l| Box::pin($f(l)) }
    };
}

/// In running order: files first, then checks on empty stores, shared stacks, and what breaks the stack last.
pub const CHECKS: &[Check] = &[
    check!("P1001-2.store-image-is-pinned", ["todo"], shape::store_image_is_pinned),
    check!("P1001-2.compose-runs-two-roles-of-one-image", ["external-systems"], shape::two_roles_of_one_image),
    check!("P1001-2.postgres-stack-has-no-other-store", ["todo"], shape::no_other_store),
    check!("S4.containers-have-the-family-limits-and-healthchecks", ["todo"], shape::limits_and_healthchecks),
    check!("P0010.secrets-are-environment-references", ["external-systems"], shape::secrets_are_references),
    check!("P1003-4.event-rows-have-the-stated-fields", ["todo"], console::event_rows),
    check!("P1003.dev-events-carry-a-playhead-or-null", ["todo"], console::playhead),
    check!("R7-18.dev-events-answers-the-newest-fifty", ["todo"], console::newest_fifty),
    check!("P0008-3.query-without-annotations-pages-by-50", ["todo"], query::pages_by_50),
    check!("P0008-5.page-beyond-64-bits-is-empty", ["directory"], query::page_beyond_64_bits),
    check!("P1001-4.subscriptions-have-the-family-ids", ["library"], shape::subscription_ids),
    check!("S4.read-store-database-is-app", ["todo"], shape::database_is_app),
    check!("P1001-2.wrong-role-exits-64", ["todo"], shape::wrong_role),
    check!("P0001.command-outside-its-states-is-refused", ["orders"], console::outside_its_states),
    check!("P1003.catalog-describes-the-app", ["todo", "external-systems"], console::catalog),
    check!("P1003.guard-hints-are-in-the-catalog", ["library"], console::guard_hints),
    check!("P1003-2.catalog-has-the-state-machine", ["library"], console::state_machine),
    check!("P1003-3.app-without-a-diagram-answers-empty", ["library"], console::no_diagram),
    check!("P1003-3.app-serves-its-diagram", ["orders"], console::diagram),
    check!("P1003-5.every-route-answers-another-origin", ["todo"], console::other_origin),
    check!("P0008-5.one-row-query-answers-the-envelope", ["todo"], query::one_row),
    check!("R10-16.unknown-path-has-the-envelope", ["courses"], console::unknown_path),
    check!("R10-23.parameter-name-is-plain-text", ["directory"], query::plain_parameter_names),
    check!("P0008-5.catalog-has-the-parameter-details", ["directory"], query::parameter_details),
    check!("S3-rows.answers-hold-declared-columns-only", ["search"], query::declared_columns_only),
    check!("P1001-4.events-have-the-family-wire-format", ["todo"], shape::wire_format),
    check!("P1001-2.array-field-is-a-native-list", ["directory"], shape::native_list),
    check!("P1001-2.update-takes-the-field-from-the-event", ["directory"], shape::update_takes_the_field),
    check!("P1002-8.mutate-on-an-unknown-id-is-refused", ["todo", "users"], runtime::unknown_id),
    check!("R7-4.nul-in-a-text-is-invalid-input", ["directory"], runtime::nul_in_a_text),
    check!("R7-4.whole-number-has-no-fraction", ["library"], runtime::whole_number),
    check!("S3-boundary.one-holder-per-key", ["users"], boundary::one_holder),
    check!("S3-boundary.racing-writers-one-wins", ["users"], boundary::one_wins),
    check!("P0007-4.writers-on-different-keys-all-win", ["users"], boundary::different_keys),
    check!("P0007-4.each-of-eight-keys-has-one-winner", ["users"], boundary::eight_keys),
    check!("P0007-4.one-of-eight-removals-wins", ["users"], boundary::removals),
    check!("P0007-4.freed-address-is-taken-at-most-once", ["users"], boundary::freed_address),
    check!("P0007-4.two-of-eight-renewals-win", ["library"], boundary::renewals),
    check!("R10-15.every-character-of-a-key-is-data", ["users"], boundary::every_character),
    check!("R10-11.twenty-bookings-on-twenty-seats", ["courses"], boundary::twenty_bookings),
    check!("P0007-4.races-hold-over-a-hundred-rounds", ["users", "library"], boundary::hundred_rounds),
    check!("P0005.mapping-reaches-the-command", ["library"], runtime::mapping),
    check!("P1002-6.domain-refusal-is-final", ["library"], runtime::refusal_is_final),
    check!("S3-reaction.causation-cannot-come-from-http", ["library"], runtime::causation_from_http),
    check!("P1002-5.racing-check-outs-one-wins", ["library"], runtime::racing_check_outs),
    check!("S7.stored-instance-has-exactly-the-fields", ["library"], process::stored_fields),
    check!("S7.tick-has-its-indexes", ["library"], process::tick_indexes),
    check!("P0006-7.timer-fires-once-and-the-instance-retires", ["trials"], process::fires_once),
    check!("S4.timer-fires-when-it-is-due", ["trials"], process::fires_when_due),
    check!("P0006.absent-field-takes-its-schema-default", ["trials"], process::schema_default),
    check!("P0010.outbound-call-is-sent-as-wired", ["external-systems"], external::sent_as_wired),
    check!("P0010.first-inbound-answer-stays", ["external-systems"], external::first_answer_stays),
    check!("P0010.inbound-body-maps-to-the-command", ["external-systems"], external::body_maps),
    check!("S2-errors.webhook-refusals-have-their-codes", ["external-systems"], external::webhook_refusals),
    check!("R10-8.webhook-repeat-is-known-to-the-event-store", ["external-systems", "library"], external::webhook_repeat),
    check!("R7-11.inbound-body-that-is-not-json", ["external-systems"], external::not_json),
    check!("P1002-4.second-create-is-not-pristine", ["external-systems"], runtime::not_pristine),
    check!("P1002-16.idempotency-key-is-handler-event-index", ["external-systems"], external::idempotency_key),
    check!("P1002-16.killed-call-repeats-its-key", ["external-systems"], external::killed_call),
    check!("P1002-16.unanswered-call-is-retried-uncounted", ["external-systems"], external::unanswered),
    check!("P1002-16.answered-error-halts-at-three", ["external-systems"], external::answered_error),
    check!("R10-5.redirect-is-not-followed", ["external-systems"], external::redirect),
    check!("R11-7.overloaded-receiver-is-transient", ["external-systems"], external::overloaded),
    check!("R11-12.stopped-worker-sends-nothing-twice", ["external-systems"], external::stopped_worker),
    check!("R11-20.body-above-the-limit-is-413", ["external-systems"], operations::body_limit),
    check!("R11-36.body-that-is-no-utf-8-is-400", ["external-systems"], operations::no_utf8),
    check!("R11-36.marked-or-encoded-body-is-400", ["external-systems"], operations::marked_or_encoded),
    check!("R11-20.event-above-the-limit-of-the-store-is-413", ["external-systems"], operations::large_event),
    check!("R11-37.correlation-header-counts-when-it-is-plain", ["external-systems"], operations::correlation_header),
    check!("R11-22.stop-ends-at-its-deadline", ["external-systems"], operations::stop_deadline),
    check!("R11-8.other-isolation-default-of-the-database", ["external-systems"], operations::isolation_default),
    check!("R11-23.compose-needs-its-secret", ["library"], operations::needs_its_secret),
    check!("R11-25.page-of-large-rows-answers", ["search"], operations::large_rows),
    check!("R11-28.silent-worker-is-degraded", ["search"], operations::silent_worker),
    check!("R11-27.third-failure-at-boot-ends-the-process", ["search"], operations::third_boot_failure),
    check!("R11-31.lost-read-store-answers-503-in-5-s", ["search"], operations::lost_read_store),
    check!("R11-33.answers-name-no-host", ["search"], operations::no_host),
    check!("R11-34.longer-id-of-before-still-works", ["library"], operations::longer_id),
    check!("P1002-13.ops-prints-json-and-exit-codes", ["library"], repair::json_and_exit_codes),
    check!("P1002-13.skip-instance-drops-only-the-named-one", ["library"], repair::skip_instance),
    check!("P1002-13.retry-instance-applies-its-inbox", ["library"], repair::retry_instance),
    check!("P1002-12.halted-instance-parks-in-order", ["library"], repair::parks_in_order),
    check!("S7.older-record-reads-as-fresh", ["library"], process::older_record),
    check!("S7.older-record-without-next-due-fires", ["library"], process::older_record_fires),
    check!("S3-process.restart-fires-timers-and-sends-what-is-owed", ["library"], process::restart_sends_owed),
    check!("R3-12.step-count-belongs-to-one-step", ["library"], process::count_of_one_step),
    check!("R3-12.third-failure-of-one-step-halts", ["library"], process::third_failure_of_a_step),
    check!("R7-14.changed-event-is-found-on-a-running-stack", ["library"], repair::changed_event),
    check!("P1002-3.health-bodies-have-the-exact-shape", ["library"], runtime::health_bodies),
    check!("P1002-3.health-lists-100-halted-instances", ["library"], runtime::hundred_halted),
    check!("S3-app.health-answers-while-stores-hang", ["library"], runtime::stores_hang),
    check!("R11-4.event-store-of-another-moment-ends-the-boot", ["library"], operations::other_event_store),
    check!("R11-14.two-workers-take-effect-once", ["library"], operations::two_workers),
    check!("P1002-6.outbox-waits-for-the-store", ["trials"], process::outbox_waits),
    check!("P0006-4.first-deployment-ignores-history", ["trials"], process::ignores_history),
    check!("R7-10.first-accepted-command-has-its-reactions", ["trials"], process::first_accepted),
    check!("R11-1.restored-event-store-fires-no-timer", ["trials"], operations::restored_event_store),
    check!("P1002-11.postgres-schema-is-made-twice", ["todo"], config::schema_made_twice),
    check!("R10-22.added-column-disturbs-no-running-app", ["todo"], runtime::added_column),
    check!("R11-5.silent-connections-are-replaced", ["todo"], operations::silent_connections),
    check!("R11-5.blocked-table-stays-within-the-bound", ["todo"], operations::blocked_table),
    check!("P1002-7.restart-resumes-from-the-cursor", ["todo"], runtime::resumes_from_the_cursor),
    check!("P1002-13.repaired-burst-applies-each-once", ["todo"], repair::repaired_burst),
    check!("P1002-13.repair-resumes-without-a-new-event", ["todo"], repair::resumes_quietly),
    check!("P1002-12.count-survives-a-restart", ["todo"], repair::count_survives),
    check!("P1002-10.feed-outage-shows-retrying", ["todo"], runtime::feed_outage_shows),
    check!("S2-errors.store-outage-answers-503", ["todo"], runtime::outage_503),
    check!("P1002-3.retrying-over-5-minutes-is-degraded", ["todo"], runtime::degraded),
    check!("P1002-13.ops-without-a-store-exits-3", ["todo"], repair::without_a_store),
    check!("P1002-2.third-failure-halts", ["todo"], repair::third_failure),
    check!("P1002-2.halt-stops-one-subscription", ["todo"], repair::stops_one),
    check!("P1002-12.halt-survives-a-restart", ["todo"], repair::halt_survives),
    check!("P1002-15.undecodable-event-halts-and-skip-passes-it", ["todo"], repair::undecodable),
    check!("P1002-11.wrong-settings-exit-78", ["todo"], config::wrong_settings),
    check!("S3-app.health-shows-a-refused-credential", ["todo"], config::refused_credential),
    check!("P1002-11.configuration-error-after-boot-halts", ["todo"], config::error_after_boot),
    check!("P1002-10.quiet-feed-shows-running-again", ["todo"], runtime::quiet_feed),
    check!("P1002-11.other-boot-failures-are-retried", ["todo"], config::boot_is_retried),
    check!("P1001-4.postgres-names-are-the-family-names", ["todo"], shape::postgres_names),
    check!("P1002-11.clashing-schema-object-exits-78", ["todo"], config::clashing_object),
    check!("R3-4.index-conflict-at-boot-exits-78", ["directory"], config::index_conflict),
    check!("P1001-2.api-creates-the-indexes-before-it-serves", ["directory"], config::indexes_before_serving),
    check!("R5-1.kills-under-load-lose-and-repeat-nothing", ["library"], named),
    check!("R6-1.stale-step-keeps-queued-command", ["library"], named),
    check!("R6-2f.timer-fires-on-record-without-position", ["library"], named),
    check!("R6-6.send-throw-counts-on-instance", ["library"], named),
    check!("R6-7.feed-transport-failure-is-transient", ["todo"], named),
    check!("P1001-5.golden-answers-match", ["todo", "orders", "manufacturing", "directory", "search", "users", "trials", "external-systems", "library", "feel", "courses"], golden::answers_match),
];

/// The older checks run through `contract::run`; this only keeps them in the list of ids.
async fn named(_: &Lab<'_>) -> Result<Outcome> {
    Ok(skip("runs under its own name"))
}

pub fn entries(workspace: &std::path::Path) -> Result<BTreeMap<String, Entry>> {
    #[derive(serde::Deserialize)]
    struct File {
        tests: Vec<Entry>,
    }
    let path = workspace.join("esdm-extensions/blueprint/tests.json");
    let file: File = serde_json::from_slice(&std::fs::read(&path).with_context(|| path.display().to_string())?)?;
    Ok(file.tests.into_iter().map(|e| (e.id.clone(), e)).collect())
}

/// Runs one check on the shared bench.
pub async fn run(c: &Check, e: &Entry, lab: &Lab<'_>) -> Outcome {
    let kind = if lab.is_pg() { "postgresql" } else { "eventsourcingdb" };
    if !e.stores.iter().any(|s| s == kind) {
        return Outcome { outside: true, ..skip(&format!("holds for {} only, this target runs on {kind}", e.stores.join(", "))) };
    }
    if let Some((name, _)) = NAMED.iter().find(|n| n.1 == c.id) {
        lab.spoiled();
        return Box::pin(super::super::run(name, &lab.cx)).await;
    }
    let out = (c.run)(lab).await.unwrap_or_else(|e| {
        lab.spoiled();
        verdict(vec![format!("harness: {e:#}")], vec![])
    });
    lab.settle().await;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_blackbox_id_of_the_catalog_has_one_check() {
        let Some(ws) = std::env::current_dir().ok().and_then(|d| d.parent().map(|p| p.to_path_buf())) else { return };
        let Ok(text) = std::fs::read(ws.join("esdm-extensions/blueprint/tests.json")) else { return };
        let v: Value = serde_json::from_slice(&text).unwrap();
        let want: BTreeSet<&str> = v["tests"].as_array().unwrap().iter().filter(|t| t["level"] == "blackbox" || t.get("blackbox").is_some()).filter_map(|t| t["id"].as_str()).collect();
        let have: BTreeSet<&str> = CHECKS.iter().map(|c| c.id).collect();
        let (missing, unknown): (Vec<_>, Vec<_>) = (want.difference(&have).collect(), have.difference(&want).collect());
        assert!(missing.is_empty() && unknown.is_empty(), "without a check: {missing:?}; a check, but not marked black-box in the catalog: {unknown:?}");
        assert_eq!(have.len(), CHECKS.len());
    }
}
