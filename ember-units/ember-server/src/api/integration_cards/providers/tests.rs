use super::*;
use serde_json::{json, to_value};

#[test]
fn fr_l38_calendar_uses_local_day_and_real_meeting_and_focus_blocks() {
    let now = "2026-03-08T16:00:00Z".parse().unwrap();
    let day = CalendarDay::at(now, chrono_tz::America::New_York).unwrap();
    assert_eq!(day.date.to_string(), "2026-03-08");
    assert_eq!((day.end - day.start).num_hours(), 23);

    let page: CalendarPage = serde_json::from_value(json!({
        "summary": "My calendar",
        "items": [
            {"summary":"Focus after midnight","eventType":"focusTime",
             "start":{"dateTime":"2026-03-07T23:00:00-05:00"},"end":{"dateTime":"2026-03-08T03:30:00-04:00"}},
            {"summary":"Focused preparation","eventType":"focusTime",
             "start":{"dateTime":"2026-03-08T03:00:00-04:00"},"end":{"dateTime":"2026-03-08T04:00:00-04:00"}},
            {"summary":"Team planning","eventType":"default","attendees":[{"self":true},{}],
             "start":{"dateTime":"2026-03-08T10:00:00-04:00"},"end":{"dateTime":"2026-03-08T11:00:00-04:00"}},
            {"summary":"Personal reminder",
             "start":{"dateTime":"2026-03-08T11:00:00-04:00"},"end":{"dateTime":"2026-03-08T11:30:00-04:00"}},
            {"summary":"Declined","attendees":[{"self":true,"responseStatus":"declined"},{}],
             "start":{"dateTime":"2026-03-08T12:00:00-04:00"},"end":{"dateTime":"2026-03-08T12:30:00-04:00"}},
            {"summary":"All day event","attendees":[{}],
             "start":{"date":"2026-03-08"},"end":{"date":"2026-03-09"}},
            {"summary":"Cancelled event","status":"cancelled","attendees":[{}],
             "start":{"dateTime":"2026-03-08T13:00:00-04:00"},"end":{"dateTime":"2026-03-08T13:30:00-04:00"}},
            {"summary":"Available","transparency":"transparent","attendees":[{}],
             "start":{"dateTime":"2026-03-08T14:00:00-04:00"},"end":{"dateTime":"2026-03-08T14:30:00-04:00"}},
            {"summary":"Room only","attendees":[{"self":true},{"resource":true}],
             "start":{"dateTime":"2026-03-08T15:00:00-04:00"},"end":{"dateTime":"2026-03-08T15:30:00-04:00"}}
        ]
    })).unwrap();

    let card = to_value(day.metrics(page.summary, page.items, now).unwrap()).unwrap();
    assert_eq!(card["provider"], "calendar");
    assert_eq!(card["state"], "connected");
    assert_eq!(card["checked_at"], now.timestamp_millis());
    assert_eq!(card["account"], "My calendar");
    assert_eq!(card["day"], "2026-03-08");
    assert_eq!(card["time_zone"], "America/New_York");
    assert_eq!(card["meeting_count"], 1);
    assert_eq!(card["focus_minutes"], 180);
    assert_eq!(card["timeline"].as_array().unwrap().len(), 3);
    assert_eq!(card["timeline"][0]["kind"], "focus");
    assert_eq!(card["timeline"][0]["start"], "2026-03-08T00:00:00-05:00");
    assert_eq!(card["timeline"][2]["title"], "Team planning");
    assert_eq!(card["timeline"][2]["kind"], "meeting");
}

#[test]
fn fr_l38_calendar_distinguishes_empty_success_from_no_provider_data() {
    let now = "2026-01-01T12:00:00Z".parse().unwrap();
    let day = CalendarDay::at(now, chrono_tz::UTC).unwrap();
    let card = to_value(day.metrics(None, Vec::new(), now).unwrap()).unwrap();
    assert_eq!(card["state"], "connected");
    assert_eq!(card["meeting_count"], 0);
    assert_eq!(card["focus_minutes"], 0);
    assert_eq!(card["timeline"], json!([]));

    let card = to_value(Metrics::disconnected(Provider::Calendar)).unwrap();
    assert_eq!(card["state"], "disconnected");
    for key in ["meeting_count", "focus_minutes", "timeline"] {
        assert!(card.get(key).is_none());
    }
}

#[test]
fn fr_l38_slack_uses_workspace_and_distinguishes_expired_tokens() {
    let response: SlackAuth = serde_json::from_value(json!({
        "ok":true,"team":"Ember team","user":"ember"
    }))
    .unwrap();
    assert_eq!(response.workspace().unwrap(), "Ember team");
    for (error, expected) in [
        ("token_expired", State::ReauthRequired),
        ("token_revoked", State::ReauthRequired),
        ("invalid_auth", State::ReauthRequired),
        ("ratelimited", State::Unavailable),
    ] {
        let response: SlackAuth =
            serde_json::from_value(json!({"ok":false,"error":error})).unwrap();
        assert_eq!(response.workspace(), Err(expected));
    }
}

#[test]
fn fr_l38_discord_lists_only_live_configured_channels() {
    let channels: Vec<DiscordChannel> = serde_json::from_value(json!([
        {"id":"111","name":"alerts"},
        {"id":"222","name":"private"},
        {"id":"333","name":"builds"}
    ]))
    .unwrap();
    let configured = vec!["333".to_string(), "000".to_string(), "111".to_string()];
    assert_eq!(
        configured_channels(&configured, channels),
        ["builds", "alerts"]
    );
}

#[test]
fn fr_s14_provider_secrets_do_not_enter_card_payloads() {
    let connection: ProvisionedConnection = serde_json::from_value(json!({
        "provider":"gmail","refresh": {"client_id": "c", "client_secret": "s", "refresh_token": "credential-not-for-the-card"}
    }))
    .unwrap();
    assert_eq!(connection.provider(), Provider::Gmail);
    let profile: GmailProfile = serde_json::from_value(json!({
        "emailAddress":"ember@example.test","messagesTotal":782,"historyId":"unused"
    }))
    .unwrap();
    let payload = to_value(Metrics::account(
        Provider::Gmail,
        profile.email_address,
        None,
    ))
    .unwrap();
    assert_eq!(payload["account"], "ember@example.test");
    assert_eq!(payload["state"], "connected");
    assert!(payload.get("channels").is_none());
    assert!(!payload.to_string().contains("credential-not-for-the-card"));
    assert!(!payload.to_string().contains("messagesTotal"));
}

#[test]
fn fr_s14c_a_github_connection_takes_an_api_root() {
    let connection: ProvisionedConnection =
        serde_json::from_value(json!({"provider":"github","token":"ghs_x"})).unwrap();
    assert_eq!(connection.provider(), Provider::Github);
    assert_eq!(connection.github(), Some((GITHUB_API_URL, "ghs_x")));
    let connection: ProvisionedConnection = serde_json::from_value(
        json!({"provider":"github","token":"ghs_x","api_url":"https://ghe.example.test/api/v3/"}),
    )
    .unwrap();
    assert_eq!(connection.github(), Some(("https://ghe.example.test/api/v3", "ghs_x")));
    for bad in ["ftp://x", "https://u:p@x", "https://x/?q=1", "not a url"] {
        let parsed = serde_json::from_value::<ProvisionedConnection>(
            json!({"provider":"github","token":"ghs_x","api_url":bad}),
        );
        assert!(parsed.is_err(), "{bad}");
    }
}
