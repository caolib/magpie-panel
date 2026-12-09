use super::*;
use crate::config::{Account, Config, Stored};

fn account(id: &str, endpoint: &str) -> Account {
    Account {
        id: id.into(),
        name: id.into(),
        endpoint: endpoint.into(),
    }
}

#[test]
fn one_target_per_connection_with_its_stored_key() {
    let config = Config {
        accounts: vec![
            account("a1", "http://127.0.0.1:3425"),
            account("a2", "https://magpie.example"),
        ],
        ..Config::default()
    };
    let mut stored = Stored::default();
    stored.set_key("a2", "k2");

    let targets = targets_from(&config, &stored);
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].key, None);
    assert_eq!(targets[1].key.as_deref(), Some("k2"));
    assert_eq!(targets[1].endpoint, "https://magpie.example");
}

#[test]
fn the_fetch_window_leaves_room_to_filter_locally() {
    assert_eq!(fetch_limit(1), 100);
    assert_eq!(fetch_limit(12), 100);
    assert_eq!(fetch_limit(100), 500);
    assert_eq!(fetch_limit(5000), 500);
}

fn provider_row(provider: &str, user: &str) -> Row {
    Row::from_record(
        &serde_json::from_value(serde_json::json!({
            "provider": provider, "providerAccount": user
        }))
        .unwrap(),
    )
}

#[test]
fn account_inventory_controls_labels_even_when_only_one_account_has_recent_rows() {
    let inventory = ProviderAccounts {
        accounts: HashMap::from([
            (
                "multi".into(),
                HashSet::from(["first".into(), "unused".into()]),
            ),
            ("single".into(), HashSet::from(["current".into()])),
        ]),
        ..Default::default()
    };
    let mut rows = vec![
        provider_row("multi", "first"),
        provider_row("single", "current"),
        provider_row("single", "deleted"),
    ];
    inventory.annotate(&mut rows);
    assert_eq!(rows[0].provider_label().as_deref(), Some("multi-first"));
    assert_eq!(rows[1].provider_label().as_deref(), Some("single"));
    assert_eq!(rows[2].provider_label().as_deref(), Some("single"));
    assert!(Arc::ptr_eq(
        &rows[0].multi_account_providers,
        &rows[1].multi_account_providers
    ));
    rows.truncate(1); // Display filtering cannot hide the inventory's second account.
    assert_eq!(rows[0].provider_label().as_deref(), Some("multi-first"));
}

#[test]
fn missing_inventory_uses_recorded_accounts_without_mixing_connections() {
    let inventory = ProviderAccounts::default();
    let mut rows = vec![
        provider_row("p", "a"),
        provider_row("p", "a"),
        provider_row("p", "b"),
    ];
    inventory.annotate(&mut rows);
    assert_eq!(rows[0].provider_label().as_deref(), Some("p-a"));
    let mut other_connection = vec![provider_row("p", "c")];
    inventory.annotate(&mut other_connection);
    assert_eq!(other_connection[0].provider_label().as_deref(), Some("p"));
    assert_eq!(rows[0].provider_label().as_deref(), Some("p-a"));
}

#[test]
fn inventory_refresh_is_throttled_and_a_failed_read_keeps_known_accounts() {
    let now = Instant::now();
    let mut inventory = ProviderAccounts::default();
    inventory.refresh(now, || {
        Ok(HashMap::from([(
            "p".into(),
            HashSet::from(["a".into(), "b".into()]),
        )]))
    });
    inventory.refresh(now + Duration::from_secs(1), || {
        panic!("must reuse cached inventory")
    });
    inventory.refresh(now + ACCOUNT_INVENTORY_INTERVAL, || {
        Err(crate::client::ApiError::Unauthorized)
    });
    assert_eq!(inventory.accounts["p"].len(), 2);
    inventory.refresh(
        now + ACCOUNT_INVENTORY_INTERVAL + Duration::from_secs(1),
        || panic!("failed reads are throttled too"),
    );
    inventory.refresh(now + ACCOUNT_INVENTORY_INTERVAL * 2, || {
        Ok(HashMap::from([("p".into(), HashSet::from(["a".into()]))]))
    });
    let mut rows = vec![provider_row("p", "a")];
    inventory.annotate(&mut rows);
    assert_eq!(rows[0].provider_label().as_deref(), Some("p"));
}

#[test]
fn backoff_starts_at_two_seconds_and_caps_at_thirty() {
    assert_eq!(next_backoff(Duration::ZERO), Duration::from_secs(2));
    assert_eq!(next_backoff(Duration::from_secs(2)), Duration::from_secs(4));
    assert_eq!(
        next_backoff(Duration::from_secs(20)),
        Duration::from_secs(30)
    );
    assert_eq!(
        next_backoff(Duration::from_secs(30)),
        Duration::from_secs(30)
    );
}

#[test]
fn idle_polling_grows_one_second_at_a_time_and_caps_at_ten() {
    assert_eq!(
        next_idle_interval(Duration::ZERO, 5),
        Duration::from_secs(5)
    );
    assert_eq!(
        next_idle_interval(Duration::from_secs(5), 5),
        Duration::from_secs(6)
    );
    assert_eq!(
        next_idle_interval(Duration::from_secs(9), 5),
        Duration::from_secs(10)
    );
    assert_eq!(
        next_idle_interval(Duration::from_secs(10), 5),
        Duration::from_secs(10)
    );
    assert_eq!(
        next_idle_interval(Duration::ZERO, 12),
        Duration::from_secs(12)
    );
    assert_eq!(
        next_idle_interval(Duration::from_secs(12), 12),
        Duration::from_secs(12)
    );
}

#[test]
fn a_row_limit_command_is_adopted_and_forces_a_poll() {
    let mut config = Config::default();
    let mut targets = Vec::new();
    let mut next_poll = Instant::now() + Duration::from_secs(60);
    let mut force = false;
    let mut probe = None;

    apply_command(
        Command::SetRowLimit(20),
        &mut config,
        &mut targets,
        &mut next_poll,
        &mut force,
        &mut probe,
        &mut DetailQueue::default(),
    );
    assert_eq!(config.row_limit, 20);
    assert!(force);
    assert!(probe.is_none());
}

#[test]
fn a_test_account_command_records_which_connection_to_probe() {
    let mut config = Config::default();
    let mut targets = Vec::new();
    let mut next_poll = Instant::now();
    let mut force = false;
    let mut probe = None;

    apply_command(
        Command::TestAccount {
            account: "a1".into(),
        },
        &mut config,
        &mut targets,
        &mut next_poll,
        &mut force,
        &mut probe,
        &mut DetailQueue::default(),
    );
    assert_eq!(probe.as_deref(), Some("a1"));
}

#[test]
fn replacing_the_targets_resets_the_probe_and_polls_immediately() {
    let mut config = Config::default();
    let mut targets = Vec::new();
    let mut next_poll = Instant::now() + Duration::from_secs(60);
    let mut force = false;
    let mut probe = Some("a1".to_string());

    let new_targets = vec![Target {
        id: "a2".into(),
        name: "a2".into(),
        endpoint: "http://127.0.0.1:3425".into(),
        key: None,
    }];
    apply_command(
        Command::SetTargets(new_targets),
        &mut config,
        &mut targets,
        &mut next_poll,
        &mut force,
        &mut probe,
        &mut DetailQueue::default(),
    );
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].id, "a2");
    // A pending probe survives: replacing the poll list does not cancel a
    // test the user already asked for.
    assert_eq!(probe.as_deref(), Some("a1"));
    assert!(force);
}

fn detail_request(nonce: u64) -> (DetailTicket, Box<Row>) {
    let row = Row::from_record(&crate::model::UsageRecord {
        route_id: Some(7),
        ..Default::default()
    })
    .with_account("a1", "one");
    let ticket = DetailTicket {
        nonce,
        revision: 0,
        endpoint: "http://127.0.0.1:3425".into(),
        identity: row.detail_identity(),
    };
    (ticket, Box::new(row))
}

#[test]
fn detail_queue_is_bounded_latest_wins_and_does_not_force_poll_or_probe() {
    let mut config = Config::default();
    let mut targets = vec![Target {
        id: "a1".into(),
        name: "one".into(),
        endpoint: "http://127.0.0.1:3425".into(),
        key: None,
    }];
    let mut next = Instant::now() + Duration::from_secs(60);
    let original = next;
    let mut force = false;
    let mut probe = Some("probe".into());
    let mut queue = DetailQueue::default();
    let (old, row) = detail_request(1);
    apply_command(
        Command::FetchDetail {
            ticket: Box::new(old.clone()),
            row,
        },
        &mut config,
        &mut targets,
        &mut next,
        &mut force,
        &mut probe,
        &mut queue,
    );
    let (new, row) = detail_request(2);
    apply_command(
        Command::FetchDetail {
            ticket: Box::new(new.clone()),
            row,
        },
        &mut config,
        &mut targets,
        &mut next,
        &mut force,
        &mut probe,
        &mut queue,
    );
    assert_eq!(queue.pending.as_ref().unwrap().0.nonce, 2);
    assert!(!queue.accepts(&old, &targets));
    assert!(queue.accepts(&new, &targets));
    assert!(!force);
    assert_eq!(next, original);
    assert_eq!(probe.as_deref(), Some("probe"));
    apply_command(
        Command::CancelDetail,
        &mut config,
        &mut targets,
        &mut next,
        &mut force,
        &mut probe,
        &mut queue,
    );
    assert!(queue.pending.is_none());
    assert!(!queue.accepts(&new, &targets));
}

#[test]
fn target_changes_cancel_pending_and_inflight_detail_including_same_origin_edit() {
    let mut config = Config::default();
    let mut targets = vec![Target {
        id: "a1".into(),
        name: "one".into(),
        endpoint: "http://127.0.0.1:3425".into(),
        key: None,
    }];
    let mut next = Instant::now();
    let mut force = false;
    let mut probe = None;
    let mut queue = DetailQueue::default();
    let (old, row) = detail_request(1);
    queue.enqueue(old.clone(), row, &targets);
    let replacement = targets.clone();
    apply_command(
        Command::SetTargets(replacement),
        &mut config,
        &mut targets,
        &mut next,
        &mut force,
        &mut probe,
        &mut queue,
    );
    assert!(queue.pending.is_none());
    assert!(!queue.accepts(&old, &targets));
    assert_eq!(queue.revision, 1);
    let (_, row) = detail_request(2);
    queue.enqueue(old, row, &targets);
    assert!(queue.pending.is_none());
    let (mut current, row) = detail_request(3);
    current.revision = 1;
    queue.enqueue(current.clone(), row, &targets);
    assert!(queue.accepts(&current, &targets));
    targets.clear();
    assert!(!queue.accepts(&current, &targets));
}

fn feed_row(id: &str, t: &str, out: i64) -> crate::model::UsageRecord {
    serde_json::from_value(serde_json::json!({
        "id": id, "t": t, "agent": "claude", "model": "m1", "rid": "r1", "out": out
    }))
    .unwrap()
}

#[test]
fn feed_upserts_by_row_and_drops_deleted_ids() {
    let target = Target {
        id: "a1".into(),
        name: "local".into(),
        endpoint: "http://127.0.0.1:3425".into(),
        key: None,
    };
    // A ledger row carries no feed id; the same request from the feed must
    // replace it rather than show twice.
    let mut rows = vec![Row::from_record(
        &serde_json::from_value(serde_json::json!({
            "t": "2026-12-09T10:00:00Z", "agent": "claude", "model": "m1",
            "rid": "r1", "out": 1
        }))
        .unwrap(),
    )];
    let page = FeedPage {
        rows: vec![feed_row("f1", "2026-12-09T10:00:00Z", 9)],
        deleted: Vec::new(),
        next_cursor: Some("c".into()),
    };
    apply_feed(&mut rows, &page, &target, 100);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].completion_tokens, 9);
    assert_eq!(rows[0].feed_id.as_deref(), Some("f1"));

    let page = FeedPage {
        rows: vec![feed_row("f2", "2026-12-09T10:05:00Z", 3)],
        deleted: vec![crate::model::FeedGone { id: "f1".into() }],
        next_cursor: Some("d".into()),
    };
    apply_feed(&mut rows, &page, &target, 100);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].feed_id.as_deref(), Some("f2"));

    // Newest first, and bounded by the page size.
    let page = FeedPage {
        rows: vec![feed_row("f3", "2026-12-09T10:06:00Z", 1)],
        deleted: Vec::new(),
        next_cursor: None,
    };
    apply_feed(&mut rows, &page, &target, 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].feed_id.as_deref(), Some("f3"));
}

#[test]
fn rolling_window_only_matches_last_durations() {
    assert_eq!(rolling_window("last:1h"), Some(Duration::from_secs(3600)));
    assert_eq!(rolling_window("last:90m"), Some(Duration::from_secs(5400)));
    assert_eq!(rolling_window("today"), None);
    assert_eq!(rolling_window("30d"), None);
    assert_eq!(rolling_window("last:"), None);
}

#[test]
fn an_idle_panel_drops_rows_that_left_the_window() {
    let record = |json| Row::from_record(&serde_json::from_value(json).unwrap());
    let mut rows = vec![
        record(serde_json::json!({"t": "2000-01-01T00:00:00Z", "model": "old"})),
        // No time to judge by: keep it rather than guess.
        record(serde_json::json!({"model": "unknown"})),
    ];
    prune_expired(&mut rows, Some(Duration::from_secs(3600)));
    assert_eq!(rows.len(), 1);
    assert!(rows[0].started_at.is_none());
}
