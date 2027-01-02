//! One empty compose-rust window of Ember's size: what the toolkit costs without Ember (SPEC
//! NFR-L1). test-nfr-release.yml builds it against the compose-rust revision Ember pins.
#![windows_subsystem = "windows"]

use compose_rust::runtime::*;
use compose_rust::schema::Window;
use compose_rust::ui::*;

fn main() {
    compose_rust::LaunchBuilder::new()
        .with_window(
            Window::new()
                .with_title("Empty window")
                .with_size(1440, 900),
        )
        .launch(app);
}

#[Composable]
fn app() {
    Box!(modifier = Modifier.fill_max_size());
}
