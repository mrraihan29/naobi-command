//! System commands, quicklinks and the calculator through the public engine, with a fake `SystemOps`.
use naobi_core::db::Db;
use naobi_core::effect::{Effect, LaunchTarget};
use naobi_core::quicklink::Quicklink;
use naobi_core::settings::Settings;
use naobi_core::ui::{Key, KeyChord, Screen, UiEvent};
use naobi_launcher::frecency::Frecency;
use naobi_launcher::providers::calc::CalcSource;
use naobi_launcher::providers::quicklink::{QuicklinkSet, QuicklinkSource};
use naobi_launcher::providers::system::{SystemCommand, SystemOps, SystemSource};
use naobi_launcher::{Clock, Launcher};
use std::sync::{Arc, Mutex};

struct Zero;
impl Clock for Zero {
    fn now_ms(&self) -> i64 {
        1_000_000_000_000
    }
}

/// Records every command it is asked to run; `fail` makes it answer with an error.
#[derive(Default)]
struct FakeOps {
    ran: Mutex<Vec<SystemCommand>>,
    fail: bool,
    local_ip: Option<String>,
}

impl SystemOps for FakeOps {
    fn run(&self, command: SystemCommand) -> Result<Option<String>, String> {
        self.ran
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(command);
        if self.fail {
            return Err("Windows refused the command.".into());
        }
        if command == SystemCommand::CopyLocalIp {
            return self
                .local_ip
                .clone()
                .map(Some)
                .ok_or_else(|| "No active local IP address found.".to_owned());
        }
        Ok(None)
    }
}

impl FakeOps {
    fn ran(&self) -> Vec<SystemCommand> {
        self.ran.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

struct Rig {
    launcher: Launcher,
    ops: Arc<FakeOps>,
    links: QuicklinkSet,
}

fn rig_with(ops: FakeOps) -> Rig {
    let ops = Arc::new(ops);
    let links = QuicklinkSet::default();
    links.set(Settings::default().quicklinks);
    let db = Db::open_in_memory().unwrap_or_else(|e| panic!("db: {e}"));
    let frecency = Frecency::open(db, 0).unwrap_or_else(|e| panic!("frecency: {e}"));
    let launcher = Launcher::new(
        vec![
            Box::new(CalcSource::default()),
            Box::new(QuicklinkSource::new(links.clone())),
            Box::new(SystemSource::new(ops.clone())),
        ],
        Vec::new(),
        frecency,
        Box::new(Zero),
    );
    Rig {
        launcher,
        ops,
        links,
    }
}

fn rig() -> Rig {
    rig_with(FakeOps::default())
}

fn enter() -> UiEvent {
    UiEvent::Key(KeyChord {
        key: Key::Enter,
        ctrl: false,
        shift: false,
        alt: false,
    })
}

fn titles(s: &Screen) -> Vec<String> {
    s.sections
        .iter()
        .flat_map(|sec| sec.rows.iter().map(|r| r.title.clone()))
        .collect()
}

fn type_text(l: &mut Launcher, text: &str) {
    l.handle(UiEvent::TextChanged(text.into()));
}

// @R-020
#[test]
fn r020_single_enter_arms_second_executes() {
    let mut r = rig();
    type_text(&mut r.launcher, "restart");
    assert_eq!(titles(&r.launcher.screen())[0], "Restart");
    assert_eq!(
        r.launcher.handle(enter()),
        vec![],
        "the first Enter only arms"
    );
    assert!(r.ops.ran().is_empty(), "nothing ran yet");
    assert!(r.launcher.screen().sections[0].rows[0].armed);
    assert_eq!(
        r.launcher.screen().footer.primary.as_deref(),
        Some("Confirm")
    );
    assert_eq!(r.launcher.handle(enter()), vec![Effect::Hide]);
    assert_eq!(r.ops.ran(), vec![SystemCommand::Restart]);
}

// @R-020
#[test]
fn r020_only_the_four_destructive_commands_need_a_second_enter() {
    let armed: Vec<_> = SystemCommand::ALL
        .into_iter()
        .filter(|c| c.armed())
        .collect();
    assert_eq!(
        armed,
        vec![
            SystemCommand::Restart,
            SystemCommand::RestartFrontmostApp,
            SystemCommand::ShutDown,
            SystemCommand::SignOut,
            SystemCommand::EmptyRecycleBin
        ]
    );
    // The others run on the first Enter.
    for (text, command) in [
        ("lock", SystemCommand::Lock),
        ("hibernate", SystemCommand::Hibernate),
        ("toggle dark", SystemCommand::ToggleDarkMode),
        ("windows settings", SystemCommand::OpenWindowsSettings),
    ] {
        let mut r = rig();
        type_text(&mut r.launcher, text);
        assert_eq!(r.launcher.handle(enter()), vec![Effect::Hide], "{text}");
        assert_eq!(r.ops.ran(), vec![command], "{text}");
    }
}

// @R-020
#[test]
fn r020_a_failed_command_shows_a_notice_and_keeps_the_launcher_open() {
    let mut r = rig_with(FakeOps {
        fail: true,
        ..FakeOps::default()
    });
    type_text(&mut r.launcher, "lock");
    let effects = r.launcher.handle(enter());
    assert!(
        matches!(effects.as_slice(), [Effect::Notice(n)] if n.subject == "Lock"),
        "{effects:?}"
    );
}

// @D-024
#[test]
fn d024_catalog_contains_listed_commands_only() {
    let ids: Vec<_> = SystemCommand::ALL.iter().map(|c| c.id()).collect();
    assert_eq!(
        ids,
        vec![
            "sys.lock",
            "sys.sleep",
            "sys.sleep_displays",
            "sys.hibernate",
            "sys.restart",
            "sys.restart_frontmost_app",
            "sys.shut_down",
            "sys.sign_out",
            "sys.empty_recycle_bin",
            "sys.toggle_dark_mode",
            "sys.toggle_mute",
            "sys.volume_0",
            "sys.volume_25",
            "sys.volume_50",
            "sys.volume_75",
            "sys.volume_100",
            "sys.copy_local_ip",
            "sys.open_windows_settings",
            "sys.open_night_light_settings",
            "sys.open_sound_settings",
            "sys.open_wifi_settings",
            "sys.open_bluetooth_settings",
            "sys.open_settings_file",
            "sys.pause_hotkeys",
            "sys.quit",
        ]
    );
    // The catalog has no run-as-administrator or any phase-2 command.
    assert!(!ids
        .iter()
        .any(|id| id.contains("admin") || id.contains("elevat")));
    // The titles are what the Owner types, including the three app-level commands.
    let titles: Vec<_> = SystemCommand::ALL.iter().map(|c| c.title()).collect();
    assert!(titles.contains(&"Open Settings File") && titles.contains(&"Pause Hotkeys"));
    assert!(titles.contains(&"Quit Naobi Command"));
}

// @R-020
#[test]
fn ticket8_safe_system_commands_search_and_execute() {
    for (query, command) in [
        ("sleep displays", SystemCommand::SleepDisplays),
        ("toggle mute", SystemCommand::ToggleMute),
        ("volume 0", SystemCommand::Volume0),
        ("volume 25", SystemCommand::Volume25),
        ("volume 50", SystemCommand::Volume50),
        ("volume 75", SystemCommand::Volume75),
        ("volume 100", SystemCommand::Volume100),
        ("night light", SystemCommand::OpenNightLightSettings),
        ("sound settings", SystemCommand::OpenSoundSettings),
        ("wi-fi", SystemCommand::OpenWifiSettings),
        ("bluetooth", SystemCommand::OpenBluetoothSettings),
    ] {
        let mut r = rig();
        type_text(&mut r.launcher, query);
        assert_eq!(r.launcher.handle(enter()), vec![Effect::Hide], "{query}");
        assert_eq!(r.ops.ran(), vec![command], "{query}");
    }

    let mut r = rig_with(FakeOps {
        local_ip: Some("192.168.1.42".into()),
        ..FakeOps::default()
    });
    type_text(&mut r.launcher, "copy local ip");
    assert_eq!(
        r.launcher.handle(enter()),
        vec![Effect::CopyText("192.168.1.42".into()), Effect::Hide]
    );
    assert_eq!(r.ops.ran(), vec![SystemCommand::CopyLocalIp]);

    let mut r = rig();
    type_text(&mut r.launcher, "copy local ip");
    let effects = r.launcher.handle(enter());
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Notice(n)]
                if n.subject == "Copy Local IP"
                    && n.message == "No active local IP address found."
        ),
        "{effects:?}"
    );
}

// @R-021
#[test]
fn r021_gh_react_native_opens_url_with_percent20() {
    let mut r = rig();
    type_text(&mut r.launcher, "gh react native");
    let s = r.launcher.screen();
    assert_eq!(titles(&s)[0], "Search GitHub for react native");
    assert_eq!(
        s.sections[0].rows[0].subtitle,
        "https://github.com/search?q=react%20native"
    );
    assert_eq!(
        r.launcher.handle(enter()),
        vec![
            Effect::Launch(LaunchTarget::Url(
                "https://github.com/search?q=react%20native".into()
            )),
            Effect::Hide
        ]
    );
}

// @R-021
#[test]
fn r021_an_edited_alias_works_after_the_settings_reload() {
    let mut r = rig();
    type_text(&mut r.launcher, "docs tokio");
    // No `docs` alias yet: only the last-row fallback (R-034) is a Search row.
    let searches: Vec<String> = titles(&r.launcher.screen())
        .into_iter()
        .filter(|t| t.starts_with("Search"))
        .collect();
    assert_eq!(searches, vec!["Search Google for docs tokio"]);
    assert_eq!(
        titles(&r.launcher.screen()).last().map(String::as_str),
        Some("Search Google for docs tokio")
    );
    r.links.set(vec![Quicklink {
        name: "Docs".into(),
        alias: "docs".into(),
        url: "https://docs.rs/releases/search?query={query}".into(),
    }]);
    r.launcher.refresh_sources();
    assert_eq!(titles(&r.launcher.screen())[0], "Search Docs for tokio");
    // The old defaults are gone with the reload.
    type_text(&mut r.launcher, "gh react");
    assert!(titles(&r.launcher.screen())
        .iter()
        .all(|t| !t.starts_with("Search")));
    // A bare alias, or an alias with nothing to search for, shows no quicklink row.
    type_text(&mut r.launcher, "docs");
    assert!(titles(&r.launcher.screen())
        .iter()
        .all(|t| !t.starts_with("Search")));
}

// @R-021
#[test]
fn r021_a_quicklink_removed_before_enter_is_a_notice_not_a_launch() {
    let mut r = rig();
    type_text(&mut r.launcher, "g tokio");
    r.links.set(Vec::new());
    let effects = r.launcher.handle(enter());
    assert!(
        matches!(effects.as_slice(), [Effect::Notice(n)] if n.subject == "Quicklink"),
        "{effects:?}"
    );
}

fn search_titles(l: &Launcher) -> Vec<String> {
    titles(&l.screen())
        .into_iter()
        .filter(|t| t.starts_with("Search"))
        .collect()
}

// @R-034
#[test]
fn r034_text_without_an_alias_lists_one_google_row_that_opens_the_default_browser() {
    let mut r = rig();
    type_text(&mut r.launcher, "claude update terbaru");
    let s = r.launcher.screen();
    assert_eq!(titles(&s), vec!["Search Google for claude update terbaru"]);
    assert_eq!(
        s.sections[0].rows[0].subtitle,
        "https://www.google.com/search?q=claude%20update%20terbaru"
    );
    assert_eq!(
        r.launcher.handle(enter()),
        vec![
            Effect::Launch(LaunchTarget::Url(
                "https://www.google.com/search?q=claude%20update%20terbaru".into()
            )),
            Effect::Hide
        ]
    );
}

// @R-034
#[test]
fn r034_empty_or_blank_text_lists_no_fallback_row() {
    let mut r = rig();
    type_text(&mut r.launcher, "");
    assert!(search_titles(&r.launcher).is_empty());
    type_text(&mut r.launcher, "   ");
    assert!(search_titles(&r.launcher).is_empty());
}

// @R-034
#[test]
fn r034_a_first_word_that_is_an_alias_lists_no_fallback_row() {
    let mut r = rig();
    for bare in ["g", "gh", "G"] {
        type_text(&mut r.launcher, bare);
        assert!(search_titles(&r.launcher).is_empty(), "{bare}");
    }
    type_text(&mut r.launcher, "G foo");
    assert_eq!(search_titles(&r.launcher), vec!["Search Google for foo"]);
    type_text(&mut r.launcher, "gh react");
    assert_eq!(search_titles(&r.launcher), vec!["Search GitHub for react"]);
}

// @R-034
#[test]
fn r034_without_a_g_quicklink_there_is_no_row_and_an_edited_g_is_used() {
    let mut r = rig();
    r.links.set(vec![Quicklink {
        name: "Docs".into(),
        alias: "docs".into(),
        url: "https://docs.rs/search?query={query}".into(),
    }]);
    r.launcher.refresh_sources();
    type_text(&mut r.launcher, "tokio runtime");
    assert!(search_titles(&r.launcher).is_empty());

    r.links.set(vec![Quicklink {
        name: "Bing".into(),
        alias: "g".into(),
        url: "https://www.bing.com/search?q={query}".into(),
    }]);
    r.launcher.refresh_sources();
    assert_eq!(
        search_titles(&r.launcher),
        vec!["Search Bing for tokio runtime"]
    );
    assert_eq!(
        r.launcher.handle(enter()),
        vec![
            Effect::Launch(LaunchTarget::Url(
                "https://www.bing.com/search?q=tokio%20runtime".into()
            )),
            Effect::Hide
        ]
    );
}

// @R-034
#[test]
fn r034_g_removed_before_enter_gives_the_static_notice_without_the_query() {
    let mut r = rig();
    type_text(&mut r.launcher, "secret words");
    r.links.set(Vec::new());
    let effects = r.launcher.handle(enter());
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Notice(n)]
                if n.subject == "Quicklink" && n.message == "That quicklink is no longer defined."
        ),
        "{effects:?}"
    );
}

// @R-034
#[test]
fn r034_enter_on_the_fallback_row_records_no_frecency_and_the_row_is_a_quicklink_row() {
    let path = std::env::temp_dir().join(format!("naobi-r034-frec-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let db = Db::open(&path, || [3; 16]).unwrap_or_else(|e| panic!("db: {e}"));
    let frecency = Frecency::open(db, 0).unwrap_or_else(|e| panic!("frecency: {e}"));
    let links = QuicklinkSet::default();
    links.set(Settings::default().quicklinks);
    let mut l = Launcher::new(
        vec![Box::new(QuicklinkSource::new(links))],
        Vec::new(),
        frecency,
        Box::new(Zero),
    );
    type_text(&mut l, "private words");
    let row = &l.screen().sections[0].rows[0];
    assert_eq!(row.kind, "Quicklink");
    assert_eq!(row.icon_key.as_deref(), Some("g:quicklink"));
    assert!(row.mono_subtitle);
    assert!(matches!(
        l.handle(enter()).as_slice(),
        [Effect::Launch(LaunchTarget::Url(_)), Effect::Hide]
    ));
    drop(l);
    let conn = rusqlite::Connection::open(&path).unwrap_or_else(|e| panic!("conn: {e}"));
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM frecency", [], |r| r.get(0))
        .unwrap_or(-1);
    assert_eq!(n, 0);
    drop(conn);
    let _ = std::fs::remove_file(&path);
}

// @R-014
#[test]
fn r014_enter_copies_result_text() {
    let mut r = rig();
    type_text(&mut r.launcher, "2^10 + 15%");
    let s = r.launcher.screen();
    assert_eq!(titles(&s)[0], "1177.6");
    assert!(s.sections[0].rows[0].calculator);
    assert_eq!(s.sections[0].rows[0].subtitle, "2^10 + 15%");
    assert_eq!(s.footer.primary.as_deref(), Some("Copy"));
    assert_eq!(
        r.launcher.handle(enter()),
        vec![Effect::CopyText("1177.6".into()), Effect::Hide]
    );
}

// @R-014
#[test]
fn r014_calculator_row_hidden_for_bare_number() {
    let mut r = rig();
    for text in ["42", "3.14", "hello", "1/0", "7 / 0", "lock"] {
        type_text(&mut r.launcher, text);
        let s = r.launcher.screen();
        assert!(
            s.sections
                .iter()
                .flat_map(|sec| &sec.rows)
                .all(|row| !row.calculator),
            "{text} shows a calculator row"
        );
    }
}

// @R-014
#[test]
fn r014_unit_conversion_and_hex_copy_their_text() {
    let mut r = rig();
    type_text(&mut r.launcher, "255 to hex");
    assert_eq!(
        r.launcher.handle(enter()),
        vec![Effect::CopyText("0xFF".into()), Effect::Hide]
    );
}

struct Tick(Arc<std::sync::atomic::AtomicI64>);
impl Clock for Tick {
    fn now_ms(&self) -> i64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

// @R-020
#[test]
fn r020_a_double_click_arms_but_does_not_confirm_a_click_later_does() {
    use std::sync::atomic::{AtomicI64, Ordering};
    let ops = Arc::new(FakeOps::default());
    let now = Arc::new(AtomicI64::new(1_000_000_000_000));
    let db = Db::open_in_memory().unwrap_or_else(|e| panic!("db: {e}"));
    let frecency = Frecency::open(db, 0).unwrap_or_else(|e| panic!("frecency: {e}"));
    let mut l = Launcher::new(
        vec![Box::new(SystemSource::new(ops.clone()))],
        Vec::new(),
        frecency,
        Box::new(Tick(now.clone())),
    );
    type_text(&mut l, "restart");
    l.handle(UiEvent::RowActivated(0));
    assert!(l.screen().sections[0].rows[0].armed, "the first click arms");
    // The second click of a double click, 100 ms later: nothing runs, it stays armed.
    now.fetch_add(100, Ordering::SeqCst);
    assert_eq!(l.handle(UiEvent::RowActivated(0)), vec![]);
    assert!(ops.ran().is_empty());
    assert!(l.screen().sections[0].rows[0].armed, "still armed");
    // A deliberate second click after the guard confirms.
    now.fetch_add(500, Ordering::SeqCst);
    assert_eq!(l.handle(UiEvent::RowActivated(0)), vec![Effect::Hide]);
    assert_eq!(ops.ran(), vec![SystemCommand::Restart]);
}

// @R-020
#[test]
fn r020_a_click_while_the_action_panel_is_open_does_not_run_the_row_under_it() {
    let mut r = rig();
    type_text(&mut r.launcher, "lock");
    // Ctrl+K opens the action panel.
    r.launcher.handle(UiEvent::Key(KeyChord {
        key: Key::K,
        ctrl: true,
        shift: false,
        alt: false,
    }));
    assert!(r.launcher.screen().action_panel.is_some());
    assert_eq!(r.launcher.handle(UiEvent::RowActivated(0)), vec![]);
    assert!(r.ops.ran().is_empty());
}

// @R-014
#[test]
fn t4_timezone_date_and_epoch_copy_on_enter() {
    // 2026-11-20T17:02:32Z
    const NOW_MS: i64 = 1_795_194_152_000;
    let db = Db::open_in_memory().unwrap_or_else(|e| panic!("db: {e}"));
    let frecency = Frecency::open(db, 0).unwrap_or_else(|e| panic!("frecency: {e}"));
    let mut l = Launcher::new(
        vec![Box::new(CalcSource::with_now(|| NOW_MS))],
        Vec::new(),
        frecency,
        Box::new(Zero),
    );

    for (query, expected) in [
        ("5pm est in wib", "05:00 WIB (+1d, UTC+7)"),
        ("time in tokyo", "2026-11-21 02:02 JST (UTC+9)"),
        ("days until 31 dec", "41 days"),
        ("today + 14 days", "2026-12-04"),
        ("1700000000", "2023-11-14T22:13:20Z"),
        ("2023-11-14T22:13:20Z", "1700000000"),
    ] {
        type_text(&mut l, query);
        let s = l.screen();
        assert_eq!(titles(&s)[0], expected, "query {query:?}");
        assert!(s.sections[0].rows[0].calculator, "query {query:?}");
        assert_eq!(
            l.handle(enter()),
            vec![Effect::CopyText(expected.into()), Effect::Hide],
            "enter on {query:?}"
        );
        l.show_root();
    }

    type_text(&mut l, "42");
    assert!(titles(&l.screen()).is_empty(), "bare 42 shows no calc row");
}

#[test]
fn t26_windows_settings_catalog_and_terminal_profiles() {
    use naobi_core::command::{CommandSource, Cx, Outcome, Query};
    use naobi_core::ids::{ActionId, ItemId};
    use naobi_launcher::providers::ms_settings::WindowsSettingsSource;
    use naobi_launcher::providers::terminal::{discover_settings_paths, TerminalSource};

    let settings = WindowsSettingsSource::new();
    let rows = settings.items(&Query::default());
    assert!(
        rows.len() >= 50,
        "full ms-settings catalog has 50+ entries, got {}",
        rows.len()
    );
    assert!(rows
        .iter()
        .all(|i| i.id.0.starts_with("winset:ms-settings:")));
    assert_eq!(
        settings.run(
            &ItemId("winset:ms-settings:storagesense".into()),
            ActionId("open".into()),
            &mut Cx::default()
        ),
        Outcome::Effects(vec![
            Effect::Launch(LaunchTarget::ShellItem("ms-settings:storagesense".into())),
            Effect::Hide,
        ])
    );

    // Missing or malformed Windows Terminal files silently yield empty.
    let tmp = std::env::temp_dir().join(format!("naobi-wt-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(discover_settings_paths(&tmp).is_empty());
    assert!(TerminalSource::from_paths(&[tmp.join("missing.json")])
        .items(&Query::default())
        .is_empty());

    let pkg_dir = tmp
        .join("Packages")
        .join("Microsoft.WindowsTerminal_8wekyb3d8bbwe")
        .join("LocalState");
    std::fs::create_dir_all(&pkg_dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let wt_file = pkg_dir.join("settings.json");
    std::fs::write(
        &wt_file,
        r#"{
            "profiles": {
                "list": [
                    { "guid": "{61c54bbd-c2c6-5271-96e7-009a87ff44bf}", "name": "Windows PowerShell", "commandline": "powershell.exe" },
                    { "guid": "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}", "name": "Hidden Shell", "hidden": true },
                    { "name": "Ubuntu" }
                ]
            }
        }"#,
    )
    .unwrap_or_else(|e| panic!("write: {e}"));

    let found = discover_settings_paths(&tmp);
    assert_eq!(found, vec![wt_file]);

    let term = TerminalSource::from_paths(&found);
    let items = term.items(&Query::default());
    let titles: Vec<_> = items.iter().map(|i| i.title.as_str()).collect();
    assert_eq!(titles, ["Terminal: Windows PowerShell", "Terminal: Ubuntu"]);

    assert_eq!(
        term.run(&items[0].id, ActionId("open".into()), &mut Cx::default()),
        Outcome::Effects(vec![
            Effect::Launch(LaunchTarget::Program {
                path: "wt.exe".into(),
                args: "-p \"Windows PowerShell\"".into(),
            }),
            Effect::Hide,
        ])
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn t64_settings_uris_and_volume_levels_are_data() {
    use naobi_core::command::{CommandSource, Query};
    use naobi_launcher::providers::ms_settings::WindowsSettingsSource;
    use SystemCommand::*;

    let uris = [
        (OpenWindowsSettings, "ms-settings:"),
        (OpenNightLightSettings, "ms-settings:nightlight"),
        (OpenSoundSettings, "ms-settings:sound"),
        (OpenWifiSettings, "ms-settings:network-wifi"),
        (OpenBluetoothSettings, "ms-settings:bluetooth"),
    ];
    for (c, uri) in uris {
        assert_eq!(c.settings_uri(), Some(uri));
        assert_eq!(c.volume_level(), None);
    }
    let levels = [
        (Volume0, 0),
        (Volume25, 25),
        (Volume50, 50),
        (Volume75, 75),
        (Volume100, 100),
    ];
    for (c, level) in levels {
        assert_eq!(c.volume_level(), Some(level));
        assert_eq!(c.settings_uri(), None);
    }

    let catalog = WindowsSettingsSource::new().items(&Query::default());
    for (_, uri) in uris {
        assert!(
            catalog.iter().all(|i| i.id.0 != format!("winset:{uri}")),
            "{uri} is duplicated in the catalog"
        );
    }
}
