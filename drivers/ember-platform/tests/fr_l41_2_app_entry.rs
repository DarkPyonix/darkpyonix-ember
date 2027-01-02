//! SPEC FR-L41.2: the install record and the OS app-list entries of an installed web-screen app.

use std::path::Path;

use ember_platform::app_entry::*;
use ember_platform::os::Os;

fn rec() -> InstallRecord {
    InstallRecord {
        id: "sales-board".into(),
        screen: "scr_01".into(),
        mode: AppMode::OnlinePage,
        title: "Sales \"Q4\" <board> & 100%".into(),
        entry: Some("report.html".into()),
        icon: Some("icon.png".into()),
        paths: vec!["/home/u/.local/share/applications/dev.darkpyonix.ember.app.sales-board.desktop".into()],
        port: None,
    }
}

#[test]
fn record_json_is_the_documented_object() {
    let mut r = rec();
    r.paths = vec!["/p".into()];
    assert_eq!(
        r.to_json(),
        r#"{"id":"sales-board","screen":"scr_01","mode":"online","title":"Sales \"Q4\" <board> & 100%","entry":"report.html","icon":"icon.png","paths":["/p"]}"#
    );
    r.entry = None;
    r.icon = None;
    r.paths.clear();
    r.mode = AppMode::OfflinePage;
    assert_eq!(
        r.to_json(),
        r#"{"id":"sales-board","screen":"scr_01","mode":"offline","title":"Sales \"Q4\" <board> & 100%","entry":null,"icon":null,"paths":[]}"#
    );
}

#[test]
fn record_json_round_trips() {
    let r = rec();
    assert_eq!(InstallRecord::from_json(&r.to_json()).unwrap(), r);
    let mut r2 = rec();
    r2.icon = None;
    r2.paths.clear();
    r2.mode = AppMode::Native;
    r2.title = "탭\t줄\n\u{1}끝".into();
    assert_eq!(InstallRecord::from_json(&r2.to_json()).unwrap(), r2);
}

#[test]
fn record_json_skips_unknown_keys_and_reads_escapes() {
    let t = r#" { "id":"a1", "screen":"s", "mode":"offline", "title":"\u00e9\ud83d\ude00", "later":"x", "icon":null } "#;
    let r = InstallRecord::from_json(t).unwrap();
    assert_eq!(r.title, "\u{e9}\u{1F600}");
    assert_eq!(r.mode, AppMode::OfflinePage);
    assert_eq!(r.icon, None);
    assert_eq!(r.entry, None);
    assert!(r.paths.is_empty());
}

#[test]
fn record_json_refuses_bad_input() {
    let json_err = |t: &str| matches!(InstallRecord::from_json(t), Err(AppEntryError::Json(_)));
    assert!(json_err(r#"{"screen":"s","mode":"online","title":"t"}"#));
    assert_eq!(
        InstallRecord::from_json(r#"{"id":"../x","screen":"s","mode":"online","title":"t"}"#),
        Err(AppEntryError::BadId)
    );
    assert!(json_err(r#"{"id":"a","screen":"s","mode":"pwa","title":"t"}"#));
    assert!(json_err(r#"{"id":"a","screen":"s","mode":"online","title":"t"} x"#));
}

#[test]
fn ids_are_lowercase_digits_and_dashes() {
    assert!(valid_id("a-1"));
    let long = "a".repeat(65);
    for bad in ["", "-a", "A", "a/b", "a.b", long.as_str()] {
        assert!(!valid_id(bad), "{bad}");
    }
}

#[test]
fn record_lives_in_the_apps_folder() {
    assert_eq!(record_path(Path::new("/d"), "x"), Path::new("/d/ember/apps/x/app.json"));
}

#[test]
fn os_entry_paths_per_platform() {
    let r = rec();
    let home = Path::new("/h");
    assert_eq!(
        os_entry_path(Os::MacOs, home, None, &r).unwrap(),
        Path::new("/h/Applications/Ember Apps/Sales _Q4_ _board_ & 100%.app")
    );
    assert_eq!(
        os_entry_path(Os::Windows, home, Some(Path::new("/ad")), &r).unwrap(),
        Path::new("/ad/Microsoft/Windows/Start Menu/Programs/Ember Apps/Sales _Q4_ _board_ & 100%.lnk")
    );
    assert_eq!(os_entry_path(Os::Windows, home, None, &r), None);
    assert_eq!(
        os_entry_path(Os::Linux, home, None, &r).unwrap(),
        Path::new("/h/.local/share/applications/dev.darkpyonix.ember.app.sales-board.desktop")
    );
    assert_eq!(os_entry_path(Os::Android, home, None, &r), None);
    assert_eq!(file_name_for(" .. "), "app");
}

#[test]
fn desktop_entry_execs_the_window_with_the_app_id() {
    let t = desktop_entry(&rec(), Path::new("/opt/My Ember/ember-web-window"), Some(Path::new("/d/icon.png")));
    assert!(t.starts_with("[Desktop Entry]\nType=Application\n"));
    assert!(t.contains("Name=Sales \"Q4\" <board> & 100%\n"));
    assert!(t.contains("Exec=\"/opt/My Ember/ember-web-window\" --app sales-board\n"));
    assert!(t.contains("Icon=/d/icon.png\n"));
    assert!(t.contains("X-Ember-App=sales-board\n"));
}

#[test]
fn mac_bundle_layout_plist_and_launcher() {
    let b = mac_bundle(Path::new("/A/X.app"));
    assert_eq!(b.info_plist, Path::new("/A/X.app/Contents/Info.plist"));
    assert_eq!(b.launcher, Path::new("/A/X.app/Contents/MacOS/ember-app"));
    assert_eq!(b.icon, Path::new("/A/X.app/Contents/Resources/app.icns"));
    let p = info_plist(&rec(), true);
    assert!(p.contains("<key>CFBundleIdentifier</key>\n\t<string>dev.darkpyonix.ember.app.sales-board</string>"));
    assert!(p.contains("<string>Sales &quot;Q4&quot; &lt;board&gt; &amp; 100%</string>"));
    assert!(p.contains("<key>CFBundleExecutable</key>\n\t<string>ember-app</string>"));
    assert!(p.contains("CFBundleIconFile"));
    assert!(!info_plist(&rec(), false).contains("CFBundleIconFile"));
    assert_eq!(
        mac_launcher_script(&rec(), Path::new("/Applications/Ember.app/Contents/MacOS/it's")),
        "#!/bin/sh\nexec '/Applications/Ember.app/Contents/MacOS/it'\\''s' '--app' 'sales-board'\n"
    );
}

#[test]
fn windows_shortcut_targets_the_window() {
    let s = windows_shortcut(&rec(), Path::new("C:/Ember/ember-web-window.exe"), None);
    assert_eq!(s.arguments, "--app sales-board");
    assert_eq!(s.app_user_model_id, "dev.darkpyonix.ember.app.sales-board");
    assert_eq!(s.description, rec().title);
    assert_eq!(launch_args("x"), vec!["--app".to_string(), "x".to_string()]);
}
