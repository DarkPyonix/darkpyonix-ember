//! The "업데이트" section of the settings sheet (SPEC NFR-R2, #880): the running version, where
//! the update check stands, 업데이트 확인, and 업데이트 후 다시 시작 once an update is
//! downloaded, or 다운로드 페이지 when the app could not replace itself. Logic and texts in `crate::app::self_update`.

#![allow(non_snake_case)]

use compose_rust::ui::Modifier;
use compose_rust::{Alignment, TypeRole};

use super::components::{AppButton, ButtonKind, InsetPanel, Label, Txt};
use super::theme::*;
use crate::app::self_update::{
    self, can_check, can_download_by_hand, can_restart, state_text, UpdateState, CHECK_LABEL, DOWNLOAD_PAGE_LABEL,
    RELEASE_PAGE, RESTART_LABEL, RUNNING_VERSION, VERSION_LABEL,
};
use crate::app::services::try_services;
use crate::app::ui::coexist::shared_ui;

pub use crate::app::self_update::{SUBTITLE, TITLE};

pub fn SelfUpdateSection() {
    let p = ember_theme().palette;
    let state = shared_ui().self_update.get();
    let line = state_text(&state);
    let line_color = if matches!(state, UpdateState::Failed { .. }) { p.red.strong } else { p.text_2 };

    InsetPanel(true, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(24.0), {
                    Label(VERSION_LABEL, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                    Txt(RUNNING_VERSION, TypeRole::Mono, Some(paint(p.text)), Some(1), None, None, None);
                }) };
            Label(&line, Fs::Xs, Weight::Regular, Some(paint(line_color)), Some(3));
        }) };
    });

    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, {
        AppButton(CHECK_LABEL, None, ButtonKind::Default, true, can_check(&state), false, || {
            if let Some(s) = try_services() {
                self_update::request_check(s.rt.handle());
            }
        });
        if can_restart(&state) {
            AppButton(RESTART_LABEL, None, ButtonKind::Primary, true, true, false, || {
                // Prefs and cache are written before Velopack replaces the app.
                self_update::request_apply(|| {
                    let _ = crate::app::shutdown();
                });
            });
        }
        if can_download_by_hand(&state) {
            AppButton(DOWNLOAD_PAGE_LABEL, None, ButtonKind::Primary, true, true, false, || {
                if let Some(s) = try_services() {
                    s.rt.handle().spawn_blocking(|| {
                        if let Err(e) = ember_platform::open::url(RELEASE_PAGE) {
                            tracing::warn!("the download page did not open: {e}");
                            super::notice::post("다운로드 페이지를 열지 못했습니다.");
                        }
                    });
                }
            });
        }
    }) };
}
