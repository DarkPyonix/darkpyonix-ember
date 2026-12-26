use super::super::Metrics;
use super::*;
use serde_json::{json, to_value};

const ID: &str = "team-gmail";
const TO: &str = "reports@example.test";

fn schedule(weekday: &str, hour: u32) -> WeeklySummary {
    serde_json::from_value(json!({"to": TO, "weekday": weekday, "hour": hour})).unwrap()
}

fn zone(name: &str) -> Tz {
    name.parse().unwrap()
}

fn owner(time_zone: &str, language: Language) -> Preferences {
    Preferences {
        time_zone: zone(time_zone),
        language,
    }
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
        serde_json::from_value(json!({"provider": "gmail", "refresh": {"client_id": "c", "client_secret": "s", "refresh_token": "r"}})).unwrap();
    assert!(matches!(
        plain,
        ProvisionedConnection::Gmail {
            weekly_summary: None,
            ..
        }
    ));
    for bad in [
        json!({"to": TO, "weekday": "monday", "hour": 9}),
        json!({"to": TO, "weekday": "mon", "hour": 24}),
        // The zone is the owner's preference, not the connection's.
        json!({"to": TO, "weekday": "mon", "hour": 9, "time_zone": "UTC"}),
        json!({"to": "a@b\r\nBcc: x@y", "weekday": "mon", "hour": 9}),
        json!({"to": "Name <a@b>", "weekday": "mon", "hour": 9}),
        json!({"to": "nobody", "weekday": "mon", "hour": 9}),
        json!({"to": TO, "weekday": "mon", "hour": 9, "cc": TO}),
    ] {
        assert!(serde_json::from_value::<WeeklySummary>(bad).is_err());
    }
}

#[test]
fn fr_s14g_latest_and_next_slot_follow_the_local_weekday_and_hour() {
    let seoul = zone("Asia/Seoul");
    let monday_nine = schedule("mon", 9);
    // Monday 2026-11-30 09:00 in Seoul is 00:00 UTC.
    let slot = at("2026-11-30T00:00:00Z");
    assert_eq!(monday_nine.latest_slot(seoul, slot), Some(slot));
    assert_eq!(
        monday_nine.latest_slot(seoul, at("2026-11-29T23:59:00Z")),
        Some(at("2026-11-23T00:00:00Z"))
    );
    assert_eq!(monday_nine.next_slot(seoul, slot), Some(at("2026-12-07T00:00:00Z")));
    assert_eq!(
        monday_nine.next_slot(seoul, at("2026-12-02T12:00:00Z")),
        Some(at("2026-12-07T00:00:00Z"))
    );

    // New York springs forward on Sunday 2026-03-08: 02:00 does not exist and moves to 03:00 EDT.
    let new_york = zone("America/New_York");
    let sunday = schedule("sun", 2);
    assert_eq!(
        sunday.latest_slot(new_york, at("2026-03-08T12:00:00Z")),
        Some(at("2026-03-08T07:00:00Z"))
    );
    // A week later the same hour is 02:00 EDT.
    assert_eq!(
        sunday.next_slot(new_york, at("2026-03-08T12:00:00Z")),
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

fn tokens(input: u64, output: u64, turns: u64) -> Tokens {
    Tokens {
        input_tokens: input,
        output_tokens: output,
        total_tokens: input + output,
        turns,
        cost_usd: None,
    }
}

fn sample_week() -> WeekUsage {
    WeekUsage {
        week: Week::before(zone("Asia/Seoul"), at("2026-11-30T00:00:00Z")).unwrap(),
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
    }
}

/// The decoded subject and body of a message, after checking its headers.
fn decode(raw: &str) -> (String, String) {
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
    let body = String::from_utf8(STANDARD.decode(encoded.replace("\r\n", "")).unwrap()).unwrap();
    (subject, body)
}

#[test]
fn fr_s14g_the_week_is_the_seven_local_days_before_the_slot() {
    // Monday 2026-11-30 09:00 in Seoul: the week is Mon 11-23 to Sun 11-29, Seoul midnights.
    let week = Week::before(zone("Asia/Seoul"), at("2026-11-30T00:00:00Z")).unwrap();
    assert_eq!(week.from.to_string(), "2026-11-23");
    assert_eq!(week.to.to_string(), "2026-11-29");
    assert_eq!(week.start_ms, at("2026-11-22T15:00:00Z").timestamp_millis());
    assert_eq!(week.end_ms, at("2026-11-29T15:00:00Z").timestamp_millis());

    let store = Store::open_in_memory().unwrap();
    let session = store
        .create_session("p", crate::agents::AgentKind::Scripted, "/", None, "a")
        .unwrap();
    let usage = |input, output| crate::events::AgentEvent::Usage {
        input_tokens: input,
        output_tokens: output,
    };
    // Just before the week, its first instant, its last instant, and its end (excluded).
    for (seq, (input, at_ms)) in [
        (1, week.start_ms - 1),
        (2, week.start_ms),
        (4, week.end_ms - 1),
        (8, week.end_ms),
    ]
    .into_iter()
    .enumerate()
    {
        store.append(&session.id, &usage(input, 1)).unwrap();
        store
            .conn()
            .execute(
                "UPDATE events SET at = ?3 WHERE session_id = ?1 AND seq = ?2",
                params![session.id, seq as i64 + 1, at_ms],
            )
            .unwrap();
    }
    let counted = week_usage(&store.conn(), week).unwrap();
    assert_eq!(counted.totals, tokens(6, 2, 2));
    assert_eq!(counted.by_agent.len(), 1);
    assert_eq!(counted.by_agent[0].tokens, tokens(6, 2, 2));
}

#[test]
fn fr_s14g_korean_message_carries_the_totals_per_harness_and_unknown_cost() {
    let usage = sample_week();
    let (subject, text) = decode(&message(&Recipient(TO.into()), &usage, zone("Asia/Seoul"), Language::Ko));
    assert_eq!(subject, "Ember 주간 사용량 요약 (2026-11-23 ~ 2026-11-29)");
    assert!(text.starts_with("2026-11-23 ~ 2026-11-29 (Asia/Seoul) Ember 사용량입니다.\n"));
    assert!(text.contains("전체 토큰: 1250\n"));
    assert!(text.contains("입력 토큰: 1000\n"));
    assert!(text.contains("출력 토큰: 250\n"));
    assert!(text.contains("턴: 7\n"));
    assert!(text.contains("- claude-code: 1000 (입력 800, 출력 200)\n"));
    assert!(text.contains("- codex: 250 (입력 200, 출력 50)\n"));
    assert!(text.contains(&format!("비용: 알 수 없음 ({COST_NOTE})")));

    let empty = WeekUsage {
        by_agent: Vec::new(),
        ..usage
    };
    let (_, text) = decode(&message(&Recipient(TO.into()), &empty, zone("Asia/Seoul"), Language::Ko));
    assert!(text.contains("- 보고된 사용량이 없습니다.\n"));
}

#[test]
fn fr_s14g_english_message_carries_the_totals_per_harness_and_unknown_cost() {
    let usage = sample_week();
    let (subject, text) = decode(&message(&Recipient(TO.into()), &usage, zone("Asia/Seoul"), Language::En));
    assert_eq!(subject, "Ember weekly usage summary (2026-11-23 ~ 2026-11-29)");
    assert!(text.starts_with("2026-11-23 ~ 2026-11-29 (Asia/Seoul) Ember usage.\n"));
    assert!(text.contains("Total tokens: 1250\n"));
    assert!(text.contains("Input tokens: 1000\n"));
    assert!(text.contains("Output tokens: 250\n"));
    assert!(text.contains("Turns: 7\n"));
    assert!(text.contains("- claude-code: 1000 (input 800, output 200)\n"));
    assert!(text.contains("- codex: 250 (input 200, output 50)\n"));
    assert!(text.contains(&format!("Cost: unknown ({COST_NOTE})")));
    assert!(!text.contains("토큰"));

    let empty = WeekUsage {
        by_agent: Vec::new(),
        ..usage
    };
    let (_, text) = decode(&message(&Recipient(TO.into()), &empty, zone("Asia/Seoul"), Language::En));
    assert!(text.contains("- No usage was reported.\n"));
}

#[tokio::test]
async fn fr_s14g_deliveries_are_recorded_by_integration_id_and_read_back_without_content() {
    let (_dir, store) = store();
    let monday = schedule("mon", 9);
    let utc = owner("UTC", Language::Ko);
    let slot = at("2026-11-30T09:00:00Z");

    // A failure is recorded with its code, and the card shows it.
    let sent = std::sync::Mutex::new(Vec::<String>::new());
    let tried = deliver_due(&store, ID, &monday, &utc, slot, |message| {
        sent.lock().unwrap().push(message);
        async { Err(State::ReauthRequired) }
    })
    .await
    .unwrap();
    assert!(tried);
    let card = to_value(summary_card(&store.conn(), ID, &monday, utc.time_zone, slot).unwrap()).unwrap();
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
    let tried = deliver_due(&store, ID, &monday, &utc, early, never)
    .await
    .unwrap();
    assert!(!tried);

    // The retry succeeds, clears the failure, and the slot is not sent again.
    let retry = slot + TimeDelta::minutes(15);
    let tried = deliver_due(&store, ID, &monday, &utc, retry, |message| {
        sent.lock().unwrap().push(message);
        async { Ok(()) }
    })
    .await
    .unwrap();
    assert!(tried);
    let again = deliver_due(&store, ID, &monday, &utc, retry + TimeDelta::hours(1), never)
    .await
    .unwrap();
    assert!(!again);

    let card = to_value(summary_card(&store.conn(), ID, &monday, utc.time_zone, retry).unwrap()).unwrap();
    assert_eq!(card["last_sent_at"], retry.timestamp_millis());
    assert_eq!(card["last_failure"], json!(null));
    let text = card.to_string();
    assert!(!text.contains(TO));
    assert!(!text.contains("Subject"));

    // Another integration's records are its own.
    let other = to_value(summary_card(&store.conn(), "other", &monday, utc.time_zone, retry).unwrap()).unwrap();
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
    let monday = schedule("mon", 9);
    let utc = owner("UTC", Language::Ko);
    let late = at("2026-12-01T09:00:01Z");
    let tried = deliver_due(&store, ID, &monday, &utc, late, never)
    .await
    .unwrap();
    assert!(!tried);
}

#[test]
fn fr_s14g_only_a_scheduled_gmail_connection_has_a_summary_card() {
    let (_dir, store) = store();
    let provisioning = Provisioning::from_json(&format!(
        r#"{{
            "scheduled": {{"provider": "gmail", "refresh": {{"client_id": "c", "client_secret": "s", "refresh_token": "r"}},
                "weekly_summary": {{"to": "{TO}", "weekday": "fri", "hour": 17}}}},
            "plain": {{"provider": "gmail", "refresh": {{"client_id": "c", "client_secret": "s", "refresh_token": "r"}}}}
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
        .summary_card(&conn, &row("scheduled"), zone("UTC"), now)
        .unwrap()
        .unwrap();
    assert_eq!(card.weekday, "fri");
    assert_eq!(card.next_at, Some(at("2026-12-04T17:00:00Z").timestamp_millis()));
    assert!(provisioning
        .summary_card(&conn, &row("plain"), zone("UTC"), now)
        .unwrap()
        .is_none());
    assert!(provisioning
        .summary_card(&conn, &row("missing"), zone("UTC"), now)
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

/// The scheduler's send goes through the renewed access token (FR-S14f), and a withdrawn grant is
/// recorded as a needed reconnection without the mail leaving.
#[tokio::test]
async fn fr_s14f_the_weekly_summary_is_sent_with_a_renewed_token() {
    use axum::extract::State as Shared;
    use axum::http::{HeaderMap, StatusCode as Answer};
    use axum::routing::post;
    use axum::Json;
    use std::sync::{Arc, Mutex};

    type Sent = Arc<Mutex<Vec<String>>>;
    async fn token(body: String) -> (Answer, Json<serde_json::Value>) {
        if body.contains("refresh_token=good") {
            (Answer::OK, Json(json!({"access_token": "fresh", "expires_in": 3599, "token_type": "Bearer"})))
        } else {
            (Answer::BAD_REQUEST, Json(json!({"error": "invalid_grant"})))
        }
    }
    async fn send(Shared(sent): Shared<Sent>, headers: HeaderMap) -> Json<serde_json::Value> {
        sent.lock().unwrap().push(headers["authorization"].to_str().unwrap().to_owned());
        Json(json!({"id": "m"}))
    }
    let sent = Sent::default();
    let app = axum::Router::new()
        .route("/token", post(token))
        .route("/gmail/v1/users/me/messages/send", post(send))
        .with_state(sent.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // The owner's zone is the server's here, so the slot is taken from the schedule itself.
    for (refresh_token, outcome, mails) in [("good", ("sent", None), 1), ("gone", ("failed", Some("reauth_required")), 1)] {
        let (_dir, store) = store();
        let now = at("2026-12-04T12:00:00Z");
        let zone = preferences::effective(&store).time_zone;
        let day = weekday_name(now.with_timezone(&zone).weekday());
        let provisioning = Provisioning::from_json(
            &json!({"reports": {
                "provider": "gmail",
                "refresh": {"client_id": "c", "client_secret": "s", "refresh_token": refresh_token},
                "weekly_summary": {"to": TO, "weekday": day, "hour": 0}
            }})
            .to_string(),
        )
        .unwrap()
        .with_google_api(&base);
        let row = RegisteredIntegration { id: ID.into(), name: "Reports".into(), provider: Provider::Gmail, connection: "reports".into() };
        assert!(row.insert(&store.conn()).unwrap());
        run_once(&provisioning, &store, now).await;
        let recorded: (String, Option<String>) = store
            .conn()
            .query_row("SELECT outcome, code FROM gmail_summary_deliveries", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((recorded.0.as_str(), recorded.1.as_deref()), outcome);
        assert_eq!(sent.lock().unwrap().len(), mails);
    }
    assert_eq!(*sent.lock().unwrap(), ["Bearer fresh"]);
}
