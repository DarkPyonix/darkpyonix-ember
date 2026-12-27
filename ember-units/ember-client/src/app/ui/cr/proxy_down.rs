//! The question about a profile's model proxy that does not answer (FR-U6, #1668). The agents of
//! such a profile cannot reach a model, and they never fall back to the harness's own address by
//! themselves, so the app says it as soon as it is connected and offers to turn the proxy off.

#![allow(non_snake_case)]

use compose_rust::ui::Modifier;

use super::components::{AppButton, ButtonKind, EmberSheet, Label, SheetFooter};
use super::theme::*;
use crate::app::ui::coexist::shared_ui;
use crate::core::api::{ApiError, DownProxy};

const TITLE: &str = "프록시에 닿지 않습니다";
const TURN_OFF: &str = "끄기";
const LATER: &str = "나중에";

/// The one to ask about: the first that was not put off.
fn asked(down: &[DownProxy], later: &[DownProxy]) -> Option<DownProxy> {
    down.iter().find(|p| !later.contains(p)).cloned()
}

/// Composed once, in the shell.
pub fn ProxyDownSheet() {
    let ui = shared_ui();
    let Some(p) = asked(&ui.proxy_down.get(), &ui.proxy_down_later.get()) else { return };
    let muted = Some(paint(ember_theme().palette.muted));
    let later = {
        let p = p.clone();
        move || put_off(p.clone())
    };
    EmberSheet(TITLE, true, later.clone(), None, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
            Label(&format!("프로필 '{}'의 에이전트가 모델에 연결할 수 없습니다.", p.name), Fs::Sm, Weight::Medium, None, Some(4));
            Label(&p.proxy, Fs::Sm, Weight::Regular, None, Some(2));
            Label("끄면 다음에 시작하는 에이전트부터 하네스의 원래 주소를 씁니다. 저장한 프록시 키는 함께 지워집니다. 계속 쓰려면 프록시를 켜 주세요.", Fs::Xs, Weight::Regular, muted, Some(6));
        }) };
        SheetFooter(|| {
            AppButton(LATER, None, ButtonKind::Default, true, true, false, later.clone());
            let p = p.clone();
            AppButton(TURN_OFF, None, ButtonKind::Primary, true, true, false, move || turn_off(p.clone()));
        });
    });
}

fn put_off(p: DownProxy) {
    shared_ui().proxy_down_later.update(|later| later.push(p));
}

/// Turns the proxy off when the profile still names this address: it may have changed since.
fn turn_off(p: DownProxy) {
    shared_ui().proxy_down.update(|down| down.retain(|d| *d != p));
    crate::app::services::run_shared(
        async move {
            let s = crate::app::services::services();
            let api = s.client.api();
            let work = async {
                let stored = api.agent_profiles().await?.into_iter().find(|x| x.id == p.id && x.proxy.as_ref() == Some(&p.proxy));
                if let Some(mut profile) = stored {
                    profile.proxy = None;
                    profile.proxy_provider = None;
                    api.put_agent_profile(&profile).await?;
                }
                Ok(())
            };
            let done: Result<(), ApiError> = work.await;
            crate::app::bridge::refresh_agent_settings(s).await;
            crate::app::bridge::check_proxies(s);
            done.err().map(|e| crate::app::ui::agents::server_error_status(&e))
        },
        |failed| {
            if let Some(status) = failed {
                super::notice::post(&format!("프록시를 끄지 못했습니다. {}", crate::app::ui::agents::account_error_ko(status)));
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::protocol::decode_batch;
    use compose_rust::{Host, Recomposer};

    fn down(id: &str, proxy: &str) -> DownProxy {
        DownProxy { id: id.into(), name: format!("프로필 {id}"), proxy: proxy.into() }
    }

    fn shown() -> String {
        let mut host = Host::new(|| Box::new(Recomposer::new(ProxyDownSheet)));
        let mut text: String = decode_batch(host.rebuild().expect("rebuild")).expect("decode").iter().map(|m| format!("{m:?}")).collect();
        for _ in 0..2 {
            let batch = decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode");
            text.extend(batch.iter().map(|m| format!("{m:?}")));
        }
        text
    }

    #[test]
    fn fr_u6_a_proxy_that_does_not_answer_is_asked_about_until_it_is_put_off() {
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        ui.proxy_down_later.set(Vec::new());
        ui.proxy_down.set(Vec::new());
        assert!(!shown().contains(TITLE));

        let (a, b) = (down("a", "http://127.0.0.1:4000"), down("b", "http://127.0.0.1:4001"));
        ui.proxy_down.set(vec![a.clone(), b.clone()]);
        let text = shown();
        for want in [TITLE, TURN_OFF, LATER, "프로필 a", "http://127.0.0.1:4000"] {
            assert!(text.contains(want), "{want}: {text}");
        }
        put_off(a.clone());
        let text = shown();
        assert!(text.contains("프로필 b") && !text.contains("프로필 a"), "{text}");
        put_off(b);
        assert!(!shown().contains(TITLE));
        // Another address of the same profile is a new question.
        ui.proxy_down.set(vec![down("a", "http://127.0.0.1:9")]);
        assert!(shown().contains("http://127.0.0.1:9"));
        ui.proxy_down.set(Vec::new());
        ui.proxy_down_later.set(Vec::new());
    }
}
