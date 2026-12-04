use super::super::Metrics;
use super::*;
use crate::usage::{AgentUsage, Tokens};
use serde_json::{json, to_value};

const ID: &str = "team-gmail";
const TO: &str = "reports@example.test";

fn schedule(weekday: &str, hour: u32, time_zone: &str) -> WeeklySummary {
    serde_json::from_value(json!({
        "to": TO, "weekday": weekday, "hour": hour, "time_zone": time_zone
    }))
    .unwrap()
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

async fn never(_message: String) -> Result<(), State> {
    panic!("a summary was sent when none was due")
}

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("ember.db")).unwrap();
    (dir, store)
}

#[test]
fn fr_s14g_schedule_is_validated_and_a_connection_without_it_still_parses() {
    let plain: ProvisionedConnection =
        serde_json::from_value(json!({"provider": "gmail", "token": "t"})).unwrap();
    assert!(matches!(
        plain,
        ProvisionedConnection::Gmail {
            weekly_summary: None,
            ..
        }
    ));
    for bad in [
        json!({"to": TO, "weekday": "monday", "hour": 9, "time_zone": "UTC"}),
        json!({"to": TO, "weekday": "mon", "hour": 24, "time_zone": "UTC"}),
        json!({"to": TO, "weekday": "mon", "hour": 9, "time_zone": "Mars/Base"}),
        json!({"to": "a@b\r\nBcc: x@y", "weekday": "mon", "hour": 9, "time_zone": "UTC"}),
        json!({"to": "Name <a@b>", "weekday": "mon", "hour": 9, "time_zone": "UTC"}),
        json!({"to": "nobody", "weekday": "mon", "hour": 9, "time_zone": "UTC"}),
        json!({"to": TO, "weekday": "mon", "hour": 9, "time_zone": "UTC", "cc": TO}),
    ] {
        assert!(serde_json::from_value::<WeeklySummary>(bad).is_err());
    }
}

#[test]
fn fr_s14g_latest_and_next_slot_follow_the_local_weekday_and_hour() {
    let monday_nine = schedule("mon", 9, "Asia/Seoul");
    // Monday 2026-11-30 09:00 in Seoul is 00:00 UTC.
    let slot = at("2026-11-30T00:00:00Z");
    assert_eq!(monday_nine.latest_slot(slot), Some(slot));
    assert_eq!(
        monday_nine.latest_slot(at("2026-11-29T23:59:00Z")),
        Some(at("2026-11-23T00:00:00Z"))
    );
    assert_eq!(monday_nine.next_slot(slot), Some(at("2026-12-07T00:00:00Z")));
    assert_eq!(
        monday_nine.next_slot(at("2026-12-02T12:00:00Z")),
        Some(at("2026-12-07T00:00:00Z"))
    );

    // New York springs forward on Sunday 2026-03-08: 02:00 does not exist and moves to 03:00 EDT.
    let sunday = schedule("sun", 2, "America/New_York");
    assert_eq!(
        sunday.latest_slot(at("2026-03-08T12:00:00Z")),
        Some(at("2026-03-08T07:00:00Z"))
    );
    // A week later the same hour is 02:00 EDT.
    assert_eq!(
        sunday.next_slot(at("2026-03-08T12:00:00Z")),
        Some(at("2026-03-15T06:00:00Z"))
    );
}

#[test]
fn fr_s14g_a_slot_is_due_once_retried_after_a_wait_and_skipped_when_stale() {
    let slot = 1_000 * DAY_MS;
    assert!(due(slot, slot, &SlotHistory::default()));
    assert!(due(slot, slot + STALE_AFTER_MS, &SlotHistory::default()));
    assert!(!due(slot, slot + STALE_AFTER_MS + 1, &SlotHistory::default()));
    let sent = SlotHistory {
        sent: true,
        ..SlotHistory::default()
    };
    assert!(!due(slot, slot + 60_000, &sent));
    let failed = SlotHistory {
        sent: false,
        failures: 1,
        last_failure_at: Some(slot),
    };
    assert!(!due(slot, slot + RETRY_AFTER_MS - 1, &failed));
    assert!(due(slot, slot + RETRY_AFTER_MS, &failed));
    let exhausted = SlotHistory {
        failures: MAX_ATTEMPTS,
        ..failed
    };
    assert!(!due(slot, slot + 3 * RETRY_AFTER_MS, &exhausted));
}

#[test]
fn fr_s14g_message_carries_the_token_totals_per_harness_and_unknown_cost() {
    let tokens = |input: u64, output: u64, turns: u64| Tokens {
        input_tokens: input,
        output_tokens: output,
        total_tokens: input + output,
        turns,
        cost_usd: None,
    };
    let usage = UsageSummary {
        from: "2026-11-23".into(),
        to: "2026-11-29".into(),
        days: Vec::new(),
        totals: tokens(1_000, 250, 7),
        by_agent: vec![
            AgentUsage {
                agent: "claude-code".into(),
                tokens: tokens(800, 200, 5),
            },
            AgentUsage {
                agent: "codex".into(),
                tokens: tokens(200, 50, 2),
            },
        ],
        cost_note: COST_NOTE,
    };
    let raw = message(TO, &usage);
    let (head, encoded) = raw.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with(&format!("To: {TO}\r\nSubject: =?UTF-8?B?")));
    assert!(head.contains("Content-Type: text/plain; charset=UTF-8"));
    assert!(head.contains("Content-Transfer-Encoding: base64"));
    assert!(head.lines().all(|line| line.len() <= 78));

    let subject: String = head
        .split("Subject: ")
        .nth(1)
        .unwrap()
        .split("\r\nMIME-Version")
        .next()
        .unwrap()
        .split("\r\n ")
        .map(|word| {
            let inner = word.trim_start_matches("=?UTF-8?B?").trim_end_matches("?=");
            String::from_utf8(STANDARD.decode(inner).unwrap()).unwrap()
        })
        .collect();
    assert_eq!(subject, "Ember 주간 사용량 요약 (2026-11-23 ~ 2026-11-29)");

    let text = String::from_utf8(STANDARD.decode(encoded.replace("\r\n", "")).unwrap()).unwrap();
    assert!(text.starts_with("2026-11-23 ~ 2026-11-29 (UTC)"));
    assert!(text.contains("전체 토큰: 1250\n"));
    assert!(text.contains("입력 토큰: 1000\n"));
    assert!(text.contains("출력 토큰: 250\n"));
    assert!(text.contains("턴: 7\n"));
    assert!(text.contains("- claude-code: 1000 (입력 800, 출력 200)\n"));
    assert!(text.contains("- codex: 250 (입력 200, 출력 50)\n"));
    assert!(text.contains(&format!("비용: 알 수 없음 ({COST_NOTE})")));

    let empty = UsageSummary {
        by_agent: Vec::new(),
        ..usage
    };
    let raw = message(TO, &empty);
    let encoded = raw.split_once("\r\n\r\n").unwrap().1.replace("\r\n", "");
    let text = String::from_utf8(STANDARD.decode(encoded).unwrap()).unwrap();
    assert!(text.contains("- 보고된 사용량이 없습니다.\n"));
}

#[tokio::test]
async fn fr_s14g_deliveries_are_recorded_by_integration_id_and_read_back_without_content() {
    let (_dir, store) = store();
    let monday = schedule("mon", 9, "UTC");
    let slot = at("2026-11-30T09:00:00Z");

    // A failure is recorded with its code, and the card shows it.
    let sent = std::sync::Mutex::new(Vec::<String>::new());
    let tried = deliver_due(&store, ID, &monday, slot, |message| {
        sent.lock().unwrap().push(message);
        async { Err(State::ReauthRequired) }
    })
    .await
    .unwrap();
    assert!(tried);
    let card = to_value(summary_card(&store.conn(), ID, &monday, slot).unwrap()).unwrap();
    assert_eq!(
        card,
        json!({
            "weekday": "mon", "hour": 9, "time_zone": "UTC",
            "next_at": at("2026-12-07T09:00:00Z").timestamp_millis(),
            "last_sent_at": null,
            "last_failure": {"at": slot.timestamp_millis(), "code": "reauth_required"}
        })
    );

    // Not retried before the wait.
    let early = slot + TimeDelta::minutes(5);
    let tried = deliver_due(&store, ID, &monday, early, never)
    .await
    .unwrap();
    assert!(!tried);

    // The retry succeeds, clears the failure, and the slot is not sent again.
    let retry = slot + TimeDelta::minutes(15);
    let tried = deliver_due(&store, ID, &monday, retry, |message| {
        sent.lock().unwrap().push(message);
        async { Ok(()) }
    })
    .await
    .unwrap();
    assert!(tried);
    let again = deliver_due(&store, ID, &monday, retry + TimeDelta::hours(1), never)
    .await
    .unwrap();
    assert!(!again);

    let card = to_value(summary_card(&store.conn(), ID, &monday, retry).unwrap()).unwrap();
    assert_eq!(card["last_sent_at"], retry.timestamp_millis());
    assert_eq!(card["last_failure"], json!(null));
    let text = card.to_string();
    assert!(!text.contains(TO));
    assert!(!text.contains("Subject"));

    // Another integration's records are its own.
    let other = to_value(summary_card(&store.conn(), "other", &monday, retry).unwrap()).unwrap();
    assert_eq!(other["last_sent_at"], json!(null));

    // The records hold the ID, slot, time and outcome only.
    let conn = store.conn();
    let rows: Vec<(String, i64, i64, String, Option<String>)> = conn
        .prepare(
            "SELECT integration_id, slot_at, attempted_at, outcome, code
             FROM gmail_summary_deliveries ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                ID.to_owned(),
                slot.timestamp_millis(),
                slot.timestamp_millis(),
                "failed".to_owned(),
                Some("reauth_required".to_owned())
            ),
            (
                ID.to_owned(),
                slot.timestamp_millis(),
                retry.timestamp_millis(),
                "sent".to_owned(),
                None
            ),
        ]
    );
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|message| message.starts_with(&format!("To: {TO}\r\n"))));
}

#[tokio::test]
async fn fr_s14g_a_stale_slot_is_skipped() {
    let (_dir, store) = store();
    let monday = schedule("mon", 9, "UTC");
    let late = at("2026-12-01T09:00:01Z");
    let tried = deliver_due(&store, ID, &monday, late, never)
    .await
    .unwrap();
    assert!(!tried);
}

#[test]
fn fr_s14g_only_a_scheduled_gmail_connection_has_a_summary_card() {
    let (_dir, store) = store();
    let provisioning = Provisioning::from_json(&format!(
        r#"{{
            "scheduled": {{"provider": "gmail", "token": "t",
                "weekly_summary": {{"to": "{TO}", "weekday": "fri", "hour": 17, "time_zone": "UTC"}}}},
            "plain": {{"provider": "gmail", "token": "t"}}
        }}"#
    ))
    .unwrap();
    let row = |connection: &str| RegisteredIntegration {
        id: ID.into(),
        name: "Reports".into(),
        provider: Provider::Gmail,
        connection: connection.into(),
    };
    let now = at("2026-12-04T00:00:00Z");
    let conn = store.conn();
    let card = provisioning
        .summary_card(&conn, &row("scheduled"), now)
        .unwrap()
        .unwrap();
    assert_eq!(card.weekday, "fri");
    assert_eq!(card.next_at, Some(at("2026-12-04T17:00:00Z").timestamp_millis()));
    assert!(provisioning
        .summary_card(&conn, &row("plain"), now)
        .unwrap()
        .is_none());
    assert!(provisioning
        .summary_card(&conn, &row("missing"), now)
        .unwrap()
        .is_none());

    let metrics = to_value(Metrics::disconnected(Provider::Gmail).with_summary(Some(card))).unwrap();
    assert_eq!(metrics["summary"]["hour"], 17);
    assert!(!metrics.to_string().contains(TO));
    let metrics = to_value(Metrics::disconnected(Provider::Gmail).with_summary(None)).unwrap();
    assert!(metrics.get("summary").is_none());
}

#[test]
fn fr_s14g_a_missing_send_permission_asks_for_reauthentication() {
    assert_eq!(send_outcome(StatusCode::OK), Ok(()));
    assert_eq!(send_outcome(StatusCode::UNAUTHORIZED), Err(State::ReauthRequired));
    assert_eq!(send_outcome(StatusCode::FORBIDDEN), Err(State::ReauthRequired));
    assert_eq!(send_outcome(StatusCode::TOO_MANY_REQUESTS), Err(State::Unavailable));
    assert_eq!(send_outcome(StatusCode::INTERNAL_SERVER_ERROR), Err(State::Unavailable));
}
