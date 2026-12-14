use super::*;
use crate::config::AliasKind;
use crate::ui::panel::ListView;

fn row(json: &str) -> Row {
    let record: crate::model::UsageRecord = serde_json::from_str(json).expect("valid record");
    Row::from_record(&record).with_account("a1", "本机")
}

fn view<'a>(rows: &'a [Row], hidden: &'a [DisplayField]) -> ListView<'a> {
    ListView {
        rows,
        now: crate::time::parse_unix("2026-10-20T10:00:00Z").unwrap(),
        scroll: 0.0,
        hover: None,
        selected: None,
        status_text: None,
        accounts: &[],
        settings_alert: false,
        pinned: false,
        filter: crate::model::FILTER_NONE,
        hidden_fields: hidden,
        peek_upstream: false,
        field_order: DisplayField::ALL.to_vec(),
        name_color_theme: crate::config::NameColorTheme::Classic,
        query: None,
        query_draft: "",
        query_editing: false,
        query_caret: true,
    }
}

fn fields(rows: &[Row], hidden: &[DisplayField]) -> Vec<DisplayField> {
    Column::all(&view(rows, hidden))
        .into_iter()
        .filter_map(|c| match c {
            Column::Field(field) => Some(field),
            Column::Status => None,
        })
        .collect()
}

const FULL: &str = r#"{
  "t":"2026-10-20T09:59:00Z","agentName":"Claude Code","providerName":"Anthropic",
  "providerKeyName":"main","req":"sonnet-group","model":"anthropic/claude-sonnet-4",
  "served":"claude-sonnet-4","ep":"/v1/messages → /v1/chat/completions",
  "in":1000,"out":200,"cache_read":4000,"cache_write":500,"reasoning":80,
  "ms":5000,"ttft_ms":1000,"cost":0.25,"priced":true
}"#;

#[test]
fn the_status_dot_always_leads() {
    let rows = [row(FULL)];
    let columns = Column::all(&view(&rows, &[]));
    assert_eq!(columns[0], Column::Status);
    assert_eq!(columns[0].text(&rows[0], 0), "●");
}

#[test]
fn the_stream_column_follows_the_status_dot() {
    let streamed = row(FULL); // FULL carries ttft_ms, so it was streamed
    let plain = row(r#"{"model":"a"}"#);
    let rows = [streamed.clone(), plain.clone()];
    let v = view(&rows, &[]);
    let columns = Column::all(&v);
    assert_eq!(columns[1], Column::Field(DisplayField::Stream));
    let cell = columns[1];
    assert_eq!(cell.text(&streamed, 0), "流");
    assert_eq!(cell.color(&streamed, &v, &[], &[]), theme::TEXT);
    // A successful row with no first-token timing certainly was not streamed.
    assert_eq!(cell.text(&plain, 0), "非");
    assert_eq!(cell.color(&plain, &v, &[], &[]), theme::TEXT_DIM);

    // A first token timed at the call's end was one burst, not a stream.
    let burst = row(r#"{"model":"a","ms":41700,"ttft_ms":41700}"#);
    assert_eq!(cell.text(&burst, 0), "非");
    assert_eq!(cell.color(&burst, &v, &[], &[]), theme::TEXT_DIM);

    // A failed row without a first-token timing may or may not have been
    // streamed, so it stays blank rather than claiming either answer.
    let failed = row(r#"{"model":"a","status":500,"err":"boom"}"#);
    assert_eq!(cell.text(&failed, 0), "");
    let unknown = [failed];
    assert!(!fields(&unknown, &[]).contains(&DisplayField::Stream));
}

#[test]
fn failed_rows_keep_the_dot_and_gain_a_faint_red_wash() {
    let rows = [row(FULL)];
    let columns = Column::all(&view(&rows, &[]));
    assert_eq!(columns[0], Column::Status);
    assert_eq!(
        theme::failed_row_color(),
        theme::with_alpha(theme::RED, 0x1E)
    );
}

#[test]
fn columns_with_nothing_to_show_are_dropped() {
    let quiet = vec![row(r#"{"model":"gpt-5"}"#)];
    let shown = fields(&quiet, &[]);
    for absent in [
        DisplayField::Error,
        DisplayField::UpstreamModel,
        DisplayField::Retry,
    ] {
        assert!(!shown.contains(&absent), "{absent:?} should be hidden");
    }

    // The error column only appears when the cache column is off: a failed
    // row's status code already rides in the cache cell.
    let rich = vec![row(
        r#"{"model":"a","served":"b","providerKeyName":"k","status":500,"err":"boom","tries":2}"#,
    )];
    let shown = fields(&rich, &[DisplayField::Cache]);
    for present in [
        DisplayField::Error,
        DisplayField::UpstreamModel,
        DisplayField::Retry,
    ] {
        assert!(shown.contains(&present), "{present:?} should be shown");
    }
}

#[test]
fn the_error_column_steps_aside_for_the_cache_column() {
    let failed = [row(r#"{"model":"a","status":502}"#)];
    assert!(!fields(&failed, &[]).contains(&DisplayField::Error));
    assert!(fields(&failed, &[DisplayField::Cache]).contains(&DisplayField::Error));
}

#[test]
fn the_agent_column_steps_aside_for_one_caller() {
    let same = [
        row(r#"{"model":"a","agentName":"Claude Code"}"#),
        row(r#"{"model":"b","agent":"Claude Code"}"#),
    ];
    assert!(!fields(&same, &[]).contains(&DisplayField::Agent));
    assert_eq!(
        view(&same, &[])
            .single_agent_row()
            .and_then(|r| r.agent.as_deref()),
        Some("Claude Code")
    );

    // A second caller brings the column back.
    let mixed = [
        row(r#"{"model":"a","agentName":"Claude Code"}"#),
        row(r#"{"model":"b","agent":"Codex"}"#),
    ];
    assert!(fields(&mixed, &[]).contains(&DisplayField::Agent));
    assert_eq!(
        view(&mixed, &[])
            .single_agent_row()
            .and_then(|r| r.agent.as_deref()),
        None
    );

    // One row without a caller is not proof of "only this caller".
    let partial = [
        row(r#"{"model":"a","agentName":"Claude Code"}"#),
        row(r#"{"model":"b"}"#),
    ];
    assert!(fields(&partial, &[]).contains(&DisplayField::Agent));
    assert_eq!(
        view(&partial, &[])
            .single_agent_row()
            .and_then(|r| r.agent.as_deref()),
        None
    );

    // A single row counts: every row names the same caller.
    let single = [row(r#"{"model":"a","agentName":"Claude Code"}"#)];
    assert!(!fields(&single, &[]).contains(&DisplayField::Agent));
    assert_eq!(
        view(&single, &[])
            .single_agent_row()
            .and_then(|r| r.agent.as_deref()),
        Some("Claude Code")
    );

    // The settings window has the final say.
    let hidden = [DisplayField::Agent];
    assert!(!fields(&same, &hidden).contains(&DisplayField::Agent));
    assert_eq!(
        view(&same, &hidden)
            .single_agent_row()
            .and_then(|r| r.agent.as_deref()),
        None
    );
    assert_eq!(
        view(&[], &[])
            .single_agent_row()
            .and_then(|r| r.agent.as_deref()),
        None
    );
}

#[test]
fn switching_a_column_off_removes_it() {
    let rows = [row(FULL)];
    let shown = fields(&rows, &[DisplayField::Speed, DisplayField::Cost]);
    assert!(!shown.contains(&DisplayField::Speed));
    assert!(!shown.contains(&DisplayField::Cost));
    assert!(shown.contains(&DisplayField::Model));
}

#[test]
fn implausible_speeds_fade_or_disappear() {
    let rows = [
        row(r#"{"model":"a","out":200,"ms":5000,"ttft_ms":1000}"#),
        row(r#"{"model":"a","out":400,"ms":1000}"#),
        row(r#"{"model":"a","out":2000,"ms":1000}"#),
    ];
    let speed = Column::Field(DisplayField::Speed);
    let v = view(&rows, &[]);
    assert_eq!(speed.text(&rows[0], 0), " 50 tps");
    assert_eq!(speed.text(&rows[1], 0), "400 tps");
    assert_eq!(speed.text(&rows[2], 0), "");
    assert_eq!(speed.color(&rows[0], &v, &[], &[]), theme::TEXT_DIM);
    assert_eq!(speed.color(&rows[1], &v, &[], &[]), theme::TEXT_FAINT);
}

#[test]
fn saved_column_order_keeps_the_status_dot_first() {
    let rows = [row(FULL)];
    let mut v = view(&rows, &[]);
    v.field_order.reverse();
    let columns = Column::all(&v);
    assert_eq!(columns[0], Column::Status);
    let shown: Vec<_> = columns
        .into_iter()
        .filter_map(|column| match column {
            Column::Status => None,
            Column::Field(field) => Some(field),
        })
        .collect();
    let expected: Vec<_> = fields(&rows, &[]).into_iter().rev().collect();
    assert_eq!(shown, expected);
}

#[test]
fn hidden_and_dynamic_columns_reappear_at_their_saved_positions() {
    let mut config = crate::config::Config {
        field_order: vec![
            DisplayField::Retry,
            DisplayField::Error,
            DisplayField::UpstreamModel,
            DisplayField::Model,
        ],
        hidden_fields: DisplayField::ALL
            .into_iter()
            .filter(|field| {
                !matches!(
                    field,
                    DisplayField::Retry
                        | DisplayField::Error
                        | DisplayField::UpstreamModel
                        | DisplayField::Model
                )
            })
            .collect(),
        ..crate::config::Config::default()
    };
    let quiet = [row(r#"{"model":"a"}"#)];
    let mut v = view(&quiet, &config.hidden_fields);
    v.field_order = config.ordered_fields();
    assert_eq!(
        Column::all(&v),
        vec![Column::Status, Column::Field(DisplayField::Model)]
    );
    let rich = [row(r#"{"model":"a","served":"b","status":500,"tries":2}"#)];
    let mut v = view(&rich, &config.hidden_fields);
    v.field_order = config.ordered_fields();
    let expected = vec![
        Column::Status,
        Column::Field(DisplayField::Retry),
        Column::Field(DisplayField::Error),
        Column::Field(DisplayField::UpstreamModel),
        Column::Field(DisplayField::Model),
    ];
    assert_eq!(Column::all(&v), expected);
    config.toggle_field(DisplayField::Retry);
    let mut v = view(&rich, &config.hidden_fields);
    v.field_order = config.ordered_fields();
    assert_eq!(
        Column::all(&v),
        [expected[..1].to_vec(), expected[2..].to_vec()].concat()
    );
    config.toggle_field(DisplayField::Retry);
    let mut v = view(&rich, &config.hidden_fields);
    v.field_order = config.ordered_fields();
    assert_eq!(Column::all(&v), expected);
}

#[test]
fn a_peek_reveals_the_hidden_upstream_column() {
    let rows = [row(r#"{"model":"a","served":"b"}"#)];
    let hidden: Vec<DisplayField> = DisplayField::ALL
        .into_iter()
        .filter(|field| *field != DisplayField::Model)
        .collect();
    let mut v = view(&rows, &hidden);
    assert_eq!(
        Column::all(&v),
        vec![Column::Status, Column::Field(DisplayField::Model)]
    );
    v.peek_upstream = true;
    assert_eq!(
        Column::all(&v),
        vec![
            Column::Status,
            Column::Field(DisplayField::Model),
            Column::Field(DisplayField::UpstreamModel),
        ]
    );
}

#[test]
fn provider_cell_distinguishes_accounts_and_keeps_key_only_labels() {
    let column = Column::Field(DisplayField::Provider);
    let multi_account_providers =
        std::sync::Arc::new(std::collections::HashSet::from(["Provider".to_string()]));
    for (json, expected) in [
        (
            r#"{"providerName":"Provider","providerAccount":"first"}"#,
            "Provider-first",
        ),
        (
            r#"{"providerName":"Provider","providerAccount":"second"}"#,
            "Provider-second",
        ),
        (
            r#"{"providerName":"Provider","providerAccount":"long-account"}"#,
            "Provider-long-a",
        ),
        (
            r#"{"providerName":"Provider","providerAccount":"中文账号名称七"}"#,
            "Provider-中文账号名称",
        ),
        (
            r#"{"providerName":"Provider","providerKeyName":"key"}"#,
            "Provider-key",
        ),
        (
            r#"{"providerName":"Other","providerAccount":"only"}"#,
            "Other",
        ),
        (
            r#"{"providerName":"Other","providerAccount":"only","providerKeyName":"key"}"#,
            "Other-key",
        ),
    ] {
        let mut row = row(json);
        row.multi_account_providers = std::sync::Arc::clone(&multi_account_providers);
        assert_eq!(column.text(&row, 0), expected);
    }
    assert_eq!(
        column.text(
            &row(r#"{"providerName":"Provider","providerAccount":"only"}"#),
            0
        ),
        "Provider"
    );
}

#[test]
fn the_model_cell_prefers_the_served_model_with_its_effort() {
    let rows = [row(FULL)];
    let column = Column::Field(DisplayField::Model);
    assert_eq!(column.text(&rows[0], 0), "claude-sonnet-4");
}

#[test]
fn a_compaction_row_swaps_the_status_dot_for_a_triangle() {
    let plain = [row(r#"{"model":"m"}"#)];
    let compact = [row(r#"{"model":"m","kind":"compact"}"#)];
    let status = Column::Status;
    assert_eq!(status.text(&plain[0], 0), "●");
    assert_eq!(status.text(&compact[0], 0), "▲");
    // The model name itself is untouched.
    assert_eq!(Column::Field(DisplayField::Model).text(&compact[0], 0), "m");
}

#[test]
fn a_reply_naming_another_model_turns_the_status_shape_yellow() {
    let mismatched = row(r#"{"model":"anthropic/claude-sonnet-4","served":"claude-opus-4"}"#);
    let same = row(r#"{"model":"anthropic/claude-sonnet-4","served":"claude-sonnet-4"}"#);
    let dated = row(r#"{"model":"gpt-5","served":"gpt-5-2025-08-07"}"#);
    let failed =
        row(r#"{"model":"anthropic/claude-sonnet-4","served":"claude-opus-4","status":500}"#);
    let compact = row(r#"{"model":"a","served":"b","kind":"compact"}"#);
    let rows = [
        mismatched.clone(),
        same.clone(),
        dated.clone(),
        failed.clone(),
        compact.clone(),
    ];
    let v = view(&rows, &[]);
    let color = |row: &Row| Column::Status.color(row, &v, &[], &[]);
    assert_eq!(color(&mismatched), theme::YELLOW);
    assert_eq!(color(&same), theme::GREEN);
    // A contained variant, such as a date suffix, is still the same model.
    assert_eq!(color(&dated), theme::GREEN);
    // The warning outranks the failure red; the triangle changes too.
    assert_eq!(color(&failed), theme::YELLOW);
    assert_eq!(color(&compact), theme::YELLOW);

    // The upstream column shows the raw reply string: no short-name stripping
    // and no display aliases.
    let raw = row(r#"{"model":"anthropic/claude-sonnet-4","served":"vendor/claude-opus-4"}"#);
    let mut config = crate::config::Config::default();
    config.upsert_alias(AliasKind::Model, "claude", "c");
    let shown = raw.for_display(&config);
    assert_eq!(shown.model, "c-sonnet-4");
    assert_eq!(
        Column::Field(DisplayField::UpstreamModel).text(&shown, 0),
        "vendor/claude-opus-4"
    );
}

#[test]
fn the_status_column_reserves_the_wider_shape() {
    let plain = [row(r#"{"model":"m"}"#)];
    let columns = [Column::Status];
    let mine = |s: &str| if s == "▲" { 3.0 } else { 1.0 };
    let width = column_widths(&plain, &columns, 0, 1.0, mine)[0];
    assert_eq!(width, 3.0 + CELL_HPAD * 2.0);
}

#[test]
fn token_cells_are_compact_and_the_cache_cell_carries_the_status_code() {
    let rows = [row(FULL)];
    let tokens = Column::Field(DisplayField::Tokens).text(&rows[0], 0);
    assert_eq!(tokens, fmt::tokens_compact(5700));

    let cache = Column::Field(DisplayField::Cache).text(&rows[0], 0);
    assert!(cache.ends_with('%'));

    let failed = row(r#"{"model":"a","status":502,"in":100,"cache_read":900}"#);
    assert_eq!(Column::Field(DisplayField::Cache).text(&failed, 0), "502");
    let failed_rows = [failed.clone()];
    assert_eq!(
        Column::Field(DisplayField::Cache).color(&failed, &view(&failed_rows, &[]), &[], &[]),
        theme::RED
    );
}

#[test]
fn a_499_reads_as_a_cancellation_in_normal_text_colour() {
    let cancelled = row(r#"{"model":"a","status":499}"#);
    let rows = [cancelled.clone()];
    let v = view(&rows, &[]);
    for field in [DisplayField::Cache, DisplayField::Error] {
        assert_eq!(Column::Field(field).text(&cancelled, 0), "取消");
        assert_eq!(
            Column::Field(field).color(&cancelled, &v, &[], &[]),
            theme::TEXT_FAINT
        );
    }

    // Other failures keep the red code.
    let failed = row(r#"{"model":"a","status":500}"#);
    assert_eq!(Column::Field(DisplayField::Cache).text(&failed, 0), "500");
}

#[test]
fn the_cache_cell_shows_an_error_type_when_enabled() {
    let on = crate::config::Config {
        cache_error_type: true,
        ..Default::default()
    };
    let shown = |json: &str| row(json).for_display(&on);

    let failed = shown(r#"{"model":"a","status":502,"err_type":"rate_limit_error"}"#);
    assert_eq!(
        Column::Field(DisplayField::Cache).text(&failed, 0),
        "rate_limit_error"
    );

    // Without a type the existing code text is the fallback.
    assert_eq!(
        Column::Field(DisplayField::Cache).text(&shown(r#"{"model":"a","status":502}"#), 0),
        "502"
    );
    assert_eq!(
        Column::Field(DisplayField::Cache).text(&shown(r#"{"model":"a","status":499}"#), 0),
        "取消"
    );
    // A 499 that does carry a type shows the type instead.
    assert_eq!(
        Column::Field(DisplayField::Cache).text(
            &shown(r#"{"model":"a","status":499,"err_type":"client_gone"}"#),
            0
        ),
        "client_gone"
    );

    // A live failure uses the trace's fail taxonomy.
    let mut active: crate::model::ActiveRequest =
        serde_json::from_str(r#"{"route":9,"model":"gpt-5"}"#).unwrap();
    active.trace_status = Some(502);
    active.trace_fail = Some("upstream_error".into());
    let live = Row::from_active(&active).for_display(&on);
    assert_eq!(
        Column::Field(DisplayField::Cache).text(&live, 0),
        "upstream_error"
    );

    // Switched off, the code stays.
    let off = row(r#"{"model":"a","status":502,"err_type":"rate_limit_error"}"#)
        .for_display(&crate::config::Config::default());
    assert_eq!(Column::Field(DisplayField::Cache).text(&off, 0), "502");

    // A healthy row keeps its hit rate under the switch.
    let healthy = shown(r#"{"model":"a","in":100,"cache_read":50}"#);
    assert_eq!(
        Column::Field(DisplayField::Cache).text(&healthy, 0),
        "33.33%"
    );
}

#[test]
fn a_long_error_type_is_capped_and_ellipsized() {
    let on = crate::config::Config {
        cache_error_type: true,
        ..Default::default()
    };
    let long = row(
        r#"{"model":"a","status":502,"err_type":"a_very_long_upstream_error_type_name_that_keeps_going"}"#,
    )
    .for_display(&on);
    let rows = [long];
    let columns = [Column::Field(DisplayField::Cache)];
    let measure = |s: &str| s.chars().count() as f32 * 8.0;
    for scale in [1.0f32, 1.5, 2.0] {
        let widths = column_widths(&rows, &columns, 0, scale, |s| measure(s) * scale);
        assert_eq!(widths[0], CACHE_MAX_WIDTH * scale);
        let full = columns[0].text(&rows[0], 0);
        let shown = ellipsize(&full, widths[0] - CELL_HPAD * scale * 2.0, |s| {
            measure(s) * scale
        });
        assert!(shown.ends_with('…'));
        assert!(measure(&shown) * scale <= widths[0] - CELL_HPAD * scale * 2.0);
    }

    // A percentage never approaches the cap.
    let healthy = row(r#"{"model":"a","in":100,"cache_read":50}"#).for_display(&on);
    let widths = column_widths(&[healthy], &columns, 0, 1.0, measure);
    assert!(widths[0] < CACHE_MAX_WIDTH);
}

#[test]
fn retry_cells_distinguish_a_retry_from_a_handover() {
    assert_eq!(
        Column::Field(DisplayField::Retry).text(&row(r#"{"tries":3}"#), 0),
        "2×"
    );
    assert_eq!(
        Column::Field(DisplayField::Retry).text(&row(r#"{"handed_on":true}"#), 0),
        "换"
    );
    // A merged request row reports the previous attempts instead.
    assert_eq!(
        Column::Field(DisplayField::Retry).text(&row(r#"{"handed_on":true,"tries":3}"#), 0),
        "2×"
    );
    assert_eq!(Column::Field(DisplayField::Retry).text(&row("{}"), 0), "");
}

#[test]
fn live_retries_show_the_attempt_count_and_latest_failure_code() {
    let mut active: crate::model::ActiveRequest =
        serde_json::from_str(r#"{"route":9,"started":"2026-10-20T09:00:00Z","model":"gpt-5"}"#)
            .unwrap();
    active.trace_attempts = 2;
    active.trace_status = Some(429);
    let live = Row::from_active(&active);

    assert_eq!(Column::Field(DisplayField::Retry).text(&live, 0), "1×");
    assert_eq!(Column::Field(DisplayField::Cache).text(&live, 0), "429");
    assert_eq!(Column::Field(DisplayField::Error).text(&live, 0), "429");
    assert!(fields(std::slice::from_ref(&live), &[]).contains(&DisplayField::Retry));
}

#[test]
fn source_and_completion_cells_read_as_the_design_describes() {
    let row = row(r#"{"ep":"chat","host":"api.example","out":1200,"reasoning":300}"#);
    assert_eq!(
        Column::Field(DisplayField::Source).text(&row, 0),
        "chat · api.example"
    );
    assert_eq!(
        Column::Field(DisplayField::Completion).text(&row, 0),
        "出 1.2k 思 300"
    );
}

#[test]
fn error_cells_only_show_codes_and_long_messages_never_widen_the_table() {
    let short = row(r#"{"model":"a","status":500,"err":"short"}"#);
    let mut long = short.clone();
    long.error = Some("很长的错误\n".repeat(1000));
    long.error_type = Some("a_very_long_error_type".repeat(100));
    let columns = Column::all(&view(std::slice::from_ref(&long), &[]));
    let widths = |row: &Row| {
        column_widths(std::slice::from_ref(row), &columns, 0, 1.0, |s| {
            s.chars().count() as f32
        })
    };
    assert_eq!(Column::Field(DisplayField::Error).text(&long, 0), "500");
    assert_eq!(widths(&short), widths(&long));
    assert_eq!(
        long.error.as_deref(),
        Some("很长的错误\n".repeat(1000).as_str())
    );
}

#[test]
fn error_column_can_show_a_status_only_record_but_not_an_error_message_without_a_code() {
    let failed = [row(r#"{"status":502}"#)];
    assert!(fields(&failed, &[DisplayField::Cache]).contains(&DisplayField::Error));
    assert_eq!(
        Column::Field(DisplayField::Error).text(&failed[0], 0),
        "502"
    );
    let without_code = [row(r#"{"status":0,"err":"timeout"}"#)];
    assert!(!fields(&without_code, &[DisplayField::Cache]).contains(&DisplayField::Error));
    assert_eq!(
        Column::Field(DisplayField::Error).text(&without_code[0], 0),
        ""
    );
    let recovered = row(r#"{"status":200,"tries":3}"#);
    assert_eq!(Column::Field(DisplayField::Error).text(&recovered, 0), "");
}

#[test]
fn a_low_cache_rate_is_red_and_a_healthy_one_green() {
    let healthy = row(FULL);
    let weak = row(r#"{"in":50000,"cache_read":1000}"#);
    let rows = [healthy.clone(), weak.clone()];
    let v = view(&rows, &[]);
    let color = |row: &Row| Column::Field(DisplayField::Cache).color(row, &v, &[], &[]);
    assert_eq!(color(&healthy), theme::GREEN);
    assert_eq!(color(&weak), theme::RED);
}

#[test]
fn a_fable_row_with_uncached_input_above_four_has_a_red_model_name() {
    let rows = [
        row(r#"{"model":"claude-fable-5-2","in":5}"#),
        row(r#"{"model":"any/Claude-Fable-5-2","in":5000,"cache_read":9}"#),
        row(r#"{"model":"claude-fable-5-2","in":4,"cache_read":90000}"#),
        row(r#"{"model":"claude-sonnet-4","in":5000}"#),
    ];
    let v = view(&rows, &[]);
    let color = |row: &Row| Column::Field(DisplayField::Model).color(row, &v, &[], &[]);
    assert_eq!(color(&rows[0]), theme::RED);
    assert_eq!(color(&rows[1]), theme::RED);
    assert_eq!(color(&rows[2]), theme::TEXT);
    assert_eq!(color(&rows[3]), theme::TEXT);

    // Decided on the raw name: a display alias cannot hide the alert.
    let config = crate::config::Config {
        model_aliases: vec![crate::config::NameAlias {
            from: "claude-fable".into(),
            to: "F".into(),
            logo: String::new(),
            logo_bg: String::new(),
        }],
        ..Default::default()
    };
    let shown = rows[0].for_display(&config);
    assert!(!shown.model.to_lowercase().contains("fable"));
    assert_eq!(color(&shown), theme::RED);

    // Switched off in settings, the name keeps its ordinary colour.
    let off = crate::config::Config {
        fable_input_alert: false,
        ..Default::default()
    };
    assert_eq!(color(&rows[0].for_display(&off)), theme::TEXT);
}

#[test]
fn a_provider_keeps_the_colour_the_palette_gave_it() {
    let rows = vec![
        row(r#"{"model":"a","provider":"openai"}"#),
        row(r#"{"model":"b","provider":"anthropic"}"#),
    ];
    let v = view(&rows, &[]);
    let providers = panel::provider_palette(&rows, v.name_color_theme);
    let color = Column::Field(DisplayField::Provider).color(&rows[0], &v, &providers, &[]);
    let expected = providers
        .iter()
        .find(|(name, _)| *name == "openai")
        .map(|(_, c)| *c);
    assert_eq!(Some(color), expected);
}

#[test]
fn theme_and_model_effort_colours_reach_cells_without_changing_status_colours() {
    let rows = vec![
        row(r#"{"model":"a","effort":"high","provider":"X","status":502}"#),
        row(r#"{"model":"a","effort":"low","provider":"X","status":200}"#),
        row(r#"{"model":"a","provider":"Y","status":200}"#),
    ];
    for theme in crate::config::NameColorTheme::ALL {
        let mut v = view(&rows, &[]);
        v.name_color_theme = theme;
        let providers = panel::provider_palette(&rows, v.name_color_theme);
        let models = panel::model_palette(&rows, v.name_color_theme);
        let model = Column::Field(DisplayField::Model);
        let colours: Vec<_> = rows
            .iter()
            .map(|row| model.color(row, &v, &providers, &models))
            .collect();
        assert_ne!(colours[0], colours[1]);
        assert_ne!(colours[1], colours[2]);
        assert_ne!(colours[0], colours[2]);
        for row in &rows {
            let key = panel::model_color_key(row);
            let expected = models.iter().find(|(name, _)| *name == key).unwrap().1;
            assert_eq!(model.color(row, &v, &providers, &models), expected);
        }
        assert_eq!(
            Column::Field(DisplayField::Provider).color(&rows[0], &v, &providers, &models),
            providers[1].1
        );
        assert_eq!(
            Column::Status.color(&rows[0], &v, &providers, &models),
            theme::RED
        );
        assert_eq!(
            Column::Status.color(&rows[1], &v, &providers, &models),
            theme::GREEN
        );
        assert_eq!(
            Column::Field(DisplayField::Cache).color(&rows[0], &v, &providers, &models),
            theme::RED
        );
        assert_eq!(
            Column::Field(DisplayField::Agent).color(&rows[0], &v, &providers, &models),
            theme::RED
        );
    }
}

#[test]
fn the_latency_halves_are_separate_columns_in_order() {
    let rows = [row(r#"{"model":"a","ms":789200,"ttft_ms":456500}"#)];
    let shown = fields(&rows, &[]);
    let first = shown
        .iter()
        .position(|field| *field == DisplayField::FirstToken)
        .expect("first-token column");
    assert_eq!(shown[first + 1], DisplayField::TotalTime);
    assert_eq!(
        Column::Field(DisplayField::FirstToken).text(&rows[0], 0),
        "457s"
    );
    assert_eq!(
        Column::Field(DisplayField::TotalTime).text(&rows[0], 0),
        "789s"
    );
    // Either half can be switched off on its own; the other keeps its spot.
    let only_total = fields(&rows, &[DisplayField::FirstToken]);
    assert!(!only_total.contains(&DisplayField::FirstToken));
    assert!(only_total.contains(&DisplayField::TotalTime));
    let only_first = fields(&rows, &[DisplayField::TotalTime]);
    assert!(only_first.contains(&DisplayField::FirstToken));
    assert!(!only_first.contains(&DisplayField::TotalTime));
}

#[test]
fn each_latency_half_warms_by_its_own_reading() {
    let rows = [
        row(r#"{"model":"a","ms":59999,"ttft_ms":59999}"#),
        row(r#"{"model":"a","ms":60000,"ttft_ms":60000}"#),
        row(r#"{"model":"a","ms":119999,"ttft_ms":119999}"#),
        row(r#"{"model":"a","ms":120000,"ttft_ms":120000}"#),
        // A fast first token does not calm a slow total.
        row(r#"{"model":"a","ms":200000,"ttft_ms":1000}"#),
    ];
    let v = view(&rows, &[]);
    let first = |row: &Row| Column::Field(DisplayField::FirstToken).color(row, &v, &[], &[]);
    let total = |row: &Row| Column::Field(DisplayField::TotalTime).color(row, &v, &[], &[]);
    assert_eq!(first(&rows[0]), theme::TEXT_DIM);
    assert_eq!(total(&rows[0]), theme::TEXT_DIM);
    assert_eq!(first(&rows[1]), theme::YELLOW);
    assert_eq!(total(&rows[1]), theme::YELLOW);
    assert_eq!(first(&rows[2]), theme::YELLOW);
    assert_eq!(total(&rows[2]), theme::YELLOW);
    assert_eq!(first(&rows[3]), theme::RED);
    assert_eq!(total(&rows[3]), theme::RED);
    assert_eq!(first(&rows[4]), theme::TEXT_DIM);
    assert_eq!(total(&rows[4]), theme::RED);
}

#[test]
fn a_running_total_colours_the_total_half_while_first_token_is_missing() {
    // A request still in flight has only its elapsed time so far.
    let live = row(r#"{"model":"a","ms":130000}"#);
    // Zero is a real first-token reading, not a missing one.
    let immediate = row(r#"{"model":"a","ms":200000,"ttft_ms":0}"#);
    let rows = [live.clone(), immediate.clone()];
    let v = view(&rows, &[]);
    let first = |row: &Row| Column::Field(DisplayField::FirstToken).color(row, &v, &[], &[]);
    let total = |row: &Row| Column::Field(DisplayField::TotalTime).color(row, &v, &[], &[]);
    assert_eq!(
        Column::Field(DisplayField::FirstToken).text(&live, v.now),
        "-"
    );
    assert_eq!(
        Column::Field(DisplayField::TotalTime).text(&live, v.now),
        "130s"
    );
    assert_eq!(first(&live), theme::TEXT_DIM);
    assert_eq!(total(&live), theme::RED);
    assert_eq!(
        Column::Field(DisplayField::FirstToken).text(&immediate, v.now),
        "-"
    );
    assert_eq!(first(&immediate), theme::TEXT_DIM);
    assert_eq!(total(&immediate), theme::RED);
}

#[test]
fn supplier_width_is_capped_at_each_density_without_capping_other_columns() {
    let mut long = row(r#"{"provider":"p","providerAccount":"account","model":"m"}"#);
    long.multi_account_providers =
        std::sync::Arc::new(std::collections::HashSet::from(["p".into()]));
    long.provider_account = Some("长账号".repeat(100));
    long.provider = Some("long-provider-".repeat(30));
    long.model = "x".repeat(100);
    let rows = [long];
    let columns = [
        Column::Field(DisplayField::Provider),
        Column::Field(DisplayField::Model),
    ];
    for scale in [1.0, 1.5, 2.0] {
        let measure = |s: &str| s.chars().count() as f32 * 8.0 * scale;
        let widths = column_widths(&rows, &columns, 0, scale, measure);
        assert_eq!(widths[0], PROVIDER_MAX_WIDTH * scale);
        assert!(widths[1] > PROVIDER_MAX_WIDTH * scale);
        let full = columns[0].text(&rows[0], 0);
        let shown = ellipsize(&full, widths[0] - CELL_HPAD * scale * 2.0, measure);
        assert!(shown.ends_with("…"));
        assert!(measure(&shown) <= widths[0] - CELL_HPAD * scale * 2.0);
        assert_eq!(
            rows[0].provider_account.as_ref().unwrap().chars().count(),
            300
        );
    }
}

#[test]
fn a_supplier_that_fits_its_column_exactly_is_not_ellipsized() {
    // `column_widths` sizes the column as measured text plus padding; the
    // budget must still hold the measured width after that padding is
    // subtracted again, or the widest label truncates itself.
    for scale in [1.0f32, 1.25, 1.5, 1.75, 1.87, 2.0] {
        for step in 0..2000 {
            let measured = step as f32 / 7.0;
            let column = measured + CELL_HPAD * scale * 2.0;
            assert!(
                cell_text_width(column, scale) >= measured,
                "scale {scale} measured {measured}"
            );
        }
    }

    // And the widest supplier label survives a real layout round trip.
    let rows = [row(r#"{"provider":"QwenWork","model":"m"}"#)];
    let columns = [Column::Field(DisplayField::Provider)];
    let scale = 1.75;
    let measure = |s: &str| s.chars().count() as f32 * 8.0 * scale;
    let widths = column_widths(&rows, &columns, 0, scale, measure);
    let full = columns[0].text(&rows[0], 0);
    assert_eq!(
        ellipsize(&full, cell_text_width(widths[0], scale), measure),
        full
    );
}

#[test]
fn supplier_ellipsis_preserves_short_text_and_never_splits_unicode() {
    let measure = |s: &str| {
        s.chars()
            .map(|c| if c.is_ascii() { 1.0 } else { 2.0 })
            .sum::<f32>()
    };
    assert_eq!(ellipsize("P-account", 20.0, measure), "P-account");
    assert_eq!(ellipsize("P-中文账号🙂", 9.0, measure), "P-中文…");
    assert_eq!(ellipsize("long-provider", 6.0, measure), "long…");
    assert_eq!(ellipsize("long-provider", 1.0, measure), "");
    assert_eq!(ellipsize("P-account", 2.0, measure), "…");
    assert_eq!(ellipsize("", 0.0, measure), "");
}

#[test]
fn a_mapped_icon_reserves_room_before_the_model_name() {
    let measure = |s: &str| s.chars().count() as f32;
    let columns = [Column::Field(DisplayField::Model)];
    let mut config = crate::config::Config::default();
    config.upsert_alias_with_logo(
        AliasKind::Model,
        "gpt-",
        "",
        r"C:\icons\mark.png",
        "#123456",
    );

    let gpt = [row(r#"{"model":"gpt-5"}"#).for_display(&config)];
    assert!(gpt[0].logo.is_some(), "the mapping supplies the mark");
    // The mapping also strips "gpt-", so the text is one character wide.
    let widths = column_widths(&gpt, &columns, 0, 1.0, measure);
    assert_eq!(
        widths[0],
        1.0 + theme::ICON_SIZE + theme::ICON_GAP + CELL_HPAD * 2.0,
        "the mark and its gap widen the cell"
    );

    // No mapping, no icon: the same row keeps its plain text width.
    let plain = [row(r#"{"model":"gpt-5"}"#).for_display(&crate::config::Config::default())];
    assert!(plain[0].logo.is_none());
    let widths = column_widths(&plain, &columns, 0, 1.0, measure);
    assert_eq!(widths[0], 5.0 + CELL_HPAD * 2.0);

    // The icon is decided on the raw model, so stripping "gpt-" from the
    // visible name does not remove it.
    assert_eq!(gpt[0].display_model(), "5");
    let logo = gpt[0].logo.as_ref().expect("mapped icon");
    assert_eq!(logo.source, r"C:\icons\mark.png");
    assert_eq!(logo.bg, Some(0xFF12_3456));
}

#[test]
fn provider_and_agent_mappings_supply_their_icons() {
    let mut config = crate::config::Config::default();
    config.upsert_alias_with_logo(AliasKind::Provider, "anthropic", "", r"C:\icons\a.png", "");
    config.upsert_alias_with_logo(
        AliasKind::Agent,
        "claude code",
        "",
        r"C:\icons\cc.png",
        "#000000",
    );

    let rows = [row(
        r#"{"provider":"anthropic","providerName":"Anthropic","agent":"cc","agentName":"Claude Code"}"#,
    )
    .for_display(&config)];
    assert_eq!(
        rows[0].provider_logo.as_ref().map(|l| l.source.as_str()),
        Some(r"C:\icons\a.png")
    );
    let agent_logo = rows[0].agent_logo.as_ref().expect("agent icon");
    assert_eq!(agent_logo.source, r"C:\icons\cc.png");
    assert_eq!(agent_logo.bg, Some(0xFF00_0000));

    // The mapping also strips the name, so the cell is icon-only: it reserves
    // the mark but not the gap that would separate it from text.
    let widths = column_widths(&rows, &[Column::Field(DisplayField::Agent)], 0, 1.0, |s| {
        s.chars().count() as f32
    });
    assert_eq!(widths[0], theme::ICON_SIZE + CELL_HPAD * 2.0);

    // Against a default config neither name wears a mark.
    let plain = [row(
        r#"{"provider":"anthropic","providerName":"Anthropic","agent":"cc","agentName":"Claude Code"}"#,
    )
    .for_display(&crate::config::Config::default())];
    assert!(plain[0].provider_logo.is_none());
    assert!(plain[0].agent_logo.is_none());
}

#[test]
fn shared_sessions_colour_the_same_model_differently() {
    let mut rows = vec![
        row(r#"{"model":"m","session":"s1"}"#),
        row(r#"{"model":"m","session":"s2"}"#),
    ];
    for row in &mut rows {
        row.session_shared = true;
    }
    let v = view(&rows, &[]);
    let providers = panel::provider_palette(&rows, v.name_color_theme);
    let models = panel::model_palette(&rows, v.name_color_theme);
    let model = Column::Field(DisplayField::Model);
    let colours: Vec<_> = rows
        .iter()
        .map(|row| model.color(row, &v, &providers, &models))
        .collect();
    assert_ne!(colours[0], colours[1]);

    // Without the shared flag the session leaves the colour key alone.
    let plain: Vec<_> = rows
        .iter()
        .map(|row| {
            let mut row = row.clone();
            row.session_shared = false;
            row
        })
        .collect();
    let v = view(&plain, &[]);
    let providers = panel::provider_palette(&plain, v.name_color_theme);
    let models = panel::model_palette(&plain, v.name_color_theme);
    assert_eq!(
        model.color(&plain[0], &v, &providers, &models),
        model.color(&plain[1], &v, &providers, &models)
    );
}

#[test]
fn columns_are_as_wide_as_their_widest_cell() {
    let rows = vec![
        row(r#"{"model":"short"}"#),
        row(r#"{"model":"a-much-longer-model-name"}"#),
    ];
    let columns = Column::all(&view(&rows, &[]));
    let widths = column_widths(&rows, &columns, 0, 2.0, |text| text.chars().count() as f32);
    assert_eq!(widths.len(), columns.len());
    let model_index = columns
        .iter()
        .position(|c| *c == Column::Field(DisplayField::Model))
        .expect("model column");
    assert_eq!(widths[model_index], 24.0 + 4.0);
}
