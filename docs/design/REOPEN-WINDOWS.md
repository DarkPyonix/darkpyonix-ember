# Windows that open again (SPEC FR-P8 (3))

Status: **written, not compiled.** Each cell below names the test that covers it, or says that it has
none. A change to the reopen starts here: a new state gets its row and its test first.

There are two questions. Does the window stay in the record when Ember ends? Does the next start open
it, whatever state the server and the computer are in? The tests without a file name are in
`ember-units/ember-client/tests/fr_p8_reopen_table.rs`.

## 1. How Ember ended

| End | Ember editor | VS Code | JetBrains Gateway | Web screen |
|---|---|---|---|---|
| The user closed the window | Forgotten: `fr_p8_windows_open_writes_user_close_removes_and_exit_keeps` | Forgotten by its helper, also after Ember ended: `fr_p8_windows_a_window_left_open_is_not_opened_twice` | Ember cannot see it. Opened once at the next start: `fr_p8_windows_gateway_reopened_once` | Forgotten: `fr_l41_4_one_window_per_screen` (the exit code), `fr_l41_4_the_window_is_recorded_as_web` |
| Ember quit | Kept: `fr_p8_windows_open_writes_user_close_removes_and_exit_keeps` | Kept, and the window ends once its text is kept: `fr_p8_windows_a_window_ends_with_the_app_once_its_text_is_kept` | Kept: recorded at the hand-off only | Kept: `fr_l41_4_the_window_ends_with_the_app` |
| Ember crashed or was killed | Kept, and the next start opens at once: `fr_p8_windows_a_killed_app_is_finished_at_once` | As for a quit. A start at once waits for the old window: `fr_p8_windows_a_start_right_after_a_kill_opens_the_window_again`. A killed helper blocks nothing: `fr_p8_windows_a_window_left_open_is_not_opened_twice` | As for a quit | Kept, and the window ends with the app: `fr_p8_windows_a_killed_app_is_finished_at_once` |
| The computer restarted or the user logged out | As for a kill. No test on a display | As for a kill. No test on a display. Open: whether a desktop that asks each window to close at log-out makes it look like the user's close | As for a kill | As for VS Code |
| An update restarted Ember | As for a quit: the update runs the same `app::shutdown`. Seen on macOS (#1567) | As for a quit, then a start at once. Open on Windows: the updater replaces files that the helper uses | As for a quit | As for VS Code |

## 2. What the next start finds

Every test here takes all four kinds of window through the state.

| State at the start | What happens | Test |
|---|---|---|
| Server and computer are up | Each window opens once | `fr_p8_table_server_and_computer_up` |
| The server comes up later, however late | The windows open then | `fr_p8_table_the_server_comes_up_late` |
| The computer comes up later | Its windows wait for it, and a web screen does not | `fr_p8_table_the_computer_comes_up_late` |
| The computer is up, its editor server not yet | The window is asked for again after 5 s, then twice as long each time, at most 60 s apart. It stays recorded, and is told once after 2 minutes | `fr_p8_table_the_editor_server_comes_up_late`, `fr_p8_table_a_listing_without_an_editor_server_is_not_a_refusal` |
| The user opened or closed the window while it waited | The reopen leaves it alone | `fr_p8_table_a_window_the_user_took_over_is_left_alone` |
| One window waits | The others open | `fr_p8_table_a_waiting_window_holds_up_no_other` |
| The session is gone, or the server refuses | Forgotten, said once | `fr_p8_table_what_will_not_open_is_asked_for_once` |
| The token is refused, or this device cannot open it | Kept for the next start | `fr_p8_table_what_will_not_open_is_asked_for_once` |
| The computer was removed | Its windows are forgotten, said once | `fr_p8_table_the_computer_was_removed` |
| Another Ember runs on this data folder | The second opens nothing | `fr_p8_windows_single_instance_lock` in `tests/fr_p8_open_windows.rs` |
| Demo, a phone, the gallery, the VS Code helper | Nothing opens | `fr_p8_windows_android_and_demo_have_an_empty_plan`, `fr_p8_windows_only_the_multi_window_shell_reopens` |

## 3. Left for a display or a second machine

- A real restart on macOS, Windows and Linux with one window of each kind (#1259).
- Windows: a start right after a kill (#1667), and an update with a VS Code window open.
- Linux: a log-out with each desktop's own way to end its windows.
