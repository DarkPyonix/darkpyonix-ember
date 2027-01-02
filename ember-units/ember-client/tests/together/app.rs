//! The tests of the app and the client core as one program (SPEC FR-D6). Each file is a module.
//! None starts another program: a program being started holds this one's open files for a moment,
//! so a lock just let go (FR-P8, FR-L31.6) would still read as taken.

#[path = "../app_fr_l31_17_settings.rs"]
mod app_fr_l31_17_settings;
#[path = "../app_fr_l31_save_states.rs"]
mod app_fr_l31_save_states;
#[path = "../channels_auth.rs"]
mod channels_auth;
#[path = "../editor.rs"]
mod editor;
#[path = "../editor_fr_l31_17_settings.rs"]
mod editor_fr_l31_17_settings;
#[path = "../editor_status.rs"]
mod editor_status;
#[path = "../find.rs"]
mod find;
#[path = "../fonts.rs"]
mod fonts;
#[path = "../fr_d5_cli.rs"]
mod fr_d5_cli;
#[path = "../fr_l31_12_find.rs"]
mod fr_l31_12_find;
#[path = "../fr_l31_19_terminal_errors.rs"]
mod fr_l31_19_terminal_errors;
#[path = "../fr_l31_hot_exit.rs"]
mod fr_l31_hot_exit;
#[path = "../fr_l38_tools_register.rs"]
mod fr_l38_tools_register;
#[path = "../fr_l40_logo_use.rs"]
mod fr_l40_logo_use;
#[path = "../fr_l41_2_app_icon.rs"]
mod fr_l41_2_app_icon;
#[path = "../fr_p6_terminal_tabs.rs"]
mod fr_p6_terminal_tabs;
#[path = "../fr_p8_open_windows.rs"]
mod fr_p8_open_windows;
#[path = "../fr_p8_window_port.rs"]
mod fr_p8_window_port;
#[path = "../fr_s11_push_unauthorized.rs"]
mod fr_s11_push_unauthorized;
#[path = "../fr_s11_tls_sockets.rs"]
mod fr_s11_tls_sockets;
#[path = "../fr_s21_web_wire.rs"]
mod fr_s21_web_wire;
#[path = "../fr_s27_owner_preferences.rs"]
mod fr_s27_owner_preferences;
#[path = "../fr_s9_token_reread.rs"]
mod fr_s9_token_reread;
#[path = "../git_flow.rs"]
mod git_flow;
#[path = "../palette.rs"]
mod palette;
#[path = "../windows_exe_icon.rs"]
mod windows_exe_icon;
