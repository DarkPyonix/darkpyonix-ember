//! The tests of the editor core, the Code-OSS client, the gateway and the bridge as one program
//! (SPEC FR-D6). None starts a server; each file is a module.

#[path = "../connect_and_fallback.rs"]
mod connect_and_fallback;
#[path = "../editor_fr_l31_save_states.rs"]
mod editor_fr_l31_save_states;
#[path = "../engine_flow.rs"]
mod engine_flow;
#[path = "../explorer_paths.rs"]
mod explorer_paths;
#[path = "../fr_e6_fixtures_stay_out_of_the_product.rs"]
mod fr_e6_fixtures_stay_out_of_the_product;
#[path = "../fr_e6_textmate_golden.rs"]
mod fr_e6_textmate_golden;
#[path = "../fr_e6_textmate_interpreter.rs"]
mod fr_e6_textmate_interpreter;
#[path = "../fr_e6_textmate_loader.rs"]
mod fr_e6_textmate_loader;
#[path = "../fr_e6_textmate_selector.rs"]
mod fr_e6_textmate_selector;
#[path = "../fr_e6_textmate_session.rs"]
mod fr_e6_textmate_session;
#[path = "../fr_e6_textmate_tokens.rs"]
mod fr_e6_textmate_tokens;
#[path = "../fr_e7_search_flow.rs"]
mod fr_e7_search_flow;
#[path = "../fr_e8_webview_decode.rs"]
mod fr_e8_webview_decode;
#[path = "../fr_e8_webviews.rs"]
mod fr_e8_webviews;
#[path = "../fr_e9_check_exists_and_commands.rs"]
mod fr_e9_check_exists_and_commands;
#[path = "../fr_e9_protocol_records.rs"]
mod fr_e9_protocol_records;
#[path = "../fr_l31_13_language_features.rs"]
mod fr_l31_13_language_features;
#[path = "../fr_l31_14_extensions.rs"]
mod fr_l31_14_extensions;
#[path = "../fr_l31_17_format_on_save.rs"]
mod fr_l31_17_format_on_save;
#[path = "../fr_l31_18_workspace_trust.rs"]
mod fr_l31_18_workspace_trust;
#[path = "../fr_l31_42_debug_session.rs"]
mod fr_l31_42_debug_session;
#[path = "../fr_l31_42_problem_matchers.rs"]
mod fr_l31_42_problem_matchers;
#[path = "../fr_l31_6_dataloss.rs"]
mod fr_l31_6_dataloss;
#[path = "../fr_l31_7_format.rs"]
mod fr_l31_7_format;
#[path = "../fr_l31_indentation.rs"]
mod fr_l31_indentation;
#[path = "../fr_w5b_gateway.rs"]
mod fr_w5b_gateway;
#[path = "../main_thread_secret_state.rs"]
mod main_thread_secret_state;
#[path = "../main_thread_storage.rs"]
mod main_thread_storage;
#[path = "../widget_bridge.rs"]
mod widget_bridge;
