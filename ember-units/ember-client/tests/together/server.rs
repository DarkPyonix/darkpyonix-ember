//! The tests that run the real server binary, `EMBER_SERVER_BIN`, and the hub's, as one program
//! (SPEC FR-D6). Each file is a module.

#[path = "../server_bin/mod.rs"]
mod server_bin;

#[path = "../fr_d1_server_bin_start.rs"]
mod fr_d1_server_bin_start;
#[path = "../fr_f_transfer_client.rs"]
mod fr_f_transfer_client;
#[path = "../fr_f14_transfer_to_computer.rs"]
mod fr_f14_transfer_to_computer;
#[path = "../fr_f8_received_download.rs"]
mod fr_f8_received_download;
#[path = "../fr_l38_tools_live.rs"]
mod fr_l38_tools_live;
#[path = "../fr_n9_device_editor.rs"]
mod fr_n9_device_editor;
#[path = "../fr_n9_device_link.rs"]
mod fr_n9_device_link;
#[path = "../fr_n9_device_terminals.rs"]
mod fr_n9_device_terminals;
#[path = "../fr_n9_editor_terminals.rs"]
mod fr_n9_editor_terminals;
#[path = "../fr_n9_hub_pairing.rs"]
mod fr_n9_hub_pairing;
#[path = "../fr_w4d_fs_watch_client.rs"]
mod fr_w4d_fs_watch_client;
#[path = "../letify_e2e_client.rs"]
mod letify_e2e_client;
#[path = "../schedules_flow.rs"]
mod schedules_flow;
#[path = "../server_flow.rs"]
mod server_flow;
#[path = "../transport_flow.rs"]
mod transport_flow;
