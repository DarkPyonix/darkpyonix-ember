# TOOLKIT-WORKAROUNDS.md: Ember workarounds for toolkit gaps (#673)

Status: **marker pass done on 2026-11-15, not compiled.** The table is read from the source of
`ember-units/ember-client/src/app/` on branch `feat/673-marker-pass`. Line numbers are that branch's. No row here was
checked on a display. Branch `feat/673-drop-in-pin` then removes the base screens' workarounds
whose fix is in the pin; those rows are in their own table and name functions, not lines.
Branch `feat/673-editor-in-pin` does the same for the editor window, in a table of its own.
The closed-issue pass of 2026-11-22 (#673, not compiled) goes through every marker that cites a
compose-rust issue closed in the current pin; it has a table of its own, and the rows it moved
name functions, not lines. Branch `feat/673-app-todos-and-workarounds` (2026-11-22, #673, not
compiled) then clears the remaining `TODO(#673)` items on the current pin (compose-rust
`a85f02de`, dioxus-compose `3758928b`), removing `DataNamedOverlay` and wiring the remaining
in-pin features in its own table; zero `TODO(#673)` markers remain in `ember-units/ember-client/src/app/`.

Korean follows the English section with the same content.

## English

### Rule

Every Ember workaround for a toolkit bug or gap cites a toolkit issue, and goes once the fix is
in the pinned toolkit, because a workaround without an issue is never removed. The pins are
compose-rust rev `a85f02de` (after tag `v0.0.12`, widgets as call macros) and dioxus-compose
rev `3758928b`. The marker pass and the two branches below read compose-rust `v0.0.11`
(commit `732f69a5`) and dioxus-compose `94ade333`.

A marker has one of five forms, so that one grep finds each group at the next pin:

| Form | Meaning | At the next pin |
|---|---|---|
| `TODO(compose-rust#N)`, `TODO(dioxus-compose#N)` | The toolkit issue is open. | Read the issue state; when it is closed, check the API in the new pin and move the marker. |
| `TODO(compose-rust#N, after v0.0.11)`, `TODO(dioxus-compose#N, after 94ade333)` | The issue was closed after the pin and the API is not in the pinned source. | Confirm the API in the new pin, remove the workaround with a test, or move it to the display list. |
| `TODO(compose-rust#N, in v0.0.11)`, `TODO(dioxus-compose#N, in 94ade333)` | The API is in the pinned source. Removing the workaround changes what is drawn or how input behaves, so it waits for a builder with a display. | Nothing waits for a pin. A builder removes it and checks it on a display. |
| `v0.0.7: #N fixed; workaround kept until checked on a display` | The older wording of the form above (`#N` is a compose-rust issue). | The same as the form above. |
| `TODO(compose-rust, unfiled: <gap>)` | A real gap with no toolkit issue. | File the issue, then replace the marker with its number. |

`TODO(#673)` marks an Ember task where the toolkit already has what is needed and no toolkit
issue applies.

How the state was read: issue states come from the saved issue lists of 2026-11-15, and each
closed issue was then looked up in the pinned source. Dates alone are not used, because
dioxus-compose#256 was closed after the pinned commit while its API is in the pin.

### Counts

| Group | Marker lines |
|---|---|
| Removed in this pass | 2 |
| Closed after the pin (wait for the next pin) | 13 |
| Toolkit issue open | 19 |
| In the pin, waits for a display check (`TODO(..., in ...)`) | 27 |
| In the pin, older wording (`workaround kept until checked on a display`) | 54, plus 3 notes on compose-rust#100 |
| Unfiled toolkit gaps | 4 lines, 3 gaps |
| Ember tasks with no toolkit issue (`TODO(#673)`) | 2 |

The counts above are the marker pass's; `feat/673-drop-in-pin`, `feat/673-editor-in-pin`, the
closed-issue pass, and `feat/673-app-todos-and-workarounds` have not recounted them. Zero
`TODO(#673)` markers remain in `ember-units/ember-client/src/app/`.

The first grep of this pass found 186 lines that name a toolkit issue. The rest of them are
references to a fix that is already in use (for example `compose-rust#372` beside a container
`on_click`) and tests that guard against a removed marker coming back. They need no action.

### Removed in this pass

| Place | Workaround | Toolkit issue | State | What replaced it |
|---|---|---|---|---|
| `src/ui/cr/session.rs` `PaneTerminal` | The terminal pane opened at its top and did not follow new output. | compose-rust#385 | Closed, in the pin since v0.0.5 (`ScrollState::scroll_to`) | The pane's `ScrollColumn` takes `remember_scroll_state()` and `FollowNewest` moves it, as the transcript does. Test `pane_terminal_follows_its_newest_line_with_the_toolkit_scroll_state`. |
| `src/ui/cr/compat.rs` `SplitPane` | A fixed two-column row stood in for a split pane. It had no caller. | compose-rust#27 | Closed, in the pin (`compose_rust::ui::SplitPane`) | The function is gone. Test `no_stand_in_split_pane_is_left`. |
| `src/ui/cr/channel_owner.rs`, `add_computer.rs`, `files.rs`, `project.rs` | A sheet body took a fixed or estimated height, because a node's height could not be capped. | compose-rust#778 | Closed, in v0.0.11 (`Modifier::max_height`) | Each sheet body is a `ScrollColumn` capped with `Modifier::max_height`; `new_project_body_estimate`, `add_body_estimate` and `share_body_estimate` are gone. Tests `fr_l32_1_*` and `fr_l26_1_new_project_body_is_capped_at_the_room`. |
| `src/ui/cr/vcs.rs` (`BranchMenu`, `FilesTreeCapped`) | The branch list took a fixed 300 and the changes tree a fixed height from a row count. | compose-rust#778 | Closed, in v0.0.11 (`Modifier::max_height`) | Both take `Modifier::max_height` (`BRANCH_POP_LIST_MAX_H`, `tree_view_height(cap)`); `branch_pop_list_height` is gone. Tests `fr_l10_4_branch_menu_sizes`, `fr_l19_a_scrolling_tree_shows_whole_rows_at_rest`, `fr_l19_the_commit_box_is_in_the_changes_card_and_the_tree_leaves_it_room`. |
| `src/ui/cr/agents.rs` (`HeadedCard`) | A zero-width spacer stood in as a minimum-height strut in the card header row. | compose-rust#778, #826 | Closed in v0.0.11 (`Modifier::min_height`) | The header row takes `.min_height(CARD_HEAD_CONTENT_MIN_H)` and the strut spacer is gone. Test `fr_l20_a_card_has_a_header_row_with_an_icon_tile_and_a_rule_across_the_card`. |
| `src/ui/cr/vcs.rs` (`CircleIconButton`), `session.rs` (`IdeChevronSized`) | A press area was as large as its row at most; the IDE chevron was 26 by 32. | compose-rust#472 | Closed, in v0.0.11 (`Modifier::min_touch_target`) | Both carry `.min_touch_target(ICON_TOUCH_TARGET)` (44 dp) without growing the node. Tests `fr_l7_ide_chevron_beside_the_default_opens_the_chooser_when_clicked`, `a_fixed_name_sits_on_the_painted_box_and_a_data_name_on_a_matched_button`. |
| `src/ui/vcs.rs`, `src/ui/cr/vcs.rs` (`DiffViewAtWidth`) | The diff line check scrolled with its row. | compose-rust#424 | Closed, in v0.0.11 (`Modifier::sticky`) | The diff line check cell takes `Modifier::sticky()`. Test `fr_l19_hunk_action_sits_in_the_header_row`. |
| `src/ui/cr/components.rs` `OneLineHintField`, `new_session.rs` | Ember drew a long hint as its own one-line label under the field. | compose-rust#786 | Closed, in v0.0.11 (single-line `TextField` keeps its placeholder on one line with an ellipsis) | `OneLineHintField` and `FieldOptions::one_line_hint` are gone; the hint is passed as the field's `placeholder`. Tests `fr_l10_1_one_line_hint_is_the_toolkit_placeholder`, `fr_l10_1_new_session_long_hints_are_the_field_placeholder`. |
| `assets/editor/page.css`, `src/ui/editor_workbench.rs` | `.ed-none` stood in for closed tool windows and conditional children so placeholder comment nodes would not become grid or flex items. | dioxus-compose#266 | Closed, in `94ade333` (comment nodes make no layout box) | `.ed-none` and its four `div { class: "ed-none" }` branches are gone. Test `fr_l31_26_the_status_bar_is_32_high_and_flush_with_the_page_bottom`. |

### Removed on `feat/673-drop-in-pin`, to be confirmed by capture

Branch `feat/673-drop-in-pin` removes the workarounds below. None of it is compiled or seen on a
display yet: one builder run compiles it, runs the tests and takes the captures named in the last
column. A row moves out of this table when its capture is judged.

| Place | Workaround | Toolkit issue | What replaced it | Capture that proves it |
|---|---|---|---|---|
| `src/ui/cr/vcs.rs` (`SectionList`, the sheet rail, `PaneTabSegment`, `CircleIconButton`, 이 덩어리 전체), `agents.rs` (`SectionNav`), `routines.rs` (`GlyphButton`, the phone's 새 루틴, 편집 and 지금 실행 squares, `RunTile`), `new_channel.rs` (`NewChannelButton`) | An invisible `Button` over a painted box carried focus, role and a name from a fixed set. The three `FocusOverlay` functions, `NamedOverlay` and `DisabledOverlay` are gone. | compose-rust#429 (`Modifier::label`, `role`), #372 | The painted box is the control: `components::NamedClickable` (a clickable container with the name, the button role and the shared press values), or `NamedDisabled` for the busy 실행 중 square. Tests: `a_fixed_name_sits_on_the_painted_box_and_a_data_name_on_a_matched_button` (`vcs.rs`), `section_rows_are_the_named_controls_and_data_named_chips_keep_a_matched_button` (`agents.rs`), `a_fixed_name_sits_on_the_painted_box_and_a_routine_name_on_a_matched_button` (`routines.rs`), `fr_l12_new_channel_button_says_why_in_demo_mode` (`new_channel.rs`). | `EMBER_CR_ROUTE=vcs`, `agents`, `routines` and the channel list at 1440 and 390, light and dark: every row, pill and round button looks as before. By hand, with a pointer and a keyboard: a press scales and tints the painted box in its own shape (a 44 dp circle round the 32 dp remote buttons), Tab puts the focus ring on the box, and VoiceOver reads the same names as before. |
| `src/ui/cr/vcs.rs` (`ConflictFileRow`, `BarSelector`, `RemoteMainButton`, the tree's folder and file rows, `HistoryRow`, `PullRequestRow`, the team card's PR pill, `StashPill`), `agents.rs` (`ModelRadio`, `SelectChip`, `MenuPickerPill`), `routines.rs` (`FilterSegButton`, `RoutineRow`) | The same invisible `Button`, `fill_max_size`, for a name built from data. It widened a box that had no width. | compose-rust#431 (`Modifier::match_parent_size`); #425 does not fit (see the unfiled gaps) | One shared clear button, `components::DataNamedOverlay`, with `match_parent_size`: it takes its box's bounds and no more. The names are unchanged. Test `a_data_named_overlay_takes_its_box_and_a_disabled_named_box_has_no_click` (`components.rs`). | The same captures: no row or pill is wider or taller than before, and the team card's PR pill is as wide as its text. By hand: each of these still takes a click over its whole box and reads its name. |
| `src/ui/cr/agents.rs` (`SelectChip`, `MenuPickerPill`), `vcs.rs` (`StashPill`, 이 덩어리 전체) | A chip had a fixed 200 width and the pills a `text_px` estimate (`vcs_pill_width`, at least 64), because the `fill_max_size` button over them or a Box in a Row took the rest of the row. | compose-rust#431, #427 | No width is sent. The box takes the width of its label and its side spaces (14 dp, `VCS_PILL_PAD_X`; 12 dp and the icon in a picker pill). `vcs_pill_width` is gone. Tests `chips_and_picker_pills_send_no_width_of_their_own` (`agents.rs`), `a_small_pill_takes_the_width_of_its_label_and_14_at_each_side` (`vcs.rs`). | `EMBER_CR_ROUTE=agents` (모델 and 프로필 sections) at 1440 and 390: each chip hugs its label and the hint beside it keeps whole lines, not one word per line. `EMBER_CR_ROUTE=vcs` (스태시, 팀, 변경 사항 diff) at 1440 and 390: each pill hugs its label with 14 at each side. Two things to judge: a chip that was 200 wide is now narrower, and a short pill (세션, 적용, 삭제) is narrower than the old 64 minimum. |
| `src/ui/cr/project.rs` (`LeaderOption`) | A ring with a filled centre stood in for a radio button. | compose-rust#545 | `cu::RadioButton(m.leader)` with `ring_color(text_2)`, `dot_color(ink)`, `size(16)` and the member's name as its accessible name. It takes no `on_change`. Test `the_leader_mark_is_the_toolkit_radio_and_the_opened_search_row_asks_for_focus`. | The project settings sheet (리더 section) at 1440 and 390, light and dark: a 16 dp ring in `text-2` with an `ink` dot on the leader, no fill behind the dot. To judge: the ring's width and the dot's size are the design system's (the stand-in drew 1.5 dp and 8 dp), and the radio now takes keyboard focus though a press changes nothing (TODO(#384)). |
| `src/ui/cr/project.rs` (`Grid`, the search row at 900 dp and below) | The search field was not focused when the icon opened it. | compose-rust#410 | The field is bound to a `FocusHandle` (`SearchFieldFocus`, `FieldOptions::focus`, `TextField::focus_handle`) and an effect asks for the focus once the row is composed. Same test. | By hand at 900 dp or below: press the search icon and type at once; the text goes into the field. A capture cannot show it. |
| `src/ui/cr/project.rs` (the settings sheet's computer checks), `routines.rs` (`SegChoices`, `FilterSegButton`), `src/ui/project.rs` (`computer_check_width`) | Chips were cut into lines by an estimated width (`wrap_lines` over `computer_check_width`, `seg_lines` over `seg_width`). | compose-rust#521 | The toolkit's `FlowRow` (`components::ChoiceRow` in the routine form); a segment sends no width and pads its label 12 dp each side. `seg_lines`, `seg_width`, `seg_line_room` and `computer_check_width` are gone. Tests `fr_l25_form_segments_wrap_in_a_flow_row` (`routines.rs`), `the_settings_sheet_wraps_its_computer_checks_in_a_flow_row` (`project.rs`). | The routine form (새 루틴) at 390 and 1440 and the project settings sheet (컴퓨터) at 390 and 1440: at 390 the 프로젝트 segments take two or more lines with every option in view, 8 apart both ways, no segment squeezed or clipped; at 1440 one line. A segment shorter than 44 dp is narrower than before. |
| `src/ui/cr/home.rs` (`TokenTrendTile`), `src/ui/usage.rs` | No day of the usage chart was selectable. | compose-rust#417 | The plot's box takes `on_pointer` (press, move, leave, cancel); `usage::trend_day_at` picks the day and the line under the plot reads `usage::trend_day_line`. SPEC FR-L23.1. Tests `fr_l23_1_the_trend_plot_names_the_day_under_the_pointer`, `fr_l23_1_the_trend_plot_takes_the_pointer_and_reads_the_day_under_it`. | The home dashboard at 1440 and 390 looks as before with no pointer over the plot. By hand with a pointer: moving over a bar changes the line under the plot to that day's date and tokens, leaving restores the total, and the wheel still scrolls the page over the plot. |
| `src/ui/files.rs` (`FILE_PICKER_AVAILABLE`), `src/ui/cr/files.rs` (the tray's 파일 고르기) | `FILE_PICKER_AVAILABLE` was false and the button said the file step is not ready. | compose-rust#483 | The constant is true on macOS, the one platform with a dialog in the pin. The button opens `FileDialog::open_files()`; `files::pick_outcome` turns the answer into the send sheet's draft, nothing, or the not-ready notice. Tests `fr_l27_5_the_file_picker_follows_the_platform_and_its_answer_fills_the_draft`, `fr_l27_5_the_tray_button_opens_the_platform_file_dialog`. | The 파일 screen outside the demo on macOS at 1440: 파일 고르기 is enabled and the not-ready line under it is gone. By hand: the button opens the system panel, choosing two files opens the send sheet listing them, and Cancel changes nothing. Not verified on Windows or Linux, where the button stays off. |
| `src/ui/cr/components.rs` (`font_refs`), `theme.rs` | An unused font stack of system faces stood by "until the fonts are bundled". | compose-rust#374, Ember #216 | Nothing: the theme already carries the bundled Inter, Pretendard and JetBrains Mono stacks (`ui::fonts::app_theme`). `font_refs` and its notes are gone. Test `the_font_stack_is_the_themes_and_no_screen_helper_names_one`. | None needed: nothing drawn changes. Any existing capture confirms the faces. |
| `src/ui/cr/project.rs` (`ProjectBoxView`) | The team area was a box rounded at all four corners over the card's bottom. | compose-rust#392 | `corner_radii([0, 0, 24, 24])`: square under the rule, the card's radius at the bottom. Test `the_team_area_is_square_under_the_rule_and_round_at_the_cards_bottom`. | The project list at 1440 and 390, light and dark: the `surface-2` team area meets the rule with square corners and follows the card's bottom corners with no `surface` sliver showing inside the border. |
| `src/ui/cr/project.rs` (`ListActions`, the search button at 900 dp and below) | The button took a toolkit glyph, with no name and no open state. | compose-rust#428, #429 | Ember's search SVG in the 40 px ring, named 팀원 검색 열기 (`a11y::OPEN_MEMBER_SEARCH`) with `Modifier::expanded`. Test `fr_l26_the_header_search_button_is_named_and_says_whether_its_row_is_open`. | The project list at 900 and 390: a 40 px ring with the 1.5 px line search glyph at 18 px in `text-2`, the same size and place as the other header buttons. By hand: VoiceOver reads 팀원 검색 열기 and whether it is expanded. |

### Removed on `feat/673-editor-in-pin`, to be confirmed by capture

Branch `feat/673-editor-in-pin` removes the editor window's workarounds below. None of it is
compiled or seen on a display yet, for the same reason as the table above.

| Place | Workaround | Toolkit issue | What replaced it | Capture or hand check that proves it |
|---|---|---|---|---|
| `src/ui/editor_scm.rs` (`diff_editor_view::diff_editor`), `src/ui/editor.rs` (`diff_line_tints`, `with_diff_line_tints`) | A change in the editable diff showed as gutter bars only. | compose-rust#542 | Each run of added or changed lines gets a `Decoration::line_background` in `DiffAdded` or `DiffModified`, after the document's own decorations; a removed line keeps its gutter dot. Tests `fr_l31_10_added_and_changed_lines_are_tinted_in_runs` (`editor.rs`), `fr_l31_10_the_editable_diff_sends_the_line_tints` (`editor_scm.rs`). | The editor window with a changed file's working diff open, light and dark: added lines tinted green, changed lines in the modified role, the full width and past each line's end, the gutter bars as before. By hand with the keyboard: type on a tinted line and the tint follows it. |
| `src/ui/editor_scm.rs` (`base_rows`, `diff_view_zones`, `editable_body`, `diff_editor_view::diff_editor`) | Removed base lines were a red rule over the next row and a hover list, because the editor had no blank rows opposite them. | compose-rust#543 | The editor gets a `view_zones` zone after the line above each removed run, as many rows high as lines were removed, and the base side draws each removed line as a red row of its own (`BaseRow::Removed`). Lines removed above the first line keep the rule: no zone can precede line 0 (unfiled gap below). Test `fr_l31_10_removed_lines_take_rows_opposite_view_zones`, `fr_l31_10_the_editable_diff_sends_zones_and_follows_the_pixel_scroll`. | The editor window with a working diff that removes lines in the middle and at the end, light and dark: each removed line is a red row on the left with a blank row of the same height on the right, and the rows below stay level on both sides. By hand with the keyboard: the caret passes over the blank rows. |
| `src/ui/editor_scm.rs` (`DiffScroll`, `ScmState::diff_scroll`, `set_diff_scroll`, `set_diff_row_px`) | The base side followed the editor's first visible line (`on_visible_range_change`, `set_diff_lines`), so it jumped by whole lines. | compose-rust#544 | `on_code_scrolled` and `on_code_metrics` give the offset and the row height in physical pixels; their ratio is the rows above the top with a fraction, and the base side draws from that row shifted up by the fraction of its own `--code-lh`. `diff_lines` and `set_diff_lines` are gone. `set_scroll_offset` is not used: the base side has no scroll of its own. Tests `fr_l31_10_the_base_side_follows_the_editor_by_pixels`, `fr_l31_10_reading_the_same_diff_again_keeps_it_editable` (updated), and the wiring test above. | By hand with a trackpad or wheel over the editor in a long working diff, at scale 1 and 2: the base rows move smoothly with the editor's and stay level with them, mid-line too. |
| `src/ui/editor_language.rs` (`popup_style`, `view::set_caret_rect`, `view::overlay`), `src/ui/editor_workbench.rs` (`editor_pane`) | A list was a sheet over the window, not a popup at the caret. | compose-rust#553 | The editor's `on_caret_rect` is kept and a list opens 2 px under the caret, inside the window; before the first report it is the sheet. Left: the parameter hint stays at the bottom of the editor area (`TODO(#673)`, it sits in `.ed-main`, whose place the page does not know, and #800 moved it off a window-fixed box). Tests `fr_l31_13_a_list_opens_under_the_caret`, `fr_l31_13_the_code_editor_takes_keys_pointer_and_caret`. | `EMBER_EDITOR_LANG_SHEET=completion` and `actions` with the caret mid-file and near the right and bottom edges, light and dark: the list sits under the caret line and stays inside the window. By hand with the keyboard: Ctrl+Space after moving the caret opens the list at the new place. |
| `src/ui/editor_language.rs` (`code_key_action`, `view::code_key`), `src/ui/editor_workbench.rs` (`editor_pane`, the 코드 menu comment) | The language chords reached the page only when the focused code did not keep the key; the menu note said the menu was there for that. | compose-rust#554 | `on_key_preview` runs `code_key_action` (F2 and F12 by name, the rest by the DOM key string) and consumes a chord; Escape there closes the parameter hint. The menu keeps the commands, as Code-OSS's does. Left: a list still takes the focus and is filtered in its own field (`TODO(#673)`). Test `fr_l31_13_the_focused_code_offers_the_chords` and the wiring test. | By hand with the keyboard, the caret in the code: F12, Shift+F12, F2, Ctrl+Space, Ctrl+Shift+Space and Cmd/Ctrl+. each open their feature once (not twice) and insert nothing; ordinary typing is unchanged. |
| `src/ui/editor_language.rs` (`pointer_definition`, `view::code_pointer`), `src/ui/editor_workbench.rs` (`editor_pane`) | No Cmd or Ctrl click to a definition. | compose-rust#555 | `pointer_kinds: DOWN` and `on_code_pointer`: a primary press with Cmd on macOS or Ctrl elsewhere, over a character, asks for `Definition` there and is consumed, so the caret stays. Test `fr_l31_13_cmd_or_ctrl_click_goes_to_the_definition`. | By hand with a pointer on macOS: Cmd+click on a name in a file with a language extension jumps to its definition; a plain click and a drag select as before; Ctrl+click opens no definition. |
| `src/ui/editor.rs` (`DoubleClick`, `DOUBLE_CLICK_MS`), `src/ui/editor_workbench.rs` (`DOUBLE_CLICK`, the tree row's and the tab's `onclick`) | Two clicks on one tab or tree row within 500 ms stood in for a double-click. | compose-rust#417; dioxus-compose `f0e5b9f5` sends `dblclick` on an `Up` with `click_count == 2` (`dom/pointer.rs`) | The rows' and tabs' own `ondoubleclick` keeps the preview; `onclick` only opens or activates. The struct, the constant, the thread-local and test `fr_l31_tabs_two_clicks_on_one_target_within_500_ms_are_a_double_click` (`tests/editor.rs`) are gone. Test `fr_l31_5_double_click_and_right_click_are_the_real_events` (`editor_workbench_glue_tests.rs`). | By hand with a pointer in the editor window: a single click on a file opens an italic preview tab, a double-click on the row or the tab makes it permanent, two slow clicks do not; a double-click on a terminal tab starts its rename. |
| `src/ui/editor_tree_menu.rs` (`PLUS_MENU_HOLDS_SELECTION`, `SELECTION_HEADING`, `TreeMenuEntry::Heading`), `src/ui/editor_workbench.rs` (the heading arm) | The header "+" menu carried a "선택한 항목" section with the context menu's items. | compose-rust#417; dioxus-compose `f0e5b9f5` sends `contextmenu` | The "+" menu is 새 파일 and 새 폴더 only; the row's `oncontextmenu` opens the context menu at the pointer. Shift+F10 and the context-menu key stay: they are Code-OSS's keyboard route, not a stand-in. Test `design_rule1_plus_menu_is_new_file_and_folder_only` (replaces `design_rule1_plus_menu_is_new_file_and_folder_then_the_stand_in_section`). Left: the ⋯ menu's current-tab group, where Shift+F10 on the tab strip leads (`TODO(#673)`: open the tab's own menu at the tab from the keyboard). | The project window's "+" menu at 1440, light and dark: two items. By hand with a pointer: right-click a tree row and a tab, each menu opens at the pointer with its items; right-click on the scrim closes it. By hand with the keyboard: Shift+F10 on a tree row opens the context menu. |

### Closed-issue pass (2026-11-22), to be confirmed by capture

The issue states were checked on 2026-11-22 and each feature was read in compose-rust
`a85f02de`. One workaround goes. The card and inset panel padding was replaced too and put
back: with `padding_xy` the first hatched bar of the home 비용과 토큰 추이 card at 1440 lost its
left edge (a 1 px column at the card's content edge, grey before and white after), so it is in
the display-check table. The other closed issues are reworded where they are listed below
(waits for a display check, unfiled gaps). compose-rust#817 (dashed border) was already in use
(`project.rs`, `add_computer_chip_frame`), so its open row is gone. Test
`no_todo_cites_a_toolkit_issue_that_is_closed_in_the_pin` (`components.rs`) keeps
`TODO(compose-rust#N)` for compose-rust #389, #521, #546, #771, #778, #826 and #831 out of the
files that carried them.

| Place | Workaround | Toolkit issue | What replaced it | Capture or hand check that proves it |
|---|---|---|---|---|
| `src/ui/cr/channel_owner.rs` (`InviteSection`), `components.rs` (`FieldOptions`, `FieldNode`) | The invite link sat in an ordinary field: typing changed what was drawn, never the link. | compose-rust#826 | `FieldOptions::read_only` sends `TextField`'s `read_only`, and the link field sets it. Tests `fr_t14_a_read_only_field_is_the_toolkits_read_only_text_field` (`components.rs`), `fr_t14_the_invite_link_field_is_read_only` (`channel_owner.rs`). | By hand in a channel's 멤버/게스트 sheet with a server, after 초대 만들기: the link looks as before, can be selected and copied with Cmd+C, and typing changes nothing. VoiceOver reads it as not editable. |

### Removed on `feat/673-app-todos-and-workarounds`, to be confirmed by capture

Branch `feat/673-app-todos-and-workarounds` (2026-11-22, against compose-rust `a85f02de` and
dioxus-compose `3758928b`) removes the workarounds and completes the `#673` items below. None of
it is compiled or seen on a display yet. Zero `TODO(#673)` markers remain in `ember-units/ember-client/src/app/`:
items kept intentionally (`PaneTerminal`, `EmberField` / `BareField`, `model_popover`,
`CHIP_WRAP_WIDTH`, `PaneLayout::Two`) carry factual comments explaining their layout invariants.

| Place | Workaround | Toolkit issue | What replaced it | Capture or hand check that proves it |
|---|---|---|---|---|
| `src/ui/cr/components.rs` (`DataNamedOverlay`, `NamedClickable`, `NamedClickableOn`, `NamedDisabled`), `agents.rs`, `routines.rs`, `vcs.rs` | A clear `Button` (`DataNamedOverlay`) sat over painted boxes whose accessible name was built from data. | compose-rust#831 (`Modifier::label(&str)`) | Widened `NamedClickable`, `NamedClickableOn` and `NamedDisabled` to `label: &str`, migrated all 14 callers in `agents.rs`, `routines.rs` and `vcs.rs`, and deleted `DataNamedOverlay`. Updated `a_data_named_overlay_takes_its_box_and_a_disabled_named_box_has_no_click` (`components.rs`) and screen tests in `vcs.rs`, `agents.rs` and `routines.rs` to assert no `DataNamedOverlay` remains. | `EMBER_CR_ROUTE=vcs`, `agents` and `routines` at 1440 and 390, light and dark: every row, chip, radio and pill keeps its size and press shape. By hand with a pointer, keyboard and VoiceOver: the painted box itself takes clicks, focus ring and the data-built name. |
| `src/ui/cr/compat.rs` (`CodeText`) | Long monospace lines wrapped instead of scrolling horizontally. | Ember #673 (toolkit `ScrollRow`) | Wrapped the monospace `Text!` in toolkit `ScrollRow`. Test `code_text_scrolls_horizontally_in_a_scroll_row`. | By hand on a screen using `CodeText` with a line wider than the viewport: the line stays unwrapped and scrolls horizontally inside the container. |
| `src/ui/cr/files.rs` (`ShareSheet`) | `SHARE_SHEET_PICKS_FILES = false` disabled the share sheet's file card picker. | compose-rust#483, Ember #673 | Deleted `SHARE_SHEET_PICKS_FILES` and wired the share sheet's file card to open `FileDialog::open_files()` on macOS when `FILE_PICKER_AVAILABLE` is true. Test `fr_l27_7_share_sheet_file_card_opens_file_dialog_when_available`. | On macOS outside demo mode, open the share sheet and click the file card: the system file panel opens and chosen files fill the draft. |
| `src/ui/editor_workbench.rs` (tab strip `Shift+F10` / `ContextMenu`, `⋯` menu) | `Shift+F10` on the tab strip routed through a redundant current-tab group in the `⋯` menu. | Ember #673 | `Shift+F10` and the `ContextMenu` key open the tab's own context menu directly for the current tab, and the redundant current-tab group is removed from the `⋯` menu. Test `fr_l31_5_tab_strip_keyboard_menu_opens_tab_context_menu_and_main_menu_omits_tab_group`. | By hand with the keyboard in the editor window: focus a tab, press `Shift+F10` (or the context menu key), and the tab's own menu opens; open the `⋯` menu and confirm the current-tab group is gone. |
| `src/ui/editor_workbench.rs` (`terminal_body`), `src/terminal_input.rs` | A paste chord in the editor terminal showed `PASTE_UNAVAILABLE` instead of reading the clipboard. | compose-rust#546 (`compose_rust::clipboard::read_text`) | Wired the paste chord to `compose_rust::clipboard::read_text` with `plan_paste` and an inline `role: "alertdialog"` multi-line confirmation bar (`붙여넣기`, `한 줄로 붙여넣기`, `취소`), removing `PASTE_UNAVAILABLE`; the chord follows `terminal.integrated.enableMultiLinePasteWarning` (old booleans included). Tests `fr_l31_21_the_setting_reads_strings_and_old_booleans`, `fr_l31_21_single_line_pastes_immediately_and_multiline_confirms`, `fr_l31_21_pending_paste_state_transitions`, `fr_l31_21_editor_terminal_paste_chord_reads_clipboard_and_confirms_multiline`. | By hand in the editor terminal: paste a single line (sent immediately), then paste multi-line text (confirmation bar opens; test `붙여넣기`, `한 줄로 붙여넣기` and `취소`). |
| `src/ui/editor_language.rs` (completion/code-action overlay, parameter hint) | Completion and code-action lists stole focus from the code editor, and the parameter hint stayed pinned to the bottom of `.ed-main`. | compose-rust#553, #554, Ember #673 | Routed `ArrowUp`, `ArrowDown`, `Enter`, `Tab` and `Escape` from `on_key_preview` to the completion or code-action list while keeping focus in the code editor, and anchored the parameter hint above the caret when `caret_rect` is known (falling back to the bottom of `.ed-main`). Tests `fr_l31_13_on_key_preview_routes_list_navigation_accept_and_escape`, `fr_l31_13_parameter_hint_anchors_above_caret_with_bottom_fallback`. | By hand in the editor window: open completion or code actions, move with arrows and accept with `Enter`/`Tab` or close with `Escape` without losing editor focus; trigger parameter hints and confirm the popup sits above the caret. |

### Removed on `feat/1201-cr-workarounds`, to be confirmed by capture

Branch `feat/1201-cr-workarounds` (#1201, 2026-11-29, against compose-rust `9171cd5c` and
dioxus-compose `a40d3a70`) removes every workaround in `ui/cr` whose toolkit fix is in the pin,
under the owner rule "No legacy or interim code". None of it is compiled or seen on a display
yet. The guard test `no_workaround_waits_in_ui_cr_for_a_toolkit_fix_that_is_in_the_pin` keeps it so.

| Place | What it was | Toolkit issue | Now |
|---|---|---|---|
| `channels.rs` (`InputBar`), `conversation.rs`, `session.rs` (`PaneComposer`), `channel_owner.rs`, `home.rs` (model search) | A sent or reset field was cleared by drawing a fresh one under a new key or generation. | compose-rust#1075 | Cleared in place through `TextFieldHandle::set_text` (`FieldOptions::text_handle`). |
| `home.rs` (composer), `new_session.rs` (folder), `project.rs` (새 프로젝트 fields) | A suggestion or a remembered folder showed as the placeholder; a restacked field lost its text. | compose-rust#374, #1075 | The text is in the field (`text`, `set_text`); a suggestion chip fills and focuses it. |
| `channels.rs` (`InputBar`) | No `--shadow-lg` on the pill. | compose-rust#375 | `with_shadows(.., shadow_lg())`. |
| `project.rs` (`ListActions`) | No `/` key hint in the header search. | none (mockup detail) | `SearchFieldKbd`, the `.kbd` cap. |
| `components.rs` (`NameThenPill*`) | The row measured the room, the name and the pill. | compose-rust#981 | `Modifier::weight_unfilled`. |
| `components.rs` (`EmberCardSized`, `InsetPanelSized`) | Uniform padding plus 4 dp side spacers. | compose-rust#982 | `Modifier::padding_xy`. |
| `components.rs` (`IconButton`) | A toolkit glyph button with no name. | compose-rust#372, #425 | A named clickable circle with the mockup SVG. |
| `theme.rs`, every token-radius rectangle | Corners were plain arcs. | compose-rust#294 | `Squircle::squircle` (`corner_curve(0.6)`). |
| `theme.rs` (`PRESS_*`) | A `TODO(GAPS)` said the press scale was missing. | none | The toolkit press feedback already runs the mockup's press. |
| `shell.rs` (`BottomBar`) | No safe-area inset and no glass. | compose-rust#300 | The bottom safe area from `WindowSize::safe_area`; `Modifier::backdrop` on iOS. |
| `home.rs` (small tiles) | `ROW_TILE_H` copied the success tile's height. | compose-rust#389 | `EqualRow` (`intrinsic_size`). |
| `home.rs` (status blocks) | Stripes on a canvas 8 dp short of the estimated width. | compose-rust#388 | `DrawList::view_box` scaled to the block. |
| `session.rs` (`PaneTerminal`) | Terminal rows not selectable as one. | compose-rust#5 | `SelectionContainer`. |
| `home.rs`, `files.rs`, `project.rs`, `session.rs`, `characters_screen.rs`, `conversation.rs` | `EMBER_CR_SCROLL` left blocks out; the transcript was cut to a tail. | compose-rust#385 | `ScrollState::scroll_to` from the same variables; the whole transcript scrolls and follows the newest. |
| `routines.rs` (filter row) | A note waited for a capture. | compose-rust#328, #427 | Nothing to change: `.seg.scrollx` is a sideways scroll in the mockup. |
| `components.rs` (`SHEET_BODY_UNKNOWN_H`) | A note waited for a capture. | compose-rust#467, #479 | Nothing to change: it covers the one composition before the first size report. |
| `files.rs`, `src/ui/files.rs`, `src/ui/vcs.rs` | `#166` notes; a macOS-only picker; no file drop. | compose-rust#372, #483, #485 | Tiles and rows are clickable containers; the picker is offered until the toolkit answers unavailable; a file dropped on a device tile opens the send sheet. |

### Toolkit issue open

| Place | Workaround | Toolkit issue | State | Action when it is fixed |
|---|---|---|---|---|
| `android/MainActivity.kt:6`, `src/android.rs:59`, `src/ui/back.rs:7` | The Android Activity calls Ember's `back` itself. | compose-rust#302 | Removed (#1202) | The shell root takes `BackRequested`; the JNI entry and the Activity's callback are gone. |
| `src/ui/vcs.rs:18`, `src/ui/cr/vcs.rs:2586` | The history is a list with a dot, with no lane graph. | compose-rust#308 | Open | Draw the graph on a `Canvas` with Path commands. |
| `src/ui/cr/vcs.rs:344` `StageCheck` | A painted square lies over an invisible toolkit checkbox; a partial check reports unchecked. | compose-rust#767 | Open | Use the toolkit `Checkbox` with its shape and partial state. |
| `src/ui/cr/components.rs` (`PopoverMenu`), `home.rs` (`mode_menu`) | A popover menu's arrow keys and focus on the selected row work on macOS (checked 2026-11-21, #888), but the row the keys move to shows no mark, and a bottom sheet at 560 and below has no menu keyboard. | compose-rust#810, #940, #941 | Closed, in the pin 519ffede (the renderer marks the row the keys moved to and runs the menu keyboard in a `Sheet`); the Host sends nothing new (2026-11-25, #888) | Check on a display that the mark shows and that the arrows wrap in a phone sheet. Tests `fr_l10_4_the_focused_row_of_a_popover_menu_is_the_current_one_and_can_take_the_mark`, `fr_l10_4_arrow_keys_move_within_a_phone_bottom_sheet_menu`. |
| `src/ui/cr/home.rs` (`model_body`, `ModelRow`) | The Home model picker's search is a plain text field and its rows are list items in a list named 모델, selected on the drawn active row, where the mockup has a combobox, a listbox of options and `aria-activedescendant` ([leader, 2026-11-21], #888). | compose-rust#942 | Open | Make the search a combobox tied to the active option and the rows options when the roles and the relation land. |
| `src/ui/cr/project.rs:457` | The strip's scroll step is taken from the window's width. | compose-rust#818 | Removed (#1314) | The arrows step by `ScrollState::viewport_size`, read at the press. |
| `src/lib.rs:206`, `lib.rs:219`, `src/ide.rs:109`, `ide.rs:167`, `src/ui/coexist.rs:281` | The editor is its own process started with `--editor`. | dioxus-compose#161, dioxus-compose#320 | Removed (#1228). The real gap was a Dioxus tree inside a compose-rust composition, which dioxus-compose FR-55 (`DioxusView`, #320) adds. | Open the editor as a `Window` node on the shell's host and delete `editor_command`. |
| `src/ui/editor_workbench.rs:3086` | Paste and IME composition handlers run in tests but not on screen. | dioxus-compose#205 | Open | Check the terminal's paste and composition on a display, then drop the note. |
| `src/ui/cr/components.rs:857`, `conversation.rs:150`, `home.rs:1327`, `home.rs:1480`, `vcs.rs:809` | A weighted child is given `width(0.0)` before `weight(1.0)`, so its content's minimum width cannot widen it: the renderer measures a `fill = true` weighted child at the larger of its share and its minimum intrinsic width (`RenderNode.kt` `WeightedStackPolicy`, 8cf64810 line 1317), where Compose gives exactly the share. The multi view's panes (`src/ui/cr/session.rs`, `PaneGrid`) have no such guard, and at 640 the right pane runs past the window (#1220 capture 18). | compose-rust#1171 | Open | Drop the `width(0.0)` at each place, and check on a display that a long line, name or description still wraps or ends in an ellipsis inside its box and that the 640 panes stay inside the window. |

### In the pin, waits for a display check

A builder takes these one screen at a time. Each removal changes what is drawn or how input
behaves, so a capture or a run decides it.

| Place | Workaround | Toolkit issue | State | Action |
|---|---|---|---|---|
| `src/ui/cr/vcs.rs` (`ChangesPane`, `PaneLayout::Two`) | Panes scroll on their own. | compose-rust#389 | In the pin (`Row::equal_height`), and since compose-rust#766 a scrolling child of fixed height measures at that height. Kept intentionally in `vcs.rs` with a factual layout-invariant comment (no `TODO(#673)` marker): the row is sized by the intrinsic heights of the diff pane's wrapped code, and one page scroll would take the files card out of view. | A capture of the two panes in one page scroll with `equal_height` must show the files card as tall as the diff and still in view while the diff scrolls. For the home tiles: the three tiles of the success row at 1440 and 1024 must be equally tall with `EmberCardSized` and no `ROW_TILE_H`. |
| `src/ui/home.rs` (`CHIP_WRAP_WIDTH`) | The Home composer puts its mode and computer chips and the send button on a second line below 1100 dp, by window width. | compose-rust#521 | In the pin (`FlowRow`, already used by `components::ChoiceRow`). Kept intentionally with a factual layout-invariant comment (no `TODO(#673)` marker): the split also moves the send button, which a `FlowRow` would wrap with the chips; the chips need a `FlowRow` in a weighted box with the button after it. | A capture of the composer at 1440, 1100, 1024 and 390 with the chips in a `FlowRow` must show the send button at the end of the last line at every width. |
| `src/ui/editor_language.rs` module notes | Snippet completions needed `CodeEditorHandle::insert_snippet` wiring. | compose-rust#556 | In the pin (`CodeEditorHandle::insert_snippet`). Wired via `WidgetCommand::InsertSnippet` and no `TODO(#673)` marker remains; awaits a display check in the editor window. | Confirm snippet tab-stops open a snippet session in the editor window on a display. |
| `src/ui/cr/components.rs` (`EmberField`, `BareField`), `channels.rs:627`, `project.rs:371` | A field's frame and its 12 px inset are drawn on a box around a bare field, so a click on the inset does not focus the field. | compose-rust#376, #375, #771 | In the pin: a bare single-line field centres its text in its height and `padding_each` sits inside the field (compose-rust#771). Kept intentionally (no `TODO(#673)` marker): the outer `Row` frame and `BareField` side spacers are pinned by 7 `fr_l10_2_*` display-verified parity tests. | Kept: the move rebuilds `BareField` and changes every field. A capture of the search fields at 1440 and 390, light and dark, with the frame on the field must show the same 1 px `line` ring, the pill ends and the placeholder centred in the height. |
| `src/ui/cr/components.rs` (`OptionSheet`), `session.rs` (pane reorder, add-member) | A modal list stands in for a dropdown popup. | compose-rust#383 | In the pin (`Select`, `Dropdown::closed`) | The form `Select` no longer uses it: it opens the shared `PopoverMenu` (#888, 2026-11-25, one menu look everywhere). Kept only for the session's pane reorder and add-member lists, which have no menu in the mockup (FR-L10.4). Test `fr_l10_4_every_select_field_is_a_popover_menu_and_only_two_sheets_remain`. |
| `src/ui/cr/session.rs:5170`, `components.rs:1806` | Escape does not close the drawer; a modal passes its close callback by hand. | compose-rust#476 | In the pin (`on_key_down`, `request_focus`) | Kept. By hand with a keyboard: open the drawer, press Escape, and the drawer closes and the focus returns to the button that opened it; the same for a modal sheet. A capture cannot show it. |
| `src/ui/cr/home.rs` (`model_popover`) | The model popover's row takes a fixed height, not `equal_height`, because an `equal_height` row once counted the scrolling list as 0 high (#849). | compose-rust#766 | In the pin: a scrolling child of fixed height measures at that height. Kept intentionally with a factual layout-invariant comment (no `TODO(#673)` marker): this list fills the row and has no height of its own, and test `fr_l15_model_popover_has_a_fixed_height_not_an_equal_height_row` keeps the fixed height. | A capture of the open picker at 1440 and 390 with `equal_height` must show every row; only then change the test with it. |

### Ember tasks with no toolkit issue

Zero `TODO(#673)` markers remain in `ember-units/ember-client/src/app/`. `CodeText` moved to `ScrollRow` on
`feat/673-app-todos-and-workarounds` (table above).

| Place | Note | Action |
|---|---|---|
| `src/ui/term_pane.rs` (`PaneTerminal`) | 500 lines (`RENDER_LINES = 500`) are drawn at once in a `ScrollColumn`. Kept intentionally on the current pin (`compose-rust a85f02de`): `LazyColumn` (`compose-rust/src/ui/lazy.rs`) has no `scroll_state` parameter for `FollowNewest`. | Move to `LazyColumn` once the pinned toolkit exposes a `scroll_state` parameter on it, then check on a display. |

### Unfiled toolkit gaps

These have no compose-rust issue in the saved list. The leader files them; the marker then takes
the number. (`compose-rust#826`, per-side padding, minimum height and read-only `TextField`, and
`compose-rust#831`, an owned container accessible name, were filed from this list and are in the
pin.)

| Place | Gap | Toolkit source |
|---|---|---|
| `src/ui/editor_scm.rs` (`editable_body`) | A code editor's view zone follows a line (`ViewZone::after_line`), so none can stand above line 0. Base lines removed above a diff's first line stay a red rule and a hover list on the first row. | `compose-rust/src/code.rs` (`ViewZone`), `renderer/desktop/src/renderer/CodeEditorSurface.kt:591` |
| `src/ui/cr/components.rs` (`NameThenPill`) | No weight leaves a child its own size (Compose `weight(fill = false)`), so a name and a pill in a row are measured through `observe_size_every_dp`. compose-rust#778 (closed) brought `max_width`, `max_height` and `size_in`, which cap a node at a fixed size, not at what its siblings leave. Marker `TODO(compose-rust, unfiled: a weight that leaves a child its own size)`. | `compose-rust/src/ui/mod.rs` (`Modifier::weight`), `renderer/desktop/src/renderer/RenderNode.kt` (`WeightedStackPolicy`) |

### Notes not changed in this pass

`src/ui/project.rs:12`, `src/ui/session.rs:14` and `src/ui/characters.rs:9` list gaps of the
earlier Dioxus screens without numbers ("no clickable Row", "no back stack", "no animation").
They describe model files, not the compose-rust screens. The matching toolkit issues are
compose-rust#372 (in the pin), #302 (open) and the animation API (in the pin). They are left as
they are until those files are next edited.

## 한국어

### 규칙

툴킷의 버그나 빈 곳을 피해 가는 Ember 코드는 모두 툴킷 이슈 번호를 적고, 고친 툴킷을 핀으로
잡으면 지운다. 이슈가 없는 우회 코드는 지울 때를 알 수 없기 때문이다. 핀은 compose-rust 리비전
`a85f02de`(태그 `v0.0.12` 뒤, 위젯이 호출 매크로)와 dioxus-compose 리비전 `3758928b`다. 표시
작업과 아래 두 브랜치는 compose-rust `v0.0.11`(커밋 `732f69a5`)과 dioxus-compose `94ade333`을
읽었다.

표시는 다섯 가지 꼴 중 하나다. 다음 핀 때 grep 한 번으로 묶음을 찾기 위해서다.

| 꼴 | 뜻 | 다음 핀에서 할 일 |
|---|---|---|
| `TODO(compose-rust#N)`, `TODO(dioxus-compose#N)` | 툴킷 이슈가 열려 있다. | 이슈 상태를 읽는다. 닫혔으면 새 핀에서 API를 확인하고 표시를 옮긴다. |
| `TODO(compose-rust#N, after v0.0.11)`, `TODO(dioxus-compose#N, after 94ade333)` | 이슈가 핀 뒤에 닫혔고 핀 소스에 API가 없다. | 새 핀에서 API를 확인하고 테스트와 함께 우회 코드를 지우거나, 화면 확인 목록으로 옮긴다. |
| `TODO(compose-rust#N, in v0.0.11)`, `TODO(dioxus-compose#N, in 94ade333)` | API가 핀 소스에 있다. 지우면 그림이나 입력 동작이 바뀌므로 화면을 볼 수 있는 빌더를 기다린다. | 핀을 기다리지 않는다. 빌더가 지우고 화면에서 확인한다. |
| `v0.0.7: #N fixed; workaround kept until checked on a display` | 바로 위 꼴의 예전 표현이다(`#N`은 compose-rust 이슈). | 바로 위와 같다. |
| `TODO(compose-rust, unfiled: <빈 곳>)` | 실제로 빈 곳인데 툴킷 이슈가 없다. | 이슈를 올리고 표시에 번호를 적는다. |

`TODO(#673)`은 툴킷에 필요한 것이 이미 있어 툴킷 이슈가 필요 없는 Ember 쪽 일을 가리킨다.

상태를 읽은 방법: 이슈 상태는 2026-11-15에 저장한 이슈 목록에서 읽었고, 닫힌 이슈는 모두 핀
소스에서 다시 찾았다. 날짜만으로 판단하지 않는다. dioxus-compose#256은 핀 커밋 뒤에 닫혔지만
API는 핀에 있다.

### 개수

| 묶음 | 표시 줄 수 |
|---|---|
| 이번에 지움 | 2 |
| 핀 뒤에 닫힘(다음 핀을 기다림) | 13 |
| 툴킷 이슈 열림 | 19 |
| 핀에 있음, 화면 확인을 기다림(`TODO(..., in ...)`) | 27 |
| 핀에 있음, 예전 표현(`workaround kept until checked on a display`) | 54, 그리고 compose-rust#100 메모 3 |
| 이슈 없는 툴킷 빈 곳 | 4줄, 3건 |
| 툴킷 이슈 없는 Ember 일(`TODO(#673)`) | 2 |

위 개수는 표시 작업 때의 값이다. `feat/673-drop-in-pin`, `feat/673-editor-in-pin`, 닫힌 이슈
정리, `feat/673-app-todos-and-workarounds`에서는 다시 세지 않았다. `ember-units/ember-client/src/app/`에
`TODO(#673)` 표시는 하나도 남아 있지 않다.

이번 작업의 첫 grep은 툴킷 이슈를 적은 줄 186개를 찾았다. 나머지는 이미 쓰고 있는 수정을
가리키는 참조(예: 컨테이너 `on_click` 옆의 `compose-rust#372`)와, 지운 표시가 돌아오지 않게
막는 테스트다. 할 일이 없다.

### 이번에 지움

| 위치 | 우회 코드 | 툴킷 이슈 | 상태 | 대신 쓰는 것 |
|---|---|---|---|---|
| `src/ui/cr/session.rs` `PaneTerminal` | 터미널 칸이 맨 위에서 열리고 새 출력을 따라가지 않았다. | compose-rust#385 | 닫힘, v0.0.5부터 핀에 있음(`ScrollState::scroll_to`) | 칸의 `ScrollColumn`이 `remember_scroll_state()`를 받고, 대화와 같이 `FollowNewest`가 옮긴다. 테스트 `pane_terminal_follows_its_newest_line_with_the_toolkit_scroll_state`. |
| `src/ui/cr/compat.rs` `SplitPane` | 고정 두 칸 행이 분할 창을 대신했다. 부르는 곳이 없었다. | compose-rust#27 | 닫힘, 핀에 있음(`compose_rust::ui::SplitPane`) | 함수를 지웠다. 테스트 `no_stand_in_split_pane_is_left`. |
| `src/ui/cr/channel_owner.rs`, `add_computer.rs`, `files.rs`, `project.rs` | 노드 높이에 상한을 둘 수 없어 시트 본문 높이를 고정하거나 어림했다. | compose-rust#778 | 닫힘, v0.0.11에 있음(`Modifier::max_height`) | 시트 본문이 `Modifier::max_height`로 상한을 둔 `ScrollColumn`을 쓰고 `new_project_body_estimate`, `add_body_estimate`, `share_body_estimate`를 지웠다. 테스트 `fr_l32_1_*`, `fr_l26_1_new_project_body_is_capped_at_the_room`. |
| `src/ui/cr/vcs.rs`(`BranchMenu`, `FilesTreeCapped`) | 브랜치 목록은 300으로, 변경 트리는 행 수에서 구한 높이로 고정했다. | compose-rust#778 | 닫힘, v0.0.11에 있음(`Modifier::max_height`) | 둘 다 `Modifier::max_height`(`BRANCH_POP_LIST_MAX_H`, `tree_view_height(cap)`)를 쓰고 `branch_pop_list_height`를 지웠다. 테스트 `fr_l10_4_branch_menu_sizes`, `fr_l19_a_scrolling_tree_shows_whole_rows_at_rest`, `fr_l19_the_commit_box_is_in_the_changes_card_and_the_tree_leaves_it_room`. |
| `src/ui/cr/agents.rs`(`HeadedCard`) | 폭 0 스페이서가 카드 헤더 행의 최소 높이 버팀목을 대신했다. | compose-rust#778, #826 | v0.0.11에 있음(`Modifier::min_height`) | 헤더 행이 `.min_height(CARD_HEAD_CONTENT_MIN_H)`를 받고 버팀목 스페이서를 지웠다. 테스트 `fr_l20_a_card_has_a_header_row_with_an_icon_tile_and_a_rule_across_the_card`. |
| `src/ui/cr/vcs.rs`(`CircleIconButton`), `session.rs`(`IdeChevronSized`) | 누르는 영역이 행 높이를 넘지 못했고 IDE 화살표는 26x32였다. | compose-rust#472 | 닫힘, v0.0.11에 있음(`Modifier::min_touch_target`) | 둘 다 노드를 키우지 않는 `.min_touch_target(ICON_TOUCH_TARGET)`(44 dp)를 쓴다. 테스트 `fr_l7_ide_chevron_beside_the_default_opens_the_chooser_when_clicked`, `a_fixed_name_sits_on_the_painted_box_and_a_data_name_on_a_matched_button`. |
| `src/ui/vcs.rs`, `src/ui/cr/vcs.rs`(`DiffViewAtWidth`) | diff 줄의 체크가 행과 함께 가로로 스크롤됐다. | compose-rust#424 | 닫힘, v0.0.11에 있음(`Modifier::sticky`) | diff 줄 체크 칸이 `Modifier::sticky()`를 쓴다. 테스트 `fr_l19_hunk_action_sits_in_the_header_row`. |
| `src/ui/cr/components.rs` `OneLineHintField`, `new_session.rs` | 긴 힌트를 Ember가 필드 아래에 한 줄 라벨로 그렸다. | compose-rust#786 | 닫힘, v0.0.11에 있음(한 줄 `TextField`가 플레이스홀더를 한 줄 말줄임표로 유지함) | `OneLineHintField`와 `FieldOptions::one_line_hint`를 지우고 힌트를 필드의 `placeholder`로 넘긴다. 테스트 `fr_l10_1_one_line_hint_is_the_toolkit_placeholder`, `fr_l10_1_new_session_long_hints_are_the_field_placeholder`. |
| `assets/editor/page.css`, `src/ui/editor_workbench.rs` | 자리 표시 주석 노드가 그리드나 플렉스 항목이 되지 않게 `.ed-none`이 닫힌 도구 창과 조건부 자식을 대신했다. | dioxus-compose#266 | 닫힘, `94ade333`에 있음(주석 노드가 레이아웃 상자를 만들지 않음) | `.ed-none`과 네 곳의 `div { class: "ed-none" }` 갈래를 지웠다. 테스트 `fr_l31_26_the_status_bar_is_32_high_and_flush_with_the_page_bottom`. |

### `feat/673-drop-in-pin`에서 지움, 캡처로 확인할 것

`feat/673-drop-in-pin` 브랜치가 아래 우회 코드를 지운다. 아직 컴파일하지 않았고 화면에서 보지도
않았다. 빌더가 한 번에 컴파일하고 테스트를 돌린 뒤 마지막 칸의 캡처를 찍는다. 캡처를 판단한 행은
이 표에서 뺀다.

| 위치 | 우회 코드 | 툴킷 이슈 | 대신 쓰는 것 | 확인할 캡처 |
|---|---|---|---|---|
| `src/ui/cr/vcs.rs`(`SectionList`, 시트 레일, `PaneTabSegment`, `CircleIconButton`, 이 덩어리 전체), `agents.rs`(`SectionNav`), `routines.rs`(`GlyphButton`, 폰의 새 루틴과 편집, 지금 실행 네모, `RunTile`), `new_channel.rs`(`NewChannelButton`) | 그린 상자 위의 보이지 않는 `Button`이 포커스, 역할, 정해진 이름을 맡았다. `FocusOverlay` 함수 셋과 `NamedOverlay`, `DisabledOverlay`를 지웠다. | compose-rust#429(`Modifier::label`, `role`), #372 | 그린 상자가 곧 컨트롤이다. `components::NamedClickable`(이름, 버튼 역할, 공통 누름 값을 가진 클릭 컨테이너)을 쓰고, 바쁜 실행 중 네모는 `NamedDisabled`를 쓴다. 테스트: `a_fixed_name_sits_on_the_painted_box_and_a_data_name_on_a_matched_button`(`vcs.rs`), `section_rows_are_the_named_controls_and_data_named_chips_keep_a_matched_button`(`agents.rs`), `a_fixed_name_sits_on_the_painted_box_and_a_routine_name_on_a_matched_button`(`routines.rs`), `fr_l12_new_channel_button_says_why_in_demo_mode`(`new_channel.rs`). | `EMBER_CR_ROUTE=vcs`, `agents`, `routines`와 채널 목록을 1440과 390, 라이트와 다크로 찍는다. 행, 알약, 둥근 버튼이 모두 전과 같아야 한다. 포인터와 키보드로 직접: 누르면 그린 상자가 제 모양대로 줄고 물든다(32 dp 원격 버튼은 44 dp 원). Tab을 누르면 포커스 링이 상자에 생긴다. VoiceOver가 전과 같은 이름을 읽는다. |
| `src/ui/cr/vcs.rs`(`ConflictFileRow`, `BarSelector`, `RemoteMainButton`, 트리의 폴더와 파일 행, `HistoryRow`, `PullRequestRow`, 팀 카드의 PR 알약, `StashPill`), `agents.rs`(`ModelRadio`, `SelectChip`, `MenuPickerPill`), `routines.rs`(`FilterSegButton`, `RoutineRow`) | 데이터로 만든 이름을 위한 같은 `Button`이 `fill_max_size`였다. 폭이 없는 상자를 넓혔다. | compose-rust#431(`Modifier::match_parent_size`). #425는 맞지 않는다(이슈 없는 빈 곳 참고) | 공용 투명 버튼 하나, `components::DataNamedOverlay`가 `match_parent_size`를 쓴다. 상자 크기만큼만 차지한다. 이름은 그대로다. 테스트 `a_data_named_overlay_takes_its_box_and_a_disabled_named_box_has_no_click`(`components.rs`). | 같은 캡처에서 어떤 행이나 알약도 전보다 넓거나 높지 않고, 팀 카드의 PR 알약은 글자 폭만큼이다. 직접: 상자 전체가 클릭을 받고 이름을 읽는다. |
| `src/ui/cr/agents.rs`(`SelectChip`, `MenuPickerPill`), `vcs.rs`(`StashPill`, 이 덩어리 전체) | 위에 얹은 `fill_max_size` 버튼이나 Row 안의 Box가 남은 폭을 다 가져가서, 칩은 폭 200 고정이고 알약은 `text_px` 어림값(`vcs_pill_width`, 최소 64)을 썼다. | compose-rust#431, #427 | 폭을 보내지 않는다. 상자는 라벨과 양옆 여백(14 dp, `VCS_PILL_PAD_X`. 고르기 알약은 12 dp와 아이콘)만큼의 폭을 갖는다. `vcs_pill_width`를 지웠다. 테스트 `chips_and_picker_pills_send_no_width_of_their_own`(`agents.rs`), `a_small_pill_takes_the_width_of_its_label_and_14_at_each_side`(`vcs.rs`). | `EMBER_CR_ROUTE=agents`(모델, 프로필 구역)를 1440과 390으로: 칩이 라벨에 맞고, 옆의 설명이 한 줄에 한 단어가 아니라 온전한 줄로 보인다. `EMBER_CR_ROUTE=vcs`(스태시, 팀, 변경 사항 diff)를 1440과 390으로: 알약이 라벨과 양옆 14에 맞는다. 판단할 것 둘: 폭 200이던 칩이 좁아졌고, 짧은 알약(세션, 적용, 삭제)이 예전 최소 64보다 좁다. |
| `src/ui/cr/project.rs`(`LeaderOption`) | 가운데를 채운 고리가 라디오 버튼을 대신했다. | compose-rust#545 | `cu::RadioButton(m.leader)`에 `ring_color(text_2)`, `dot_color(ink)`, `size(16)`을 주고 접근성 이름은 팀원 이름이다. `on_change`는 주지 않는다. 테스트 `the_leader_mark_is_the_toolkit_radio_and_the_opened_search_row_asks_for_focus`. | 프로젝트 설정 시트(리더 구역)를 1440과 390, 라이트와 다크로: `text-2` 색 16 dp 고리이고 리더에는 `ink` 점이 있으며 점 뒤에 채움이 없다. 판단할 것: 고리 두께와 점 크기는 디자인 시스템 값이다(대역은 1.5 dp와 8 dp를 그렸다). 라디오가 이제 키보드 포커스를 받지만 눌러도 바뀌지 않는다(TODO(#384)). |
| `src/ui/cr/project.rs`(`Grid`, 900 dp 이하의 검색 줄) | 아이콘으로 검색 필드를 열어도 포커스를 받지 않았다. | compose-rust#410 | 필드를 `FocusHandle`에 묶고(`SearchFieldFocus`, `FieldOptions::focus`, `TextField::focus_handle`), 줄이 구성되면 이펙트가 포커스를 요청한다. 같은 테스트. | 900 dp 이하에서 직접: 검색 아이콘을 누르고 바로 입력하면 글자가 필드에 들어간다. 캡처로는 볼 수 없다. |
| `src/ui/cr/project.rs`(설정 시트의 컴퓨터 체크), `routines.rs`(`SegChoices`, `FilterSegButton`), `src/ui/project.rs`(`computer_check_width`) | 칩을 어림한 폭으로 줄에 나눴다(`computer_check_width`와 `wrap_lines`, `seg_width`와 `seg_lines`). | compose-rust#521 | 툴킷의 `FlowRow`를 쓴다(루틴 폼은 `components::ChoiceRow`). 선택지는 폭을 보내지 않고 라벨 양옆에 12 dp를 둔다. `seg_lines`, `seg_width`, `seg_line_room`, `computer_check_width`를 지웠다. 테스트 `fr_l25_form_segments_wrap_in_a_flow_row`(`routines.rs`), `the_settings_sheet_wraps_its_computer_checks_in_a_flow_row`(`project.rs`). | 루틴 폼(새 루틴)과 프로젝트 설정 시트(컴퓨터)를 390과 1440으로: 390에서 프로젝트 선택지가 두 줄 이상이고 모두 보이며, 가로세로 8씩 떨어지고, 눌리거나 잘린 선택지가 없다. 1440에서는 한 줄이다. 44 dp보다 짧은 선택지는 전보다 좁다. |
| `src/ui/cr/home.rs`(`TokenTrendTile`), `src/ui/usage.rs` | 사용량 차트에서 날짜를 고를 수 없었다. | compose-rust#417 | 차트 상자가 `on_pointer`(누름, 이동, 나감, 취소)를 받는다. `usage::trend_day_at`이 날짜를 고르고 차트 아래 줄이 `usage::trend_day_line`을 읽는다. SPEC FR-L23.1. 테스트 `fr_l23_1_the_trend_plot_names_the_day_under_the_pointer`, `fr_l23_1_the_trend_plot_takes_the_pointer_and_reads_the_day_under_it`. | 포인터가 차트 위에 없을 때 홈 대시보드가 1440과 390에서 전과 같다. 포인터로 직접: 막대 위로 옮기면 차트 아래 줄이 그 날의 날짜와 토큰으로 바뀌고, 나가면 합계로 돌아오며, 차트 위에서도 휠로 페이지가 스크롤된다. |
| `src/ui/files.rs`(`FILE_PICKER_AVAILABLE`), `src/ui/cr/files.rs`(트레이의 파일 고르기) | `FILE_PICKER_AVAILABLE`이 false였고 버튼은 파일 단계가 준비 중이라고 했다. | compose-rust#483 | 상수는 핀에서 대화상자가 있는 유일한 플랫폼인 macOS에서 true다. 버튼이 `FileDialog::open_files()`를 열고, `files::pick_outcome`이 답을 보내기 시트의 초안, 변화 없음, 준비 중 안내 중 하나로 바꾼다. 테스트 `fr_l27_5_the_file_picker_follows_the_platform_and_its_answer_fills_the_draft`, `fr_l27_5_the_tray_button_opens_the_platform_file_dialog`. | macOS에서 데모가 아닌 파일 화면을 1440으로: 파일 고르기가 켜져 있고 그 아래 준비 중 줄이 없다. 직접: 버튼이 시스템 패널을 열고, 파일 둘을 고르면 보내기 시트가 열려 둘을 보여 주며, 취소하면 아무것도 바뀌지 않는다. 버튼이 꺼져 있는 Windows와 Linux에서는 확인하지 않았다. |
| `src/ui/cr/components.rs`(`font_refs`), `theme.rs` | 쓰이지 않는 시스템 글꼴 목록이 "글꼴을 넣을 때까지" 남아 있었다. | compose-rust#374, Ember #216 | 없다. 테마가 이미 번들한 Inter, Pretendard, JetBrains Mono 목록을 쓴다(`ui::fonts::app_theme`). `font_refs`와 그 메모를 지웠다. 테스트 `the_font_stack_is_the_themes_and_no_screen_helper_names_one`. | 필요 없다. 그려지는 것이 바뀌지 않는다. 기존 캡처로 글꼴을 확인할 수 있다. |
| `src/ui/cr/project.rs`(`ProjectBoxView`) | 팀 영역이 카드 아래쪽 위에 네 모서리가 모두 둥근 상자였다. | compose-rust#392 | `corner_radii([0, 0, 24, 24])`: 구분선 아래는 각지고 아래쪽은 카드 반지름이다. 테스트 `the_team_area_is_square_under_the_rule_and_round_at_the_cards_bottom`. | 프로젝트 목록을 1440과 390, 라이트와 다크로: `surface-2` 팀 영역이 구분선과 각진 모서리로 만나고, 카드 아래 모서리를 따르며, 테두리 안쪽에 `surface` 틈이 보이지 않는다. |
| `src/ui/cr/project.rs`(`ListActions`, 900 dp 이하의 검색 버튼) | 버튼이 툴킷 글리프를 썼고 이름과 열림 상태가 없었다. | compose-rust#428, #429 | 40 px 고리 안에 Ember의 검색 SVG를 그리고, 이름은 팀원 검색 열기(`a11y::OPEN_MEMBER_SEARCH`), 상태는 `Modifier::expanded`다. 테스트 `fr_l26_the_header_search_button_is_named_and_says_whether_its_row_is_open`. | 프로젝트 목록을 900과 390으로: 40 px 고리에 1.5 px 선 검색 글리프가 18 px, `text-2`로 있고, 다른 헤더 버튼과 크기와 자리가 같다. 직접: VoiceOver가 팀원 검색 열기와 펼침 여부를 읽는다. |

### `feat/673-editor-in-pin`에서 지움, 캡처로 확인할 것

`feat/673-editor-in-pin` 브랜치가 아래 에디터 창 우회 코드를 지운다. 위 표와 같은 이유로 아직
컴파일하지 않았고 화면에서 보지도 않았다.

| 위치 | 우회 코드 | 툴킷 이슈 | 대신 쓰는 것 | 확인할 캡처나 직접 확인 |
|---|---|---|---|---|
| `src/ui/editor_scm.rs`(`diff_editor_view::diff_editor`), `src/ui/editor.rs`(`diff_line_tints`, `with_diff_line_tints`) | 편집 가능한 diff에서 변경이 여백 막대로만 보였다. | compose-rust#542 | 추가되거나 바뀐 줄이 이어진 덩어리마다 `DiffAdded`나 `DiffModified`의 `Decoration::line_background`를 문서 자체 장식 뒤에 둔다. 지운 줄은 여백 점을 그대로 쓴다. 테스트 `fr_l31_10_added_and_changed_lines_are_tinted_in_runs`(`editor.rs`), `fr_l31_10_the_editable_diff_sends_the_line_tints`(`editor_scm.rs`). | 바뀐 파일의 작업 diff를 연 에디터 창을 라이트와 다크로: 추가된 줄은 초록, 바뀐 줄은 수정 역할 색으로 폭 전체와 줄 끝 너머까지 물들고 여백 막대는 전과 같다. 키보드로 직접: 물든 줄에 입력하면 색이 그 줄을 따라간다. |
| `src/ui/editor_scm.rs`(`base_rows`, `diff_view_zones`, `editable_body`, `diff_editor_view::diff_editor`) | 에디터가 맞은편에 빈 행을 둘 수 없어서, 지운 기준 줄이 다음 행 위의 빨간 선과 호버 목록이었다. | compose-rust#543 | 에디터가 지운 덩어리 위 줄 뒤에 지운 줄 수만큼 높은 `view_zones` 영역을 받고, 기준 쪽은 지운 줄마다 제 빨간 행을 그린다(`BaseRow::Removed`). 첫 줄 위에서 지운 줄은 선으로 남는다. 0번 줄 앞에는 영역을 둘 수 없다(아래 이슈 없는 빈 곳). 테스트 `fr_l31_10_removed_lines_take_rows_opposite_view_zones`, `fr_l31_10_the_editable_diff_sends_zones_and_follows_the_pixel_scroll`. | 중간과 끝에서 줄을 지운 작업 diff를 연 에디터 창을 라이트와 다크로: 지운 줄마다 왼쪽에 빨간 행, 오른쪽에 같은 높이의 빈 행이 있고 그 아래 행은 양쪽 높이가 같다. 키보드로 직접: 캐럿이 빈 행을 건너뛴다. |
| `src/ui/editor_scm.rs`(`DiffScroll`, `ScmState::diff_scroll`, `set_diff_scroll`, `set_diff_row_px`) | 기준 쪽이 에디터의 첫 보이는 줄을 따라가서(`on_visible_range_change`, `set_diff_lines`) 줄 단위로 뛰었다. | compose-rust#544 | `on_code_scrolled`와 `on_code_metrics`가 오프셋과 행 높이를 물리 픽셀로 준다. 둘의 비가 위로 넘어간 행 수(소수 포함)이고, 기준 쪽은 그 행부터 그리면서 소수만큼 제 `--code-lh`를 위로 민다. `diff_lines`와 `set_diff_lines`를 지웠다. 기준 쪽에 제 스크롤이 없어서 `set_scroll_offset`은 쓰지 않는다. 테스트 `fr_l31_10_the_base_side_follows_the_editor_by_pixels`, `fr_l31_10_reading_the_same_diff_again_keeps_it_editable`(고침), 위의 연결 테스트. | 긴 작업 diff에서 에디터 위를 트랙패드나 휠로 배율 1과 2에서 직접 스크롤: 기준 행이 에디터 행과 함께 부드럽게 움직이고 줄 중간에서도 높이가 맞는다. |
| `src/ui/editor_language.rs`(`popup_style`, `view::set_caret_rect`, `view::overlay`), `src/ui/editor_workbench.rs`(`editor_pane`) | 목록이 캐럿 옆 팝업이 아니라 창 위의 시트였다. | compose-rust#553 | 에디터의 `on_caret_rect`를 보관하고, 목록이 창 안에서 캐럿 2 px 아래에 열린다. 첫 보고 전에는 시트다. 남은 것: 매개변수 정보는 에디터 영역 아래에 남는다(`TODO(#673)`. `.ed-main` 안에 있는데 페이지가 그 위치를 모르고, #800이 창에 고정한 상자에서 옮겨 왔다). 테스트 `fr_l31_13_a_list_opens_under_the_caret`, `fr_l31_13_the_code_editor_takes_keys_pointer_and_caret`. | 캐럿을 파일 중간, 오른쪽과 아래 가장자리 근처에 두고 `EMBER_EDITOR_LANG_SHEET=completion`과 `actions`를 라이트와 다크로: 목록이 캐럿 줄 아래에 있고 창 안에 머문다. 키보드로 직접: 캐럿을 옮긴 뒤 Ctrl+Space를 누르면 새 위치에 목록이 열린다. |
| `src/ui/editor_language.rs`(`code_key_action`, `view::code_key`), `src/ui/editor_workbench.rs`(`editor_pane`, 코드 메뉴 주석) | 포커스를 가진 코드가 키를 쥐지 않을 때만 언어 단축키가 페이지에 닿았고, 메뉴 메모는 그래서 메뉴가 있다고 했다. | compose-rust#554 | `on_key_preview`가 `code_key_action`(F2와 F12는 이름으로, 나머지는 DOM 키 문자열로)을 돌리고 단축키를 소비한다. 거기서 Escape는 매개변수 정보를 닫는다. 메뉴는 Code-OSS처럼 명령을 그대로 둔다. 남은 것: 목록은 여전히 포커스를 가져가고 제 필드에서 걸러 낸다(`TODO(#673)`). 테스트 `fr_l31_13_the_focused_code_offers_the_chords`와 연결 테스트. | 캐럿을 코드에 두고 키보드로 직접: F12, Shift+F12, F2, Ctrl+Space, Ctrl+Shift+Space, Cmd/Ctrl+.가 각각 기능을 한 번(두 번이 아니라) 열고 아무것도 입력하지 않는다. 보통 입력은 그대로다. |
| `src/ui/editor_language.rs`(`pointer_definition`, `view::code_pointer`), `src/ui/editor_workbench.rs`(`editor_pane`) | Cmd 또는 Ctrl 클릭으로 정의로 가지 못했다. | compose-rust#555 | `pointer_kinds: DOWN`과 `on_code_pointer`: macOS에서는 Cmd, 다른 곳에서는 Ctrl과 함께 글자 위를 주 버튼으로 누르면 그 자리의 `Definition`을 요청하고 소비하므로 캐럿이 그대로다. 테스트 `fr_l31_13_cmd_or_ctrl_click_goes_to_the_definition`. | macOS에서 포인터로 직접: 언어 확장이 있는 파일에서 이름을 Cmd+클릭하면 정의로 간다. 보통 클릭과 끌기는 전처럼 선택하고, Ctrl+클릭은 정의를 열지 않는다. |
| `src/ui/editor.rs`(`DoubleClick`, `DOUBLE_CLICK_MS`), `src/ui/editor_workbench.rs`(`DOUBLE_CLICK`, 트리 행과 탭의 `onclick`) | 탭이나 트리 행을 500 ms 안에 두 번 누르면 두 번 클릭으로 쳤다. | compose-rust#417. dioxus-compose `f0e5b9f5`가 `click_count == 2`인 `Up`에 `dblclick`을 보낸다(`dom/pointer.rs`) | 행과 탭의 `ondoubleclick`이 미리 보기를 고정한다. `onclick`은 열거나 활성화만 한다. 구조체, 상수, 스레드 로컬, 테스트 `fr_l31_tabs_two_clicks_on_one_target_within_500_ms_are_a_double_click`(`tests/editor.rs`)을 지웠다. 테스트 `fr_l31_5_double_click_and_right_click_are_the_real_events`(`editor_workbench_glue_tests.rs`). | 에디터 창에서 포인터로 직접: 파일을 한 번 누르면 기울임 미리 보기 탭이 열리고, 행이나 탭을 두 번 누르면 고정되며, 느린 두 번 클릭은 고정하지 않는다. 터미널 탭을 두 번 누르면 이름 바꾸기가 시작된다. |
| `src/ui/editor_tree_menu.rs`(`PLUS_MENU_HOLDS_SELECTION`, `SELECTION_HEADING`, `TreeMenuEntry::Heading`), `src/ui/editor_workbench.rs`(제목 갈래) | 헤더 "+" 메뉴에 컨텍스트 메뉴 항목을 담은 "선택한 항목" 구역이 있었다. | compose-rust#417. dioxus-compose `f0e5b9f5`가 `contextmenu`를 보낸다 | "+" 메뉴는 새 파일과 새 폴더뿐이다. 행의 `oncontextmenu`가 포인터 위치에 컨텍스트 메뉴를 연다. Shift+F10과 컨텍스트 메뉴 키는 Code-OSS의 키보드 경로라 대역이 아니므로 남는다. 테스트 `design_rule1_plus_menu_is_new_file_and_folder_only`(`design_rule1_plus_menu_is_new_file_and_folder_then_the_stand_in_section`를 대신함). 남은 것: 탭 줄에서 Shift+F10이 여는 ⋯ 메뉴의 현재 탭 묶음(`TODO(#673)`: 키보드로 탭 자체 메뉴를 탭 옆에 연다). | 프로젝트 창의 "+" 메뉴를 1440, 라이트와 다크로: 항목 둘. 포인터로 직접: 트리 행과 탭을 오른쪽 클릭하면 포인터 위치에 각자의 메뉴가 열리고, 가림막을 오른쪽 클릭하면 닫힌다. 키보드로 직접: 트리 행에서 Shift+F10을 누르면 컨텍스트 메뉴가 열린다. |

### 닫힌 이슈 정리(2026-11-22), 캡처로 확인할 것

2026-11-22에 이슈 상태를 확인했고, 기능은 모두 compose-rust `a85f02de`에서 읽었다. 우회 코드
하나를 지운다. 카드와 안쪽 패널 여백도 바꿨다가 되돌렸다: `padding_xy`를 쓰면 1440의 홈 비용과
토큰 추이 카드에서 첫 빗금 막대의 왼쪽 가장자리가 사라졌다(카드 내용 가장자리의 1 px 열이 회색에서
흰색으로). 그래서 화면 확인 표로 옮겼다. compose-rust#817(점선 테두리)은 이미 쓰고 있어서
(`project.rs`, `add_computer_chip_frame`) 열림 행을 지웠다. 나머지 닫힌 이슈는 아래 각 표(화면 확인을 기다림, 이슈 없는 빈 곳)에서 표시를 고쳐
적었다. 테스트 `no_todo_cites_a_toolkit_issue_that_is_closed_in_the_pin`(`components.rs`)이 이
표시가 있던 파일에 compose-rust #389, #521, #546, #771, #778, #826, #831의
`TODO(compose-rust#N)`이 다시 들어오지 않게 막는다.

| 위치 | 우회 코드 | 툴킷 이슈 | 대신 쓰는 것 | 확인할 캡처나 직접 확인 |
|---|---|---|---|---|
| `src/ui/cr/channel_owner.rs`(`InviteSection`), `components.rs`(`FieldOptions`, `FieldNode`) | 초대 링크가 보통 필드에 있었다. 입력하면 그려진 글만 바뀌고 링크는 바뀌지 않았다. | compose-rust#826 | `FieldOptions::read_only`가 `TextField`의 `read_only`를 보내고, 링크 필드가 이를 켠다. 테스트 `fr_t14_a_read_only_field_is_the_toolkits_read_only_text_field`(`components.rs`), `fr_t14_the_invite_link_field_is_read_only`(`channel_owner.rs`). | 서버에 연결한 채널의 멤버/게스트 시트에서 초대 만들기 뒤 직접: 링크가 전과 같아 보이고, 선택해 Cmd+C로 복사되며, 입력해도 바뀌지 않는다. VoiceOver가 편집할 수 없다고 읽는다. |

### `feat/673-app-todos-and-workarounds`에서 지움, 캡처로 확인할 것

`feat/673-app-todos-and-workarounds` 브랜치(2026-11-22, compose-rust `a85f02de`와
dioxus-compose `3758928b` 기준)가 아래 우회 코드를 지우고 남은 `#673` 항목을 마친다. 아직
컴파일하지 않았고 화면에서 보지도 않았다. `ember-units/ember-client/src/app/`에는 `TODO(#673)` 표시가 하나도 남아
있지 않다. 의도적으로 남긴 항목(`PaneTerminal`, `EmberField` / `BareField`, `model_popover`,
`CHIP_WRAP_WIDTH`, `PaneLayout::Two`)에는 레이아웃 불변 조건을 설명하는 사실 주석을 두었다.

| 위치 | 우회 코드 | 툴킷 이슈 | 대신 쓰는 것 | 확인할 캡처나 직접 확인 |
|---|---|---|---|---|
| `src/ui/cr/components.rs`(`DataNamedOverlay`, `NamedClickable`, `NamedClickableOn`, `NamedDisabled`), `agents.rs`, `routines.rs`, `vcs.rs` | 데이터로 접근성 이름을 짓는 그린 상자 위에 투명 `Button`(`DataNamedOverlay`)을 얹었다. | compose-rust#831(`Modifier::label(&str)`) | `NamedClickable`, `NamedClickableOn`, `NamedDisabled`의 `label`을 `&str`로 넓히고 `agents.rs`, `routines.rs`, `vcs.rs`의 호출부 14곳을 모두 옮긴 뒤 `DataNamedOverlay`를 지웠다. `a_data_named_overlay_takes_its_box_and_a_disabled_named_box_has_no_click`(`components.rs`)과 `vcs.rs`, `agents.rs`, `routines.rs` 테스트를 갱신해 `DataNamedOverlay`가 남지 않음을 확인한다. | `EMBER_CR_ROUTE=vcs`, `agents`, `routines`를 1440과 390, 라이트와 다크로: 모든 행, 칩, 라디오, 알약의 크기와 누름 모양이 전과 같다. 포인터, 키보드, VoiceOver로 직접: 그린 상자 자체가 클릭, 포커스 링, 데이터로 만든 이름을 받는다. |
| `src/ui/cr/compat.rs`(`CodeText`) | 긴 고정폭 글이 가로 스크롤 대신 줄바꿈됐다. | Ember #673(툴킷 `ScrollRow`) | 고정폭 `Text!`를 툴킷 `ScrollRow`로 감쌌다. 테스트 `code_text_scrolls_horizontally_in_a_scroll_row`. | 뷰포트보다 긴 줄이 들어간 `CodeText` 화면에서 직접: 줄이 꺾이지 않고 컨테이너 안에서 가로로 스크롤된다. |
| `src/ui/cr/files.rs`(`ShareSheet`) | `SHARE_SHEET_PICKS_FILES = false`가 공유 시트의 파일 카드 선택기를 막고 있었다. | compose-rust#483, Ember #673 | `SHARE_SHEET_PICKS_FILES`를 지우고 `FILE_PICKER_AVAILABLE`이 true인 macOS에서 공유 시트의 파일 카드가 `FileDialog::open_files()`를 열도록 연결했다. 테스트 `fr_l27_7_share_sheet_file_card_opens_file_dialog_when_available`. | macOS에서 데모 모드가 아닐 때 공유 시트를 열고 파일 카드를 누르면 시스템 파일 패널이 열리고 고른 파일이 초안에 들어간다. |
| `src/ui/editor_workbench.rs`(탭 줄 `Shift+F10` / `ContextMenu`, `⋯` 메뉴) | 탭 줄의 `Shift+F10`이 `⋯` 메뉴 안의 중복된 현재 탭 묶음으로 이어졌다. | Ember #673 | `Shift+F10`과 `ContextMenu` 키가 현재 탭의 컨텍스트 메뉴를 바로 열고, `⋯` 메뉴에서 중복된 현재 탭 묶음을 지웠다. 테스트 `fr_l31_5_tab_strip_keyboard_menu_opens_tab_context_menu_and_main_menu_omits_tab_group`. | 에디터 창에서 키보드로 직접: 탭에 포커스를 두고 `Shift+F10`(또는 컨텍스트 메뉴 키)을 누르면 탭 자체 메뉴가 열리고, `⋯` 메뉴에는 현재 탭 묶음이 없다. |
| `src/ui/editor_workbench.rs`(`terminal_body`), `src/terminal_input.rs` | 에디터 터미널의 붙여넣기 단축키가 클립보드를 읽지 않고 `PASTE_UNAVAILABLE` 안내만 띄웠다. | compose-rust#546(`compose_rust::clipboard::read_text`) | 붙여넣기 단축키를 `compose_rust::clipboard::read_text`와 `plan_paste`, 인라인 `role: "alertdialog"` 여러 줄 확인 막대(`붙여넣기`, `한 줄로 붙여넣기`, `취소`)에 연결하고 `PASTE_UNAVAILABLE`을 지웠다. 단축키는 `terminal.integrated.enableMultiLinePasteWarning`(예전 불리언 값 포함)을 따른다. 테스트 `fr_l31_21_the_setting_reads_strings_and_old_booleans`, `fr_l31_21_single_line_pastes_immediately_and_multiline_confirms`, `fr_l31_21_pending_paste_state_transitions`, `fr_l31_21_editor_terminal_paste_chord_reads_clipboard_and_confirms_multiline`. | 에디터 터미널에서 직접: 한 줄을 붙여넣으면 바로 전송되고, 여러 줄을 붙여넣으면 확인 막대가 열려 `붙여넣기`, `한 줄로 붙여넣기`, `취소`가 동작한다. |
| `src/ui/editor_language.rs`(자동완성/코드 액션 오버레이, 매개변수 정보) | 자동완성과 코드 액션 목록이 코드 에디터의 포커스를 뺏어 갔고, 매개변수 정보는 `.ed-main` 아래에 고정돼 있었다. | compose-rust#553, #554, Ember #673 | `on_key_preview`에서 `ArrowUp`, `ArrowDown`, `Enter`, `Tab`, `Escape`를 자동완성이나 코드 액션 목록으로 넘겨 코드 에디터 포커스를 유지하고, `caret_rect`를 알 때 매개변수 정보를 캐럿 위에 띄우며 모르면 `.ed-main` 아래로 내린다. 테스트 `fr_l31_13_on_key_preview_routes_list_navigation_accept_and_escape`, `fr_l31_13_parameter_hint_anchors_above_caret_with_bottom_fallback`. | 에디터 창에서 직접: 자동완성이나 코드 액션을 연 채 방향키로 이동하고 `Enter`/`Tab`으로 수락하거나 `Escape`로 닫아도 에디터 포커스가 유지된다. 매개변수 정보를 띄우면 캐럿 위에 열린다. |

### `feat/1201-cr-workarounds`에서 지움, 캡처로 확인할 것

`feat/1201-cr-workarounds` 브랜치(#1201, 2026-11-29, compose-rust `9171cd5c`와 dioxus-compose
`a40d3a70` 기준)가 핀에 고침이 들어 있는 `ui/cr`의 우회 코드를 모두 지운다. 근거는 소유자 규칙
"No legacy or interim code"다. 아직 컴파일하지 않았고 화면에서 보지도 않았다. 시험
`no_workaround_waits_in_ui_cr_for_a_toolkit_fix_that_is_in_the_pin`이 다시 생기지 않게 막는다.

| 위치 | 전에는 | 툴킷 이슈 | 지금 |
|---|---|---|---|
| `channels.rs`(`InputBar`), `conversation.rs`, `session.rs`(`PaneComposer`), `channel_owner.rs`, `home.rs`(모델 검색) | 보낸 뒤나 초기화할 때 새 키로 필드를 다시 그려 비웠다. | compose-rust#1075 | `TextFieldHandle::set_text`로 그 자리에서 비운다(`FieldOptions::text_handle`). |
| `home.rs`(입력창), `new_session.rs`(폴더), `project.rs`(새 프로젝트 필드) | 제안과 기억한 폴더를 자리표시자로 보였고, 다시 배치된 필드는 글을 잃었다. | compose-rust#374, #1075 | 글이 필드에 들어간다(`text`, `set_text`). 제안 칩은 필드를 채우고 커서를 둔다. |
| `channels.rs`(`InputBar`) | 알약에 `--shadow-lg`가 없었다. | compose-rust#375 | `with_shadows(.., shadow_lg())`. |
| `project.rs`(`ListActions`) | 헤더 검색에 `/` 키 표시가 없었다. | 없음(목업 세부) | `SearchFieldKbd`, `.kbd` 캡. |
| `components.rs`(`NameThenPill*`) | 행이 자리, 이름, 알약을 재었다. | compose-rust#981 | `Modifier::weight_unfilled`. |
| `components.rs`(`EmberCardSized`, `InsetPanelSized`) | 균일한 여백과 4 dp 옆 간격. | compose-rust#982 | `Modifier::padding_xy`. |
| `components.rs`(`IconButton`) | 이름 없는 툴킷 글리프 버튼. | compose-rust#372, #425 | 목업 SVG를 담은, 이름 있는 누를 수 있는 원. |
| `theme.rs`, 토큰 반지름의 모든 사각형 | 모서리가 단순 원호였다. | compose-rust#294 | `Squircle::squircle`(`corner_curve(0.6)`). |
| `theme.rs`(`PRESS_*`) | `TODO(GAPS)`가 누름 크기 변화가 없다고 했다. | 없음 | 툴킷 누름 피드백이 이미 목업의 누름을 그린다. |
| `shell.rs`(`BottomBar`) | 안전 영역 여백과 유리 효과가 없었다. | compose-rust#300 | `WindowSize::safe_area`의 아래 안전 영역, iOS에서 `Modifier::backdrop`. |
| `home.rs`(작은 타일) | `ROW_TILE_H`가 성공률 타일 높이를 베꼈다. | compose-rust#389 | `EqualRow`(`intrinsic_size`). |
| `home.rs`(상태 블록) | 줄무늬 캔버스가 어림 너비보다 8 dp 짧았다. | compose-rust#388 | 블록에 맞춰 늘어나는 `DrawList::view_box`. |
| `session.rs`(`PaneTerminal`) | 터미널 줄을 한 번에 고를 수 없었다. | compose-rust#5 | `SelectionContainer`. |
| `home.rs`, `files.rs`, `project.rs`, `session.rs`, `characters_screen.rs`, `conversation.rs` | `EMBER_CR_SCROLL`이 블록을 뺐고, 대화는 끝부분만 그렸다. | compose-rust#385 | 같은 변수로 `ScrollState::scroll_to`. 대화 전체가 스크롤되고 새 메시지를 따라간다. |
| `routines.rs`(필터 줄) | 캡처를 기다리는 메모. | compose-rust#328, #427 | 바꿀 것 없음: 목업의 `.seg.scrollx`가 옆 스크롤이다. |
| `components.rs`(`SHEET_BODY_UNKNOWN_H`) | 캡처를 기다리는 메모. | compose-rust#467, #479 | 바꿀 것 없음: 첫 크기 보고 전의 한 번뿐인 구성을 위한 값이다. |
| `files.rs`, `src/ui/files.rs`, `src/ui/vcs.rs` | `#166` 메모, macOS 전용 선택기, 파일 끌어 놓기 없음. | compose-rust#372, #483, #485 | 타일과 행은 누를 수 있는 컨테이너다. 선택기는 툴킷이 없다고 답할 때까지 보인다. 기기 타일에 놓은 파일은 보내기 시트를 연다. |

### 툴킷 이슈 열림

| 위치 | 우회 코드 | 툴킷 이슈 | 상태 | 고쳐지면 할 일 |
|---|---|---|---|---|
| `android/MainActivity.kt:6`, `src/android.rs:59`, `src/ui/back.rs:7` | Android Activity가 Ember의 `back`을 직접 부른다. | compose-rust#302 | 제거됨(#1202) | 셸 루트가 `BackRequested`를 받는다. JNI 진입점과 Activity 콜백은 지웠다. |
| `src/ui/vcs.rs:18`, `src/ui/cr/vcs.rs:2586` | 히스토리는 점이 붙은 목록이고 레인 그래프가 없다. | compose-rust#308 | 열림 | `Canvas`의 Path 명령으로 그래프를 그린다. |
| `src/ui/cr/vcs.rs:344` `StageCheck` | 그린 네모 위에 보이지 않는 툴킷 체크박스를 얹는다. 부분 선택은 선택 안 됨으로 읽힌다. | compose-rust#767 | 열림 | 모양과 부분 상태가 있는 툴킷 `Checkbox`를 쓴다. |
| `src/ui/cr/components.rs` (`PopoverMenu`), `home.rs` (`mode_menu`) | 팝오버 메뉴의 방향키와 선택된 행 초기 포커스는 macOS에서 동작한다(2026-11-21 확인, #888). 그러나 키로 옮긴 행에 아무 표시가 없고, 560 이하의 바텀 시트에는 메뉴 키보드가 없다. | compose-rust#810, #940, #941 | 닫힘, 핀 519ffede에 있음(렌더러가 키로 옮긴 행을 표시하고 `Sheet`에서도 메뉴 키보드를 돌린다). Host가 새로 보내는 것은 없다(2026-11-25, #888) | 화면에서 표시가 보이는지, 폰 시트에서 방향키가 끝에서 돌아가는지 확인한다. 테스트 `fr_l10_4_the_focused_row_of_a_popover_menu_is_the_current_one_and_can_take_the_mark`, `fr_l10_4_arrow_keys_move_within_a_phone_bottom_sheet_menu`. |
| `src/ui/cr/home.rs` (`model_body`, `ModelRow`) | 홈 모델 선택기의 검색은 평범한 텍스트 필드이고, 행은 이름이 모델인 목록의 목록 항목이며 그려진 활성 행이 선택된 상태다. 목업은 콤보박스, 옵션 목록, `aria-activedescendant`를 쓴다([leader, 2026-11-21], #888). | compose-rust#942 | 열림 | 역할과 관계가 들어오면 검색을 활성 옵션에 묶인 콤보박스로, 행을 옵션으로 바꾼다. |
| `src/ui/cr/project.rs:457` | 스트립의 스크롤 한 걸음을 창 폭에서 구한다. | compose-rust#818 | 제거됨 (#1314) | 화살표는 누를 때 읽은 `ScrollState::viewport_size`만큼 움직인다. |
| `src/lib.rs:206`, `lib.rs:219`, `src/ide.rs:109`, `ide.rs:167`, `src/ui/coexist.rs:281` | 에디터가 `--editor`로 띄운 별도 프로세스다. | dioxus-compose#161, dioxus-compose#320 | 지움(#1228). 실제 빈틈은 compose-rust 컴포지션 안의 Dioxus 트리였고, dioxus-compose FR-55(`DioxusView`, #320)가 그것을 더한다. | 에디터를 셸 호스트의 `Window` 노드로 열고 `editor_command`를 지운다. |
| `src/ui/editor_workbench.rs:3086` | 붙여넣기와 IME 조합 핸들러가 테스트에서는 돌지만 화면에서는 돌지 않는다. | dioxus-compose#205 | 열림 | 터미널의 붙여넣기와 조합을 화면에서 확인하고 메모를 지운다. |
| `src/ui/cr/components.rs:857`, `conversation.rs:150`, `home.rs:1327`, `home.rs:1480`, `vcs.rs:809` | weight 자식에 `weight(1.0)` 앞서 `width(0.0)`을 주어 내용의 최소 폭이 자식을 넓히지 못하게 한다. 렌더러는 `fill = true` weight 자식을 몫과 최소 고유 폭 가운데 큰 쪽으로 잰다(`RenderNode.kt` `WeightedStackPolicy`, 8cf64810 1317행). Compose는 몫만 준다. 멀티 뷰 칸(`src/ui/cr/session.rs`, `PaneGrid`)에는 이 막음이 없어 640에서 오른쪽 칸이 창 밖으로 나간다(#1220 캡처 18). | compose-rust#1171 | 열림 | 각 위치의 `width(0.0)`을 지우고, 긴 줄과 이름과 설명이 상자 안에서 줄바꿈되거나 말줄임으로 끝나는지, 640의 칸이 창 안에 머무는지 화면에서 확인한다. |

### 핀에 있음, 화면 확인을 기다림

빌더가 화면 하나씩 맡는다. 지우면 그림이나 입력 동작이 바뀌므로 캡처나 실행으로 판단한다.

| 위치 | 우회 코드 | 툴킷 이슈 | 상태 | 할 일 |
|---|---|---|---|---|
| `src/ui/cr/vcs.rs`(`ChangesPane`의 `PaneLayout::Two`) | 두 칸이 따로 스크롤된다. | compose-rust#389 | 핀에 있음(`Row::equal_height`). compose-rust#766부터 높이가 고정된 스크롤 자식은 그 높이로 잰다. `vcs.rs`에서는 레이아웃 불변 조건을 적은 사실 주석과 함께 의도적으로 남겼다(`TODO(#673)` 표시 없음): 행 높이를 diff 칸의 줄바꿈된 코드의 고유 높이로 정하고, 페이지 스크롤 하나로 묶으면 파일 카드가 화면 밖으로 나간다. | 두 칸을 페이지 스크롤 하나에 넣고 `equal_height`를 쓴 캡처에서 파일 카드가 diff만큼 높고, diff를 스크롤하는 동안에도 보여야 한다. 홈 타일은 1440과 1024에서 성공 행의 세 타일이 `EmberCardSized`로 같은 높이여야 하고 `ROW_TILE_H`가 없어야 한다. |
| `src/ui/home.rs`(`CHIP_WRAP_WIDTH`) | 홈 입력창이 1100 dp 아래에서 모드 칩, 컴퓨터 칩, 보내기 버튼을 창 폭을 보고 둘째 줄에 둔다. | compose-rust#521 | 핀에 있음(`FlowRow`, `components::ChoiceRow`가 이미 쓴다). 레이아웃 불변 조건을 적은 사실 주석과 함께 의도적으로 남겼다(`TODO(#673)` 표시 없음): 이 나눔은 보내기 버튼도 옮기는데, `FlowRow`는 버튼을 칩과 함께 줄바꿈한다. 칩을 weight 상자 안의 `FlowRow`에 넣고 버튼을 그 뒤에 두어야 한다. | 칩을 `FlowRow`에 넣은 입력창을 1440, 1100, 1024, 390으로 찍어 모든 폭에서 보내기 버튼이 마지막 줄 끝에 있어야 한다. |
| `src/ui/editor_language.rs` 모듈 메모 | 스니펫 완성에 `CodeEditorHandle::insert_snippet` 연결이 필요했다. | compose-rust#556 | 핀에 있음(`CodeEditorHandle::insert_snippet`). `WidgetCommand::InsertSnippet`으로 연결됐고 `TODO(#673)` 표시는 남아 있지 않으며 에디터 창 화면 확인만 기다린다. | 에디터 창 화면에서 스니펫 탭 정지가 스니펫 세션을 여는지 확인한다. |
| `src/ui/cr/components.rs`(`EmberField`, `BareField`), `channels.rs:627`, `project.rs:371` | 필드 테두리와 12 px 안쪽 여백을 맨 필드를 감싼 상자에 그려서, 여백을 눌러도 필드에 포커스가 가지 않는다. | compose-rust#376, #375, #771 | 핀에 있음: 맨 한 줄 필드가 받은 높이 가운데에 글을 두고, `padding_each`가 필드 안쪽에 들어간다(compose-rust#771). 의도적으로 남겼다(`TODO(#673)` 표시 없음): 바깥 `Row` 테두리와 `BareField` 양옆 스페이서는 화면 검증된 `fr_l10_2_*` 일치 테스트 7개로 고정돼 있다. | 그대로 둔다. 옮기면 `BareField`를 다시 짜고 모든 필드가 바뀐다. 테두리를 필드에 둔 검색 필드를 1440과 390, 라이트와 다크로 찍어 1 px `line` 고리, 알약 끝, 높이 가운데의 플레이스홀더가 같아야 한다. |
| `src/ui/cr/components.rs`(`OptionSheet`), `session.rs`(창 순서 바꾸기, 팀원 추가) | 모달 목록이 드롭다운 팝업을 대신한다. | compose-rust#383 | 핀에 있음(`Select`, `Dropdown::closed`) | 폼 `Select`는 더 이상 쓰지 않는다. 공용 `PopoverMenu`를 연다(#888, 2026-11-25, 어디서나 한 가지 메뉴 모양). 목업에 메뉴가 없는 세션의 창 순서 바꾸기와 팀원 추가 목록에만 남는다(FR-L10.4). 테스트 `fr_l10_4_every_select_field_is_a_popover_menu_and_only_two_sheets_remain`. |
| `src/ui/cr/session.rs:5170`, `components.rs:1806` | Escape로 서랍이 닫히지 않는다. 모달은 닫기 콜백을 직접 넘긴다. | compose-rust#476 | 핀에 있음(`on_key_down`, `request_focus`) | 그대로 둔다. 키보드로 직접: 서랍을 열고 Escape를 누르면 서랍이 닫히고 포커스가 서랍을 연 버튼으로 돌아간다. 모달 시트도 같다. 캡처로는 볼 수 없다. |
| `src/ui/cr/home.rs`(`model_popover`) | 모델 팝오버의 행이 `equal_height` 대신 고정 높이를 쓴다. `equal_height` 행이 스크롤 목록을 0으로 셌기 때문이다(#849). | compose-rust#766 | 핀에 있음: 높이가 고정된 스크롤 자식은 그 높이로 잰다. 레이아웃 불변 조건을 적은 사실 주석과 함께 의도적으로 남겼다(`TODO(#673)` 표시 없음): 이 목록은 행을 채울 뿐 제 높이가 없고, 테스트 `fr_l15_model_popover_has_a_fixed_height_not_an_equal_height_row`가 고정 높이를 지킨다. | `equal_height`로 연 고르기를 1440과 390으로 찍은 캡처에서 모든 행이 보여야 한다. 그때 테스트도 함께 바꾼다. |

### 툴킷 이슈 없는 Ember 일

`ember-units/ember-client/src/app/`에 `TODO(#673)` 표시는 하나도 남아 있지 않다. `CodeText`는
`feat/673-app-todos-and-workarounds`에서 `ScrollRow`로 옮겼다(위 표 참고).

| 위치 | 메모 | 할 일 |
|---|---|---|
| `src/ui/term_pane.rs`(`PaneTerminal`) | 한 번에 500줄(`RENDER_LINES = 500`)을 `ScrollColumn`에 그린다. 현재 핀(`compose-rust a85f02de`)에서는 의도적으로 남겼다: `LazyColumn`(`compose-rust/src/ui/lazy.rs`)에 `FollowNewest`용 `scroll_state` 매개변수가 없다. | 고정된 툴킷의 `LazyColumn`에 `scroll_state` 매개변수가 생기면 옮기고 화면에서 확인한다. |

### 이슈 없는 툴킷 빈 곳

저장한 목록에 compose-rust 이슈가 없다. 리더가 이슈를 올리면 표시에 번호를 적는다. (변별 여백, 최소
높이, 읽기 전용 `TextField`의 `compose-rust#826`과 클릭 컨테이너 소유 접근성 이름의
`compose-rust#831`은 이 목록에서 올라갔고 핀에 있다.)

| 위치 | 빈 곳 | 툴킷 소스 |
|---|---|---|
| `src/ui/editor_scm.rs`(`editable_body`) | 코드 에디터의 view zone은 줄 뒤에 붙으므로(`ViewZone::after_line`) 0번 줄 위에는 둘 수 없다. diff의 첫 줄 위에서 지운 기준 줄은 첫 행의 빨간 선과 호버 목록으로 남는다. | `compose-rust/src/code.rs`(`ViewZone`), `renderer/desktop/src/renderer/CodeEditorSurface.kt:591` |
| `src/ui/cr/components.rs`(`NameThenPill`) | 자식을 제 크기로 두는 weight(Compose `weight(fill = false)`)가 없어, 한 행의 이름과 알약을 `observe_size_every_dp`로 잰다. compose-rust#778(닫힘)은 `max_width`, `max_height`, `size_in`을 들여왔지만 노드를 고정 크기로 묶을 뿐 형제가 남긴 폭으로 묶지 못한다. 표시는 `TODO(compose-rust, unfiled: a weight that leaves a child its own size)`이다. | `compose-rust/src/ui/mod.rs`(`Modifier::weight`), `renderer/desktop/src/renderer/RenderNode.kt`(`WeightedStackPolicy`) |

### 이번에 바꾸지 않은 메모

`src/ui/project.rs:12`, `src/ui/session.rs:14`, `src/ui/characters.rs:9`는 예전 Dioxus 화면의
빈 곳을 번호 없이 적는다("no clickable Row", "no back stack", "no animation"). compose-rust
화면이 아니라 모델 파일의 설명이다. 맞는 툴킷 이슈는 compose-rust#372(핀에 있음), #302(열림),
애니메이션 API(핀에 있음)다. 이 파일들을 다음에 고칠 때까지 그대로 둔다.
