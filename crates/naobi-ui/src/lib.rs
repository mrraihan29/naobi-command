//! Slint adapter (software renderer, accessibility on). The only crate that names Slint (ADR-0002).
#![deny(unsafe_code)]

mod glyphs;
mod model;

pub use glyphs::has_own_glyph;

use naobi_core::theme_file::ResolvedTheme;
use naobi_core::tokens::Palette;
use naobi_core::ui::{Key, KeyChord, Screen, UiEvent, ViewModel};
use naobi_win32::dwm;
use slint::platform::Key as SlintKey;
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

// reason: generated code we do not write; it unwraps internally and cannot be edited.
#[allow(clippy::unwrap_used, clippy::expect_used)] // naobi-allow: generated Slint code, cannot be edited
mod generated {
    slint::include_modules!();
}
use generated::{AppWindow, Line, Tokens};

/// Title of the Launcher window; tier 2 tests find it by this.
pub const TITLE: &str = "Naobi Command Launcher";
/// Launcher width in logical px (DESIGN_SYSTEM.md, size.window).
const WIDTH: f32 = 750.0;

/// Cheap, thread-safe handle to the Launcher window. Every call is applied on the UI thread.
#[derive(Clone)]
pub struct UiHandle {
    ui: Weak<AppWindow>,
    hwnd: isize,
    /// The newest screen not yet applied. Posts overwrite it, so the UI thread applies only the
    /// latest one (latest wins).
    pending: Arc<Mutex<Option<Screen>>>,
}

impl UiHandle {
    /// The native window handle as a plain value; constant for the life of the process (R-023).
    pub fn window(&self) -> isize {
        self.hwnd
    }

    /// Shows a list-only snapshot. Full screens go through `post_screen`.
    pub fn post(&self, vm: ViewModel) {
        self.post_screen(vm.into());
    }

    pub fn post_screen(&self, screen: Screen) {
        if offer(&self.pending, screen) {
            let pending = self.pending.clone();
            if self
                .ui
                .upgrade_in_event_loop(move |ui| flush(&ui, &pending))
                .is_err()
            {
                lock(&self.pending).take();
            }
        }
    }

    /// Work-area height of the Launcher's monitor, logical px. The window is clamped to 90% of it.
    pub fn set_work_area(&self, height: f32) {
        self.on_ui(move |ui, _| {
            ui.set_work_height(height);
            resize(ui);
        });
    }

    /// Draws with `theme` from now on (R-007, R-030): no restart is needed.
    pub fn set_theme(&self, theme: &ResolvedTheme) {
        let theme = theme.clone();
        self.on_ui(move |ui, hwnd| {
            set_theme_tokens(ui, &theme);
            dwm::set_corner_radius(hwnd, theme.shape.window);
        });
    }

    pub fn show(&self) {
        self.on_ui(show_now);
    }

    pub fn hide(&self) {
        self.on_ui(|ui, hwnd| {
            ui.set_active(false);
            dwm::hide(hwnd)
        });
    }

    /// Shows the window when it is cloaked, cloaks it otherwise.
    pub fn toggle(&self) {
        self.on_ui(|ui, hwnd| {
            if dwm::is_cloaked(hwnd) {
                show_now(ui, hwnd)
            } else {
                ui.set_active(false);
                dwm::hide(hwnd)
            }
        });
    }

    /// Marks the window as cloaked, so nothing animates while it cannot be seen. Used when the
    /// controller cloaks it directly.
    pub fn set_active(&self, active: bool) {
        self.on_ui(move |ui, _| ui.set_active(active));
    }

    /// Runs `f` on the UI thread after `ms` milliseconds.
    pub fn run_on_ui_after(&self, ms: u64, f: impl FnOnce() + Send + 'static) {
        let _ = self.ui.upgrade_in_event_loop(move |_| {
            slint::Timer::single_shot(Duration::from_millis(ms), f);
        });
    }

    /// Runs `f` on the UI thread, where the controller lives.
    pub fn run_on_ui(&self, f: impl FnOnce() + Send + 'static) {
        let _ = self.ui.upgrade_in_event_loop(move |_| f());
    }

    fn on_ui(&self, f: impl FnOnce(&AppWindow, isize) + Send + 'static) {
        let hwnd = self.hwnd;
        let _ = self.ui.upgrade_in_event_loop(move |ui| f(&ui, hwnd));
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stores `item` as the newest pending one. Returns true when nothing was pending, which means
/// the UI thread has to be woken; a later item replaces an unapplied earlier one.
fn offer<T>(slot: &Mutex<Option<T>>, item: T) -> bool {
    lock(slot).replace(item).is_none()
}

fn flush(ui: &AppWindow, pending: &Mutex<Option<Screen>>) {
    let next = lock(pending).take();
    if let Some(screen) = next {
        apply(ui, screen);
    }
}

type Events = Rc<dyn Fn(UiEvent)>;

thread_local! {
    /// The UI thread's way to report events from its own timer (the focus watch).
    static EVENTS: RefCell<Option<Events>> = const { RefCell::new(None) };
    /// Runs while the Launcher is visible, and only then (R-006: nothing ticks while it is hidden).
    static WATCH: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// What the focus watch does after looking at the window once.
#[derive(Debug, PartialEq, Eq)]
enum Watch {
    Keep,
    /// The window is hidden: nothing left to watch.
    Stop,
    /// The Launcher had the foreground and another window took it.
    Dismiss,
}

/// One look: `was_fg` remembers that the Launcher has been the foreground window since it opened, so a
/// window Windows never gave the foreground to is not closed by a click elsewhere.
fn watch_step(was_fg: &mut bool, is_fg: bool, cloaked: bool) -> Watch {
    if cloaked {
        Watch::Stop
    } else if is_fg {
        *was_fg = true;
        Watch::Keep
    } else if *was_fg {
        Watch::Dismiss
    } else {
        Watch::Keep
    }
}

/// Closes the Launcher when another window takes the foreground from it (a click outside, Alt+Tab).
fn start_focus_watch(hwnd: isize) {
    let mut was_fg = false;
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(120),
        move || {
            let is_fg = naobi_win32::paste::foreground_window() == hwnd;
            let step = watch_step(&mut was_fg, is_fg, dwm::is_cloaked_by_app(hwnd));
            if step != Watch::Keep {
                WATCH.with(|w| {
                    if let Some(t) = w.borrow().as_ref() {
                        t.stop();
                    }
                });
            }
            if step == Watch::Dismiss {
                if let Some(f) = EVENTS.with(|e| e.borrow().clone()) {
                    f(UiEvent::Dismissed);
                }
            }
        },
    );
    WATCH.with(|w| *w.borrow_mut() = Some(timer));
}

fn show_now(ui: &AppWindow, hwnd: isize) {
    start_focus_watch(hwnd);
    // The size follows the monitor the Launcher is about to open on.
    ui.set_work_height(dwm::work_height_logical());
    let height = resize(ui);
    ui.set_active(true);
    dwm::show(hwnd, height);
    ui.invoke_focus_input();
}

fn set_palette(ui: &AppWindow, p: &Palette) {
    let t = ui.global::<Tokens>();
    t.set_surface_window(model::color(p.window));
    t.set_surface_raised(model::color(p.raised));
    t.set_surface_selected(model::color(p.selected));
    t.set_surface_well(model::color(p.well));
    t.set_text_primary(model::color(p.text_primary));
    t.set_subtitle_selected(model::color(p.subtitle_selected));
    t.set_text_muted(model::color(p.text_muted));
    t.set_accent(model::color(p.accent));
    t.set_focus(model::color(p.focus));
    t.set_danger(model::color(p.danger));
    t.set_line_hair(model::color(p.hair));
    t.set_line_strong(model::color(p.strong));
}

fn set_theme_tokens(ui: &AppWindow, theme: &ResolvedTheme) {
    set_palette(ui, &theme.palette);
    let t = ui.global::<Tokens>();
    t.set_radius_row(f32::from(theme.shape.row));
    t.set_radius_chip(f32::from(theme.shape.chip));
    t.set_radius_control(f32::from(theme.shape.control));
    t.set_font_interface(theme.fonts.interface.as_deref().unwrap_or("Inter").into());
    t.set_font_mono(
        theme
            .fonts
            .mono
            .as_deref()
            .unwrap_or("JetBrains Mono")
            .into(),
    );
}

/// Sets the window height from the text scale and the work area (model::frame_height).
fn resize(ui: &AppWindow) -> f32 {
    let h = model::frame_height(ui.global::<Tokens>().get_scale(), ui.get_work_height());
    ui.window().set_size(slint::LogicalSize::new(WIDTH, h));
    h
}

fn apply(ui: &AppWindow, s: Screen) {
    let t = ui.global::<Tokens>();
    t.set_scale(s.text_scale);
    t.set_motion(if s.reduced_motion { 0.0 } else { 1.0 });
    resize(ui);

    let lines = model::lines(&s);
    update_lines(ui, lines.items);
    ui.set_lines_height(lines.height);
    ui.set_selected_top(lines.selected_top);
    ui.set_selected_bottom(lines.selected_bottom);
    ui.set_selected(lines.selected);
    ui.set_query(s.query.as_str().into());
    ui.set_count_text(model::count_text(&s).into());
    ui.set_notice(s.notice.as_ref().map_or("", |n| n.message.as_str()).into());
    ui.set_loading(s.loading);

    let empty = s.empty.as_ref();
    ui.set_empty_visible(empty.is_some());
    ui.set_empty_title(empty.map_or("", |e| e.title.as_str()).into());
    ui.set_empty_helper(empty.map_or("", |e| e.helper.as_str()).into());

    ui.set_view_name(s.view.name.as_str().into());
    ui.set_view_marked(s.view.marked);
    ui.set_view_back(s.view.back);
    ui.set_footer_primary(s.footer.primary.as_deref().unwrap_or_default().into());
    ui.set_footer_secondary(s.footer.secondary.as_deref().unwrap_or_default().into());
    ui.set_placeholder(s.placeholder.as_str().into());
    ui.set_footer_actions(s.footer.actions);
    ui.set_footer_confirmation(s.footer.confirmation.as_deref().unwrap_or_default().into());

    let (kind, text, picture) = model::preview(s.preview.as_ref());
    ui.set_preview_kind(kind);
    ui.set_preview_text(text);
    ui.set_preview_image(picture);
    ui.set_preview_facts(ModelRc::new(VecModel::from(model::facts(&s))));
    ui.set_preview_swatches(ModelRc::new(VecModel::from(model::swatches(
        s.preview.as_ref(),
    ))));

    let panel = s.action_panel.as_ref();
    ui.set_panel_open(panel.is_some());
    ui.set_panel_filter(panel.map_or("", |p| p.filter.as_str()).into());
    ui.set_panel_title(panel.map_or("", |p| p.title.as_str()).into());
    ui.set_panel_height(panel.map_or(0.0, model::panel_height));
    let actions = panel.map(model::actions).unwrap_or_default();
    ui.set_actions(ModelRc::new(VecModel::from(actions)));

    let editor_text = s.editor.as_deref().unwrap_or("");
    if ui.get_editor_text().as_str() != editor_text {
        ui.set_editor_text(editor_text.into());
    }
    ui.set_editor_active(s.editor.is_some());
}

/// Puts `items` into the list's model row by row, so a keystroke reuses the row elements it can
/// instead of rebuilding them all.
fn update_lines(ui: &AppWindow, items: Vec<Line>) {
    let current = ui.get_lines();
    let Some(model) = current.as_any().downcast_ref::<VecModel<Line>>() else {
        ui.set_lines(ModelRc::new(VecModel::from(items)));
        return;
    };
    while model.row_count() > items.len() {
        model.remove(model.row_count() - 1);
    }
    for (i, item) in items.into_iter().enumerate() {
        if i == model.row_count() {
            model.push(item);
        } else if !model
            .row_data(i)
            .is_some_and(|row| model::same_line(&row, &item))
        {
            model.set_row_data(i, item);
        }
    }
}

/// Maps a key event to a `Key`. Named keys need no modifier; Ctrl chords arrive as the letter or
/// as its control character, so the letters count only with Ctrl (typing "k" stays in the field).
fn key_from(text: &str, ctrl: bool) -> Option<Key> {
    let c = text.chars().next()?;
    let named = [
        (SlintKey::UpArrow, Key::Up),
        (SlintKey::DownArrow, Key::Down),
        (SlintKey::PageUp, Key::PageUp),
        (SlintKey::PageDown, Key::PageDown),
        (SlintKey::Return, Key::Enter),
        (SlintKey::Escape, Key::Escape),
        (SlintKey::Backspace, Key::Backspace),
    ];
    if let Some((_, key)) = named.into_iter().find(|(k, _)| char::from(*k) == c) {
        return Some(key);
    }
    if !ctrl {
        return None;
    }
    match c {
        '.' => Some(Key::Period),
        'k' | 'K' | '\u{b}' => Some(Key::K),
        'x' | 'X' | '\u{18}' => Some(Key::X),
        '1' => Some(Key::Digit1),
        '2' => Some(Key::Digit2),
        '3' => Some(Key::Digit3),
        '4' => Some(Key::Digit4),
        _ => None,
    }
}

/// The rows on screen now, top to bottom.
fn visible_rows(ui: &AppWindow) -> Vec<usize> {
    model::visible_rows(
        ui.get_lines().iter(),
        ui.get_list_scroll(),
        ui.get_list_height(),
    )
}

/// A key the window reports. Alt+1 to Alt+9 run the Nth visible row (R-028); the rest go to the core.
fn on_key(
    ui: &AppWindow,
    text: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
    on_event: &Events,
) -> bool {
    if alt && !ctrl && !shift {
        if let Some(n @ 1..=9) = text.parse::<usize>().ok().filter(|_| text.len() == 1) {
            if let Some(row) = visible_rows(ui).get(n - 1) {
                on_event(UiEvent::RowActivated(*row));
            }
            return true;
        }
    }
    match key_from(text, ctrl) {
        Some(key) => {
            on_event(UiEvent::Key(KeyChord {
                key,
                ctrl,
                alt,
                shift,
            }));
            true
        }
        None => false,
    }
}

/// Connects the window's keys and its Alt number cues.
fn wire_keys(ui: &AppWindow, on_event: Events) {
    let weak = ui.as_weak();
    ui.on_key_pressed(move |text, ctrl, alt, shift| {
        weak.upgrade()
            .is_some_and(|ui| on_key(&ui, &text, ctrl, alt, shift, &on_event))
    });
    let weak = ui.as_weak();
    ui.on_cues_moved(move || {
        if let Some(ui) = weak.upgrade() {
            let first = visible_rows(&ui).first().copied().unwrap_or(0);
            ui.set_cue_base(first as i32);
        }
    });
}

/// Creates the Launcher window hidden, wires its events and runs the main-thread loop until quit.
/// Once the native window exists and is cloaked, `on_ready` receives the handle.
pub fn run(
    theme: &ResolvedTheme,
    on_event: impl Fn(UiEvent) + 'static,
    on_ready: impl FnOnce(UiHandle) + Send + 'static,
) -> Result<(), slint::PlatformError> {
    let ui = AppWindow::new()?;
    set_theme_tokens(&ui, theme);
    let window_radius = theme.shape.window;
    // The window size comes from Rust only: 750 x frame_height, here at 100% and no work area.
    resize(&ui);
    let on_event = Rc::new(on_event);
    EVENTS.with(|e| {
        let f: Events = on_event.clone();
        *e.borrow_mut() = Some(f);
    });
    {
        // Dragging the footer or the search strips moves the window; later shows open where it was left.
        let weak = ui.as_weak();
        ui.on_move_by(move |dx, dy| {
            if let Some(ui) = weak.upgrade() {
                let w = ui.window();
                let (p, k) = (w.position(), w.scale_factor());
                let size = w.size();
                let (x, y) = dwm::clamp_to_work_area(
                    (p.x + (dx * k).round() as i32, p.y + (dy * k).round() as i32),
                    size.width as i32,
                    size.height as i32,
                );
                w.set_position(slint::PhysicalPosition::new(x, y));
                dwm::remember_position((x, y));
            }
        });
        let f = on_event.clone();
        ui.on_text_changed(move |q| f(UiEvent::TextChanged(q.into())));
        let f = on_event.clone();
        ui.on_row_activated(move |i| f(UiEvent::RowActivated(i.max(0) as usize)));
        let f = on_event.clone();
        ui.on_row_hovered(move |i| f(UiEvent::RowHovered(i.max(0) as usize)));
        let f = on_event.clone();
        ui.on_back_activated(move || f(UiEvent::Back));
        let f = on_event.clone();
        ui.on_panel_filter_edited(move |text| f(UiEvent::PanelFilter(text.into())));
        let f = on_event.clone();
        ui.on_scratchpad_changed(move |text| f(UiEvent::ScratchpadChanged(text.into())));
        wire_keys(&ui, on_event);
    }
    // The native window exists only once the loop runs: park it off-screen, then cloak it in setup.
    ui.window()
        .set_position(slint::PhysicalPosition::new(-32000, -32000));
    ui.show()?;
    let weak = ui.as_weak();
    slint::invoke_from_event_loop(move || setup(weak, Box::new(on_ready), window_radius))
        .map_err(|e| slint::PlatformError::Other(e.to_string()))?;
    slint::run_event_loop_until_quit()
}

type Ready = Box<dyn FnOnce(UiHandle) + Send>;

/// Finds the native window (retrying every 2 ms until winit has created it), cloaks it, reports ready.
fn setup(ui: Weak<AppWindow>, on_ready: Ready, window_radius: u8) {
    let Some(hwnd) = dwm::find_window(TITLE) else {
        slint::Timer::single_shot(Duration::from_millis(2), move || {
            setup(ui, on_ready, window_radius)
        });
        return;
    };
    dwm::prepare(hwnd);
    dwm::set_corner_radius(hwnd, window_radius);
    on_ready(UiHandle {
        ui,
        hwnd,
        pending: Arc::default(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offer_wakes_the_ui_once_and_keeps_only_the_latest() {
        let slot = Mutex::new(None);
        assert!(offer(&slot, 1), "first item wakes the UI thread");
        assert!(
            !offer(&slot, 2),
            "a pending item is replaced, no second wake"
        );
        assert!(!offer(&slot, 3));
        assert_eq!(lock(&slot).take(), Some(3));
        assert!(
            offer(&slot, 4),
            "after the flush, the next item wakes again"
        );
    }

    #[test]
    fn letters_are_keys_only_with_ctrl() {
        assert_eq!(key_from("k", false), None, "typing k stays in the field");
        assert_eq!(key_from("x", false), None);
        assert_eq!(key_from(".", false), None);
        assert_eq!(key_from("k", true), Some(Key::K));
        assert_eq!(key_from("K", true), Some(Key::K));
        assert_eq!(
            key_from("\u{b}", true),
            Some(Key::K),
            "Ctrl+K as control character"
        );
        assert_eq!(key_from("x", true), Some(Key::X));
        assert_eq!(
            key_from("\u{18}", true),
            Some(Key::X),
            "Ctrl+X as control character"
        );
        assert_eq!(key_from(".", true), Some(Key::Period));
        assert_eq!(key_from("j", true), None);
    }

    #[test]
    fn named_keys_map_with_or_without_modifiers() {
        let named = |k: SlintKey| char::from(k).to_string();
        assert_eq!(key_from(&named(SlintKey::PageUp), false), Some(Key::PageUp));
        assert_eq!(
            key_from(&named(SlintKey::PageDown), false),
            Some(Key::PageDown)
        );
        assert_eq!(
            key_from(&named(SlintKey::Backspace), false),
            Some(Key::Backspace)
        );
        assert_eq!(key_from(&named(SlintKey::Return), true), Some(Key::Enter));
        assert_eq!(key_from(&named(SlintKey::UpArrow), false), Some(Key::Up));
        assert_eq!(
            key_from(&named(SlintKey::DownArrow), false),
            Some(Key::Down)
        );
        assert_eq!(key_from(&named(SlintKey::Escape), false), Some(Key::Escape));
        assert_eq!(key_from("", false), None);
    }
}

/// UI-CHECK: renders the main views in paper and stone with Slint's software renderer into BMP
/// files under `NAOBI_UI_CHECK_DIR`. Runs with the tier-1 tests; set NAOBI_UI_CHECK_DIR to write the BMP frames.
#[cfg(test)]
mod ui_check {
    use super::*;
    use naobi_core::tokens;
    use naobi_core::ui::{
        ActionPanelView, ActionView, EmptyView, FooterView, NoticeView, PreviewView, RowView,
        Section, ViewBar,
    };
    use slint::platform::software_renderer::{
        MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
    };
    use slint::platform::{Platform, WindowAdapter};
    use std::path::Path;

    struct Headless(Rc<MinimalSoftwareWindow>);

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn row(kind: &str, title: &str, subtitle: &str) -> RowView {
        RowView {
            kind: kind.into(),
            title: title.into(),
            subtitle: subtitle.into(),
            hint: None,
            calculator: false,
            disabled: false,
            armed: false,
            pinned: false,
            swatch: None,
            icon_key: None,
            icon: None,
            matched: Vec::new(),
            mono_subtitle: false,
            right: None,
        }
    }

    fn fact(label: &str, value: &str) -> naobi_core::view_source::Fact {
        naobi_core::view_source::Fact {
            label: label.into(),
            value: value.into(),
        }
    }

    fn section(header: &str, rows: Vec<RowView>) -> Section {
        Section {
            header: Some(header.into()),
            rows,
        }
    }

    fn screen(sections: Vec<Section>) -> Screen {
        let mut s = Screen::from(ViewModel::default());
        s.sections = sections;
        s
    }

    /// (file name, screen): the main states of DESIGN_SYSTEM.md and the ticket's UI-CHECK list.
    fn views() -> Vec<(&'static str, Screen)> {
        let mut calc = row("Calculator", "42", "6 x 7 = 42");
        calc.calculator = true;
        calc.hint = Some("Copy".into());
        let mut results = screen(vec![
            section("Calculator", vec![calc]),
            section(
                "Applications",
                vec![
                    RowView {
                        matched: vec![14, 15, 16, 17],
                        ..row("Application", "Visual Studio Code", "")
                    },
                    row("Application", "Windows Terminal", ""),
                ],
            ),
            section(
                "Files",
                vec![RowView {
                    mono_subtitle: true,
                    ..row("File", "budget.xlsx", "C:\\Users\\Raihan\\Documents")
                }],
            ),
        ]);
        results.query = "code".into();
        results.selected = 1;
        results.footer = FooterView {
            primary: Some("Open".into()),
            actions: true,
            ..FooterView::default()
        };

        let mut panel = results.clone();
        panel.action_panel = Some(ActionPanelView {
            title: "Visual Studio Code".into(),
            filter: String::new(),
            actions: vec![
                ActionView {
                    label: "Open".into(),
                    shortcut: Some("Enter".into()),
                    glyph: "action.open".into(),
                    ..ActionView::default()
                },
                ActionView {
                    label: "Open Containing Folder".into(),
                    shortcut: Some("Ctrl+Enter".into()),
                    glyph: "action.folder".into(),
                    group: 1,
                    ..ActionView::default()
                },
                ActionView {
                    label: "Delete".into(),
                    shortcut: Some("Ctrl+X".into()),
                    glyph: "action.delete".into(),
                    group: 2,
                    destructive: true,
                    ..ActionView::default()
                },
            ],
            selected: 1,
        });

        let mut clip = row("Clipboard entry", "Image 4 x 3", "3 min ago");
        clip.pinned = true;
        let mut clipboard = screen(vec![section(
            "Clipboard",
            vec![
                row(
                    "Clipboard entry",
                    "git commit -m \"Add views\"",
                    "1 min ago",
                ),
                clip,
                row("Clipboard entry", "3 files", "5 min ago"),
            ],
        )]);
        clipboard.selected = 1;
        clipboard.facts = vec![
            fact("Type", "Image"),
            fact("Size", "4 x 3"),
            fact("Copied", "3 min ago"),
        ];
        clipboard.preview = Some(PreviewView::Image {
            width: 4,
            height: 3,
            rgba: (0..12u8)
                .flat_map(|i| [i * 20, 255 - i * 15, 128, 255])
                .collect(),
        });

        let mut armed_row = row(
            "System command",
            "Restart: press Enter again to confirm",
            "Restart",
        );
        armed_row.armed = true;
        let mut notice = screen(vec![section("System", vec![armed_row])]);
        notice.notice = Some(NoticeView {
            message: "Ctrl+Space is taken by another app".into(),
        });

        // An armed row or a Notice keeps the primary action and Actions chips (DESIGN_SYSTEM.md).
        notice.footer = FooterView {
            primary: Some("Confirm".into()),
            actions: true,
            ..FooterView::default()
        };
        let mut empty = screen(vec![]);
        empty.empty = Some(EmptyView {
            title: "Nothing copied yet".into(),
            helper: "Copy text or an image and it appears here".into(),
        });
        empty.preview = Some(PreviewView::Empty);

        let mut themes = screen(vec![Section {
            header: None,
            rows: ["Paper:Light", "Stone:Dark", "Harbor:Custom"]
                .map(|entry| {
                    let (name, note) = entry.split_once(':').unwrap_or((entry, ""));
                    RowView {
                        right: Some(note.into()),
                        ..row("Theme", name, note)
                    }
                })
                .into(),
        }]);
        themes.selected = 1;
        themes.view = ViewBar {
            name: "Themes".into(),
            marked: true,
            back: true,
        };
        themes.preview = Some(PreviewView::Swatches(
            naobi_core::theme_file::color_tokens(&tokens::STONE)
                .into_iter()
                .map(|(key, color)| naobi_core::view_source::Swatch {
                    label: key.replace('_', " "),
                    color,
                })
                .collect(),
        ));
        themes.facts = vec![
            fact("Base", "Stone"),
            fact("Density", "Normal"),
            fact("Fonts", "Inter, JetBrains Mono"),
            fact("Contrast", "Passes WCAG AA"),
        ];
        themes.footer = FooterView {
            primary: Some("Use theme".into()),
            actions: true,
            ..FooterView::default()
        };

        let mut loading = results.clone();
        loading.action_panel = None;
        loading.loading = true;
        loading.text_scale = 1.25;

        let mut scratchpad = screen(vec![]);
        scratchpad.view = ViewBar {
            name: "Scratchpad".into(),
            marked: true,
            back: true,
        };
        scratchpad.placeholder = "Write Markdown notes...".into();
        scratchpad.editor = Some("# Scratchpad\n- [x] Single-window view\n- [ ] Autosave".into());
        scratchpad.footer = FooterView {
            secondary: Some("Copy all".into()),
            actions: true,
            ..FooterView::default()
        };

        vec![
            ("results", results),
            ("action-panel", panel),
            ("clipboard-image", clipboard),
            ("themes", themes),
            ("scratchpad", scratchpad),
            ("notice-armed", notice),
            ("empty", empty),
            ("loading-scale-125", loading),
        ]
    }

    /// Writes `px` (rows top to bottom) as a 24-bit bottom-up BMP.
    fn write_bmp(path: &Path, width: u32, height: u32, px: &[PremultipliedRgbaColor]) {
        let stride = (width * 3 + 3) & !3;
        let data_len = stride * height;
        let mut out = Vec::with_capacity(54 + data_len as usize);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(54 + data_len).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(width as i32).to_le_bytes());
        out.extend_from_slice(&(height as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(&[0; 4]); // BI_RGB
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&[0; 16]);
        for y in (0..height).rev() {
            for x in 0..width {
                let p = px[(y * width + x) as usize];
                out.extend_from_slice(&[p.blue, p.green, p.red]);
            }
            out.resize(out.len() + (stride - width * 3) as usize, 0);
        }
        std::fs::write(path, out).expect("write screenshot");
    }

    #[test]
    fn ui_check_renders_main_views_and_checks_the_125_percent_frame() {
        // BMP frames are written only when NAOBI_UI_CHECK_DIR is set (the owner's UI-CHECK).
        let dir = std::env::var_os("NAOBI_UI_CHECK_DIR").map(std::path::PathBuf::from);
        if let Some(dir) = &dir {
            std::fs::create_dir_all(dir).expect("screenshot dir");
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone())))
            .expect("platform is set once per test process");
        let ui = AppWindow::new().expect("window");
        ui.show().expect("show");
        // Paper and stone render every view; the other built-ins render the three views that prove their
        // palette (a full sweep of 11 themes costs 22 s of animation sleeps). The owner's UI-CHECK
        // (NAOBI_UI_CHECK_DIR) renders everything.
        const QUICK_VIEWS: [&str; 3] = ["results", "themes", "loading-scale-125"];
        for built in naobi_core::theme_file::builtins() {
            let (theme, palette) = (built.id.as_str(), &built.palette);
            let full = dir.is_some() || matches!(theme, "paper" | "stone");
            set_palette(&ui, palette);
            for (name, s) in views() {
                if !full && !QUICK_VIEWS.contains(&name) {
                    continue;
                }
                apply(&ui, s);
                // Let the 120 ms panel fade and rise finish (the animations run on wall-clock time).
                slint::platform::update_timers_and_animations();
                std::thread::sleep(std::time::Duration::from_millis(250));
                slint::platform::update_timers_and_animations();
                let size = ui.window().size();
                let mut px =
                    vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
                window.draw_if_needed(|renderer| {
                    renderer.render(&mut px, size.width as usize);
                });
                if name == "loading-scale-125" {
                    assert_footer_on_bottom_edge(&px, size, palette, theme);
                }
                if let Some(dir) = &dir {
                    write_bmp(
                        &dir.join(format!("{theme}-{name}.bmp")),
                        size.width,
                        size.height,
                        &px,
                    );
                }
            }
        }
        assert_selected_row_stays_in_view(&ui, &window);
        r025_kind_and_hint_end_at_the_right_edge(&ui, &window);
        r028_held_backspace_stays_in_the_view(&ui);
        r028_alt_number_runs_the_nth_visible_row(&ui, &window);
        r026_filter_is_last_and_keeps_focus(&ui, &window);
        ctrl_shift_enter_forwards_chord(&ui);
        scratchpad_editor_forwards_edits_and_chords(&ui);
    }

    fn scratchpad_editor_forwards_edits_and_chords(ui: &AppWindow) {
        use slint::platform::WindowEvent;
        let seen = Rc::new(RefCell::new(Vec::new()));
        let out = seen.clone();
        ui.on_scratchpad_changed(move |text| {
            out.borrow_mut()
                .push(UiEvent::ScratchpadChanged(text.into()))
        });
        let keys = seen.clone();
        wire_keys(ui, Rc::new(move |ev| keys.borrow_mut().push(ev)));

        let mut s = Screen::from(ViewModel::default());
        s.view = ViewBar {
            name: "Scratchpad".into(),
            marked: true,
            back: true,
        };
        s.editor = Some(String::new());
        s.footer = FooterView {
            secondary: Some("Copy all".into()),
            actions: true,
            ..FooterView::default()
        };
        apply(ui, s.clone());
        ui.invoke_focus_input();

        // Typing and Enter insert into TextInput rather than activating a list row.
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "a".into() });
        let ret: slint::SharedString = SlintKey::Return.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: ret.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: ret.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "b".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "b".into() });
        assert_eq!(ui.get_editor_text().as_str(), "a\nb");
        assert!(seen
            .borrow()
            .iter()
            .any(|e| matches!(e, UiEvent::ScratchpadChanged(t) if t == "a\nb")));
        assert!(!seen.borrow().iter().any(|e| matches!(e, UiEvent::Key(_))));

        // Ctrl+Z undoes and Ctrl+Y redoes in Scratchpad.
        let ctrl: slint::SharedString = SlintKey::Control.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "z".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "z".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: ctrl.clone() });
        assert_ne!(ui.get_editor_text().as_str(), "a\nb");
        let after_undo = ui.get_editor_text().to_string();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "y".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "y".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: ctrl.clone() });
        assert_eq!(ui.get_editor_text().as_str(), "a\nb");
        assert_ne!(after_undo, "a\nb");

        // Ctrl+K, Ctrl+Enter, and Esc forward as UiEvent::Key chords.
        seen.borrow_mut().clear();
        let esc: slint::SharedString = SlintKey::Escape.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "k".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: "k".into() });
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: ret.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: ret });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: ctrl });
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: esc.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: esc });
        assert_eq!(
            *seen.borrow(),
            vec![
                UiEvent::Key(KeyChord {
                    key: Key::K,
                    ctrl: true,
                    alt: false,
                    shift: false
                }),
                UiEvent::Key(KeyChord {
                    key: Key::Enter,
                    ctrl: true,
                    alt: false,
                    shift: false
                }),
                UiEvent::Key(KeyChord {
                    key: Key::Escape,
                    ctrl: false,
                    alt: false,
                    shift: false
                }),
            ]
        );

        // Reset back to non-editor screen.
        apply(ui, Screen::from(ViewModel::default()));
    }

    fn ctrl_shift_enter_forwards_chord(ui: &AppWindow) {
        use slint::platform::WindowEvent;
        let seen = Rc::new(RefCell::new(Vec::new()));
        let out = seen.clone();
        wire_keys(ui, Rc::new(move |ev| out.borrow_mut().push(ev)));
        ui.set_panel_open(false);
        ui.set_query("".into());
        ui.invoke_focus_input();
        let ctrl: slint::SharedString = SlintKey::Control.into();
        let shift: slint::SharedString = SlintKey::Shift.into();
        let ret: slint::SharedString = SlintKey::Return.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: shift.clone(),
        });
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: ret.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: ret });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: shift });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: ctrl });
        assert_eq!(
            *seen.borrow(),
            vec![UiEvent::Key(KeyChord {
                key: Key::Enter,
                ctrl: true,
                alt: false,
                shift: true,
            })]
        );
    }

    // @R-026
    /// While the panel is open, typing goes to its filter and the arrows still reach the core. The
    /// filter's focus ring is on the panel's last pixels.
    fn r026_filter_is_last_and_keeps_focus(ui: &AppWindow, window: &MinimalSoftwareWindow) {
        use slint::platform::WindowEvent;
        set_palette(ui, &tokens::PAPER);
        let (_, s) = views().swap_remove(1);
        apply(ui, s);
        let edited = Rc::new(RefCell::new(String::new()));
        let seen = edited.clone();
        ui.on_panel_filter_edited(move |text| *seen.borrow_mut() = text.into());
        let arrows = Rc::new(std::cell::Cell::new(0));
        let count = arrows.clone();
        ui.on_key_pressed(move |text, _, _, _| {
            let up: slint::SharedString = SlintKey::UpArrow.into();
            count.set(count.get() + i32::from(text == up));
            text == up
        });
        let size = ui.window().size();
        let mut px = vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
        std::thread::sleep(std::time::Duration::from_millis(150));
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut px, size.width as usize);
            });
        }
        assert!(ui.get_filter_focused(), "the filter has the keyboard");
        let focus = tokens::PAPER.focus;
        // The panel ends at 427 with a 1 px border; the ring is right above it.
        let ring = px[(425 * size.width + 500) as usize];
        assert_eq!(
            (ring.red, ring.green, ring.blue),
            (focus.r, focus.g, focus.b)
        );
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: "o".into() });
        assert_eq!(edited.borrow().as_str(), "o");
        ui.window().dispatch_event(WindowEvent::KeyPressed {
            text: SlintKey::UpArrow.into(),
        });
        assert_eq!(arrows.get(), 1, "Up still moves the selected action");
        ui.set_panel_filter("".into());
    }

    // @R-028
    /// Alt shows numbers from the first visible row, and Alt+N runs that row. The list is scrolled
    /// to its end, so the numbers do not start at the top of the list.
    fn r028_alt_number_runs_the_nth_visible_row(ui: &AppWindow, window: &MinimalSoftwareWindow) {
        use slint::platform::WindowEvent;
        let activated = Rc::new(RefCell::new(Vec::new()));
        let seen = activated.clone();
        wire_keys(
            ui,
            Rc::new(move |ev| {
                if let UiEvent::RowActivated(row) = ev {
                    seen.borrow_mut().push(row);
                }
            }),
        );
        let rows = (0..50)
            .map(|i| row("Application", &format!("App {i}"), ""))
            .collect();
        let mut s = screen(vec![Section { header: None, rows }]);
        s.selected = 49;
        apply(ui, s);
        let size = ui.window().size();
        let mut px = vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut px, size.width as usize);
            });
        }
        ui.invoke_focus_input();
        let press = |text: slint::SharedString| {
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        };
        let alt: slint::SharedString = SlintKey::Alt.into();
        assert!(!ui.get_alt_held(), "no cues before Alt");
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: alt.clone() });
        assert!(ui.get_alt_held(), "cues while Alt is held");
        assert_eq!(
            ui.get_cue_base(),
            41,
            "the first row more than half in view"
        );
        press("1".into());
        press("9".into());
        press("0".into());
        assert_eq!(
            *activated.borrow(),
            [41, 49],
            "Alt+0 and missing rows do nothing"
        );
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: alt });
        assert!(!ui.get_alt_held(), "cues end with Alt");
    }

    // @R-028
    /// Only a new press on the empty field reaches the core, which is what leaves a view.
    fn r028_held_backspace_stays_in_the_view(ui: &AppWindow) {
        use slint::platform::WindowEvent;
        let reached = Rc::new(std::cell::Cell::new(0));
        let count = reached.clone();
        ui.on_key_pressed(move |_, _, _, _| {
            count.set(count.get() + 1);
            true
        });
        ui.invoke_focus_input();
        let backspace = || -> slint::SharedString { SlintKey::Backspace.into() };
        ui.set_query("abc".into());
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: backspace() });
        assert_eq!(
            reached.get(),
            0,
            "the field owns Backspace while it has text"
        );
        ui.set_query("".into());
        ui.window()
            .dispatch_event(WindowEvent::KeyPressRepeated { text: backspace() });
        assert_eq!(reached.get(), 0, "a held key stops at the empty field");
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text: backspace() });
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: backspace() });
        assert_eq!(reached.get(), 1, "a new press goes on");
    }

    // @R-025
    /// The last drawn pixel of each row is the same, whatever the title and subtitle length.
    fn r025_kind_and_hint_end_at_the_right_edge(ui: &AppWindow, window: &MinimalSoftwareWindow) {
        const LIST_TOP: u32 = 68;
        set_palette(ui, &tokens::PAPER);
        let long = "A title long enough to need most of the row before anything else fits";
        let hinted = RowView {
            hint: Some("Copy".into()),
            ..row("Calculator", "42", "")
        };
        let rows = vec![
            row("Application", "Notepad", ""),
            row(
                "File",
                long,
                "C:\\A\\very\\long\\folder\\that\\cannot\\fit\\here",
            ),
            hinted,
        ];
        let count = rows.len() as u32;
        let mut s = screen(vec![Section { header: None, rows }]);
        s.selected = usize::MAX;
        apply(ui, s);
        let size = ui.window().size();
        let mut px = vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
        for _ in 0..2 {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(&mut px, size.width as usize);
            });
        }
        let background = tokens::PAPER.window;
        let edges: Vec<u32> = (0..count)
            .map(|i| {
                (LIST_TOP + i * 40..LIST_TOP + (i + 1) * 40)
                    .flat_map(|y| (600..size.width - 2).map(move |x| (x, y)))
                    .filter(|(x, y)| {
                        let p = px[(y * size.width + x) as usize];
                        (p.red, p.green, p.blue) != (background.r, background.g, background.b)
                    })
                    .map(|(x, _)| x)
                    .max()
                    .unwrap_or(0)
            })
            .collect();
        for edge in &edges {
            assert!((732..=735).contains(edge), "right edges: {edges:?}");
        }
    }

    // @D-042
    /// Headers and rows differ in height, and moving to either end of the list still shows the whole
    /// selected row. The row is found by its accent bar on screen.
    fn assert_selected_row_stays_in_view(ui: &AppWindow, window: &MinimalSoftwareWindow) {
        const LIST_TOP: u32 = 68;
        const LIST_BOTTOM: u32 = 431;
        set_palette(ui, &tokens::PAPER);
        // Square rows, so the accent bar is exactly as tall as the row.
        ui.global::<Tokens>().set_radius_row(0.0);
        for (with_header, row_height, selected) in [false, true]
            .into_iter()
            .flat_map(|h| [36.0, 40.0, 44.0].map(|r| (h, r)))
            .flat_map(|(h, r)| [49, 0, 49].map(|s| (h, r, s)))
        {
            {
                let rows = |from: usize, to: usize| -> Vec<RowView> {
                    (from..to)
                        .map(|i| row("Application", &format!("App {i}"), ""))
                        .collect()
                };
                let mut s = screen(vec![
                    Section {
                        header: None,
                        rows: rows(0, 40),
                    },
                    Section {
                        header: with_header.then(|| "Files".to_owned()),
                        rows: rows(40, 50),
                    },
                ]);
                s.selected = selected;
                s.row_height = row_height;
                apply(ui, s);
                let size = ui.window().size();
                let mut px =
                    vec![PremultipliedRgbaColor::default(); (size.width * size.height) as usize];
                // The first frame runs the scroll, the second shows it.
                for _ in 0..2 {
                    slint::platform::update_timers_and_animations();
                    window.request_redraw();
                    window.draw_if_needed(|renderer| {
                        renderer.render(&mut px, size.width as usize);
                    });
                }
                let accent = tokens::PAPER.accent;
                let bar = (LIST_TOP..LIST_BOTTOM)
                    .filter(|y| {
                        let p = px[(y * size.width + 1) as usize];
                        (p.red, p.green, p.blue) == (accent.r, accent.g, accent.b)
                    })
                    .count();
                assert_eq!(
                    bar, row_height as usize,
                    "row {selected}, Files header {with_header}, height {row_height}"
                );
            }
        }
        ui.global::<Tokens>().set_radius_row(2.0);
        r030_a_theme_sets_the_corner_radii(ui);
    }

    // @R-030
    fn r030_a_theme_sets_the_corner_radii(ui: &AppWindow) {
        let mut theme = naobi_core::theme_file::builtin(naobi_core::ui::Theme::Paper);
        theme.shape.row = 6;
        theme.shape.chip = 3;
        theme.shape.control = 9;
        theme.fonts.interface = Some("Segoe UI".into());
        set_theme_tokens(ui, &theme);
        let t = ui.global::<Tokens>();
        assert_eq!(t.get_font_interface().as_str(), "Segoe UI");
        assert_eq!(t.get_font_mono().as_str(), "JetBrains Mono");
        assert_eq!(
            (
                t.get_radius_row(),
                t.get_radius_chip(),
                t.get_radius_control()
            ),
            (6.0, 3.0, 9.0)
        );
        set_theme_tokens(
            ui,
            &naobi_core::theme_file::builtin(naobi_core::ui::Theme::Paper),
        );
    }

    /// At 125% the window must be 475 x 1.25 tall and the footer must sit on its bottom edge. A
    /// window taller than its content would show the window colour under the footer.
    fn assert_footer_on_bottom_edge(
        px: &[PremultipliedRgbaColor],
        size: slint::PhysicalSize,
        palette: &Palette,
        theme: &str,
    ) {
        assert_eq!(
            size.height,
            (model::BASE_HEIGHT * 1.25) as u32,
            "{theme}: window height is not 475 x 1.25"
        );
        // Five rows above the bottom edge are inside the 42 px footer.
        let p = px[((size.height - 5) * size.width + 10) as usize];
        assert_eq!(
            (p.red, p.green, p.blue),
            (palette.raised.r, palette.raised.g, palette.raised.b),
            "{theme}: no footer at the bottom edge (empty strip under it)"
        );
    }

    // @R-029
    #[test]
    fn r029_show_and_selection_have_no_transition() {
        let source = include_str!("../ui/app.slint");
        let animated: Vec<&str> = source
            .lines()
            .filter_map(|l| l.trim().strip_prefix("animate "))
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        // The loading bar, the Notice fade and the action panel's opening: nothing on the window,
        // the rows or the selection.
        assert_eq!(animated, ["sweep", "fade", "opacity", "y"]);
    }

    // @R-029
    #[test]
    fn r029_no_new_window_or_process() {
        let ui = include_str!("../ui/app.slint");
        assert_eq!(ui.matches("inherits Window").count(), 1);
        for source in [
            include_str!("../../naobi-app/src/modules/themes.rs"),
            include_str!("../../naobi-core/src/theme_file.rs"),
        ] {
            for call in ["Command::new", "CreateWindow", "thread::spawn"] {
                assert!(!source.contains(call), "{call}");
            }
        }
    }

    // @R-007
    #[test]
    fn r007_the_launcher_closes_when_it_loses_the_foreground_it_had() {
        let mut was = false;
        // Not yet the foreground window (Windows has not given it, or refused): never closed.
        assert_eq!(watch_step(&mut was, false, false), Watch::Keep);
        assert_eq!(watch_step(&mut was, false, false), Watch::Keep);
        // It gets the foreground, keeps it, then another window takes it: closed.
        assert_eq!(watch_step(&mut was, true, false), Watch::Keep);
        assert_eq!(watch_step(&mut was, true, false), Watch::Keep);
        assert_eq!(watch_step(&mut was, false, false), Watch::Dismiss);
        // Hidden meanwhile (closed by a key): the watch just ends, no Dismissed.
        let mut was = true;
        assert_eq!(watch_step(&mut was, false, true), Watch::Stop);
    }
}
