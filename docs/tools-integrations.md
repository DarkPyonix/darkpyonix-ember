# Provision Tools integrations

Place `integration-connections.json` in the ember-server data directory. On Unix, set file mode to
`0600`. On Windows, restrict its ACL to the account running ember-server and administrators.
The file holds provider credentials. When rotating a token, replace it in this file and restart
ember-server. Keep using the same alias so the existing Tools row can find the new credential.

The file maps an alias to each connection. An alias starts with a lowercase ASCII letter or digit.
It can contain lowercase ASCII letters, digits, hyphens, or underscores and is at most 64 characters.

# 도구 연동 설정

ember-server 데이터 디렉터리에 `integration-connections.json` 을 둡니다. Unix에서는 파일
권한을 `0600` 으로 설정합니다. Windows에서는 ember-server 실행 계정과 관리자만 접근할 수
있도록 ACL을 제한합니다. 이 파일에는 서비스 인증 정보가 들어 있습니다. 토큰을 교체할 때는
이 파일에 새 토큰을 저장하고 ember-server를 재시작합니다. 기존 도구 항목이 새 인증 정보를
찾을 수 있도록 같은 별칭을 사용합니다.

파일의 각 별칭은 연동 하나를 가리킵니다. 별칭은 ASCII 소문자 또는 숫자로 시작합니다.
ASCII 소문자, 숫자, 하이픈, 밑줄을 포함할 수 있으며 길이는 최대 64자입니다.

```json
{
  "work-calendar": {
    "provider": "calendar",
    "refresh": {
      "client_id": "REPLACE_WITH_OAUTH_CLIENT_ID",
      "client_secret": "REPLACE_WITH_OAUTH_CLIENT_SECRET",
      "refresh_token": "REPLACE_WITH_REFRESH_TOKEN"
    },
    "calendar_id": "primary",
    "time_zone": "Asia/Seoul"
  },
  "team-slack": {
    "provider": "slack",
    "token": "REPLACE_WITH_SLACK_TOKEN",
    "channels": ["#ember-dev", "#alerts"],
    "approvals": {
      "app_token": "REPLACE_WITH_SLACK_APP_LEVEL_TOKEN",
      "channel": "C0123456789",
      "approvers": ["U0123456789"]
    }
  },
  "team-discord": {
    "provider": "discord",
    "token": "REPLACE_WITH_DISCORD_BOT_TOKEN",
    "guild_id": "123456789012345678",
    "channel_ids": ["123456789012345679"]
  },
  "reports-gmail": {
    "provider": "gmail",
    "refresh": {
      "client_id": "REPLACE_WITH_OAUTH_CLIENT_ID",
      "client_secret": "REPLACE_WITH_OAUTH_CLIENT_SECRET",
      "refresh_token": "REPLACE_WITH_REFRESH_TOKEN"
    },
    "weekly_summary": {
      "to": "reports@example.com",
      "weekday": "mon",
      "hour": 9
    }
  }
}
```

## Providers

### Connect a Google account

A Google access token lasts about an hour, so a Calendar or Gmail connection holds a refresh token
and ember-server renews the access token itself.

1. In the [Google Cloud console](https://console.cloud.google.com/), create a project, enable the
   Google Calendar API or the Gmail API, and set up the OAuth consent screen. Set its publishing
   status to "In production": while it is "Testing", Google ends each refresh token after 7 days.
2. Create an OAuth client of the type "Web application" with the redirect URI
   `https://developers.google.com/oauthplayground`.
3. In the [OAuth 2.0 Playground](https://developers.google.com/oauthplayground), open the settings,
   choose "Use your own OAuth credentials" and enter that client. Authorize the scopes of the
   provider below, then exchange the code for tokens.
4. Put the client ID, the client secret and the refresh token in `refresh`, and restart ember-server.

The card shows "다시 연결 필요" when Google refuses the refresh token. Google ends one when the owner
withdraws the access, after six months without use, and, with a Gmail scope, when the account's
password changes. Repeat steps 3 and 4 then. [Google refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)

### Tools for agents

Each registered connection gives agents its tools. An agent cannot use them until the owner allows
the integration for a project, an agent or a session in the Tools screen; the default is closed.

| Provider | Reads | Writes | Permission |
| --- | --- | --- | --- |
| Calendar | events of the calendar | adds an event, inviting nobody | `calendar.events` |
| Slack | public channels, a channel's messages | sends a message | `channels:read`, `channels:history`, `chat:write` |
| Discord | text channels of the server, a channel's messages | sends a message | View Channels, Read Message History, Send Messages, and the Message Content intent |
| Gmail | a mail search, one mail's plain text | sends a mail to one address | `gmail.readonly`, `gmail.send` |

A Google permission in this table is the scope `https://www.googleapis.com/auth/` followed by that
name. The card alone needs less, as below.

### Scopes and card data

- Calendar uses a Google refresh token with the scope `https://www.googleapis.com/auth/calendar.events.readonly`.
  Set `calendar_id` to a calendar the token can read and `time_zone` to an IANA time zone. The
  card reports timed meetings and Google Focus time blocks within today's local date. [Google Calendar Events list](https://developers.google.com/workspace/calendar/api/v3/reference/events/list)
- Slack uses a workspace bot or user token. The card checks the workspace via `auth.test` and
  shows the optional channel names from the connection settings. [Slack auth.test](https://docs.slack.dev/reference/methods/auth.test/)
  The optional `approvals` posts approval requests to `channel` (an ID) and takes answers from the
  member IDs in `approvers`. It needs Socket Mode, Interactivity and an app-level token with
  `connections:write`, and a Slack app of its own.
- Discord uses a bot token. Invite the bot to the configured guild. The card shows that guild and
  resolves the optional channel IDs against its live channel list. [Discord Guild API](https://docs.discord.com/developers/resources/guild)
- Gmail uses a Google refresh token with the scope `https://www.googleapis.com/auth/gmail.metadata` to read
  the connected account's address. [Gmail users.getProfile](https://developers.google.com/workspace/gmail/api/reference/rest/v1/users/getProfile)
  The optional `weekly_summary` sends the last 7 days' token usage to `to` every `weekday` (`mon`
  to `sun`) at `hour` (0 to 23), once the Gmail connection is registered in Tools. The day, the
  hour and the week follow the owner's time zone preference, and the mail is written in the
  owner's language preference (Korean or English). It
  needs the `https://www.googleapis.com/auth/gmail.send` scope as well. The card shows the
  schedule, the last successful send and the latest failure. Ember records each attempt without
  the recipient or the message. [Gmail users.messages.send](https://developers.google.com/workspace/gmail/api/reference/rest/v1/users.messages/send)

The owner registers the connection through `POST /api/tools/integrations`. For example, send the
following body to register `work-calendar`. The server includes the new row and its metrics path in
`GET /api/tools`. GitHub already has an entry backed by the server's existing GitHub integration.
The app does the same in 도구, 연동 추가. The [guide](https://darkpyonix.dev/darkpyonix-ember/en/integrations.html)
walks through Gmail, Slack and Discord. No provider has been tried with a real account yet.

## 서비스별 설정

### Google 계정 연결

Google 액세스 토큰은 약 한 시간 뒤에 끝납니다. 그래서 Calendar와 Gmail 연동에는 갱신 토큰을 적고,
액세스 토큰은 ember-server가 스스로 갱신합니다.

1. [Google Cloud 콘솔](https://console.cloud.google.com/)에서 프로젝트를 만들고 Google Calendar API
   또는 Gmail API를 켠 다음 OAuth 동의 화면을 설정합니다. 게시 상태는 "In production"으로 둡니다.
   "Testing"이면 갱신 토큰이 7일 뒤에 끝납니다.
2. "Web application" 유형의 OAuth 클라이언트를 만들고 리디렉션 URI에
   `https://developers.google.com/oauthplayground` 를 적습니다.
3. [OAuth 2.0 Playground](https://developers.google.com/oauthplayground)의 설정에서 "Use your own OAuth
   credentials"를 고르고 이 클라이언트를 입력합니다. 아래 서비스별 범위를 승인한 다음 코드를
   토큰으로 교환합니다.
4. 클라이언트 ID, 클라이언트 보안 비밀, 갱신 토큰을 `refresh` 에 적고 ember-server를 재시작합니다.

Google이 갱신 토큰을 거절하면 카드에 "다시 연결 필요"가 표시됩니다. 소유자가 접근을 취소하거나, 여섯
달 동안 쓰지 않거나, Gmail 범위가 있는 계정의 비밀번호를 바꾸면 갱신 토큰이 끝납니다. 이때는 3번과
4번을 다시 합니다. [Google 갱신 토큰 만료](https://developers.google.com/identity/protocols/oauth2#expiration)

### 에이전트가 쓰는 도구

등록한 연동은 에이전트에게 도구를 제공합니다. 소유자가 도구 화면에서 프로젝트, 에이전트, 세션 가운데
하나에 허용해야 에이전트가 쓸 수 있습니다. 기본값은 차단입니다.

| 서비스 | 읽기 | 쓰기 | 권한 |
| --- | --- | --- | --- |
| Calendar | 캘린더의 일정 | 일정 추가 (아무도 초대하지 않음) | `calendar.events` |
| Slack | 공개 채널, 채널의 메시지 | 메시지 보내기 | `channels:read`, `channels:history`, `chat:write` |
| Discord | 서버의 텍스트 채널, 채널의 메시지 | 메시지 보내기 | View Channels, Read Message History, Send Messages, Message Content 인텐트 |
| Gmail | 메일 검색, 메일 한 통의 본문 텍스트 | 주소 하나로 메일 보내기 | `gmail.readonly`, `gmail.send` |

표에 있는 Google 권한은 `https://www.googleapis.com/auth/` 뒤에 그 이름을 붙인 범위입니다. 카드만 쓸
때는 아래의 더 좁은 범위로 충분합니다.

### 범위와 카드 정보

- Calendar는 `https://www.googleapis.com/auth/calendar.events.readonly` 범위가 있는 Google
  갱신 토큰을 사용합니다. `calendar_id` 에 토큰으로 읽을 수 있는 캘린더를 지정하고,
  `time_zone` 에 IANA 시간대를 지정합니다. 카드는 현지 시각 기준 오늘의 시간 지정 회의와
  Google 집중 시간 일정을 표시합니다. [Google Calendar Events list](https://developers.google.com/workspace/calendar/api/v3/reference/events/list)
- Slack은 워크스페이스의 봇 또는 사용자 토큰을 사용합니다. 카드는 `auth.test` 로
  워크스페이스를 확인하고, 연동 설정에 채널 이름을 지정한 경우 함께 표시합니다. [Slack auth.test](https://docs.slack.dev/reference/methods/auth.test/)
  `approvals` 를 지정하면 승인 요청을 `channel` (채널 ID)에 올리고 `approvers` 에 적은 멤버 ID의 답만
  받습니다. Socket Mode와 Interactivity, `connections:write` 권한의 앱 수준 토큰, 전용 Slack 앱이
  필요합니다.
- Discord는 봇 토큰을 사용합니다. 설정한 서버에 봇을 초대합니다. 카드는 해당 서버를 표시하고,
  채널 ID를 지정한 경우 현재 채널 목록에서 이름을 확인합니다. [Discord Guild API](https://docs.discord.com/developers/resources/guild)
- Gmail은 `https://www.googleapis.com/auth/gmail.metadata` 범위가 있는 Google 갱신 토큰으로
  연결된 계정의 이메일 주소를 읽습니다. [Gmail users.getProfile](https://developers.google.com/workspace/gmail/api/reference/rest/v1/users/getProfile)
  `weekly_summary` 를 지정하고 도구에 Gmail 연동을 등록하면, 매주 `weekday` (`mon` ~ `sun`)
  `hour` 시 (0 ~ 23) 에 지난 7일의 토큰 사용량을 `to` 로 보냅니다. 요일, 시각, 집계 기간은 소유자의
  시간대 설정을 따르고, 메일은 소유자의 언어 설정 (한국어 또는 영어) 으로 작성됩니다. 이때
  `https://www.googleapis.com/auth/gmail.send` 범위도 필요합니다. 카드는 발송 일정, 마지막 발송
  성공 시각, 최근 실패를 표시합니다. Ember는 받는 사람과 메일 내용을 빼고 발송 시도만 기록합니다. [Gmail users.messages.send](https://developers.google.com/workspace/gmail/api/reference/rest/v1/users.messages/send)

소유자는 `POST /api/tools/integrations` 로 연동을 등록합니다. 아래 요청 본문은
`work-calendar` 를 등록하는 예입니다. 새 항목과 지표 조회 경로는 `GET /api/tools` 에
표시됩니다. GitHub 항목에는 서버의 기존 GitHub 연동을 사용합니다. 앱의 도구 화면에서
연동 추가로도 등록할 수 있습니다. Gmail, Slack, Discord를 연결하는 순서는
[가이드](https://darkpyonix.dev/darkpyonix-ember/ko/integrations.html)에 있습니다. 아직 어느 서비스도 실제 계정으로는
확인하지 않았습니다.

```json
{
  "id": "work-calendar",
  "name": "Work calendar",
  "provider": "calendar",
  "connection": "work-calendar"
}
```
