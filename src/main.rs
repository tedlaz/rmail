#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cache;
mod mail;

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use mail::Entry;
use memmap2::Mmap;
use slint::{ComponentHandle, Model, ModelRc, SharedString, StyledText, VecModel};

slint::include_modules!();

#[derive(Default)]
struct State {
    path: PathBuf,
    data: Option<Arc<Mmap>>,
    entries: Arc<Vec<Entry>>,
    query: String,
    attachments: Vec<(String, Vec<u8>)>,
    message: usize, // the open message's offset in the file, which names its attachments' folder
    html: String,
    bodies: Arc<Vec<String>>, // each message's folded text, in `entries` order; empty unless indexed
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// A sender or subject with the folded query's matches highlighted: (has any, the styled text).
fn marked(s: &str, q: &str, bold: bool) -> (bool, StyledText) {
    let Some(md) = mail::highlight_line(s, q) else { return (false, StyledText::default()) };
    let md = if bold { format!("**{md}**") } else { md };
    match StyledText::from_markdown(&md) {
        Ok(t) => (true, t),
        Err(_) => (false, StyledText::default()),
    }
}

fn refresh(ui: &App) {
    STATE.with_borrow(|st| {
        let view = ui.get_view();
        let q = mail::fold(&st.query);
        let rows: Vec<Row> = st
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| match view {
                0 => !e.sent,
                1 => e.sent,
                _ => true,
            })
            .filter(|(i, e)| q.is_empty() || e.search.contains(&q) || st.bodies.get(*i).is_some_and(|b| b.contains(&q)))
            .map(|(i, e)| {
                let who = name_only(if view == 1 { &e.to } else { &e.from });
                let (who_hl, who_md) = marked(&who, &q, true);
                let (subject_hl, subject_md) = marked(&e.subject, &q, false);
                Row {
                    who: who.into(),
                    subject: e.subject.as_str().into(),
                    who_hl,
                    who_md,
                    subject_hl,
                    subject_md,
                    date: e.date.as_str().into(),
                    labels: e.labels.replace(',', "  ·  ").into(),
                    idx: i as i32,
                }
            })
            .collect();
        let sent = st.entries.iter().filter(|e| e.sent).count();
        ui.set_count_all(st.entries.len() as i32);
        ui.set_count_out(sent as i32);
        ui.set_count_in((st.entries.len() - sent) as i32);
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
    });
}

fn load(ui: &App, path: PathBuf) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    ui.set_file_name(name.into());
    ui.set_status(Tr::get(ui).invoke_reading());
    ui.set_selected(-1);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let opened = std::fs::File::open(&path).and_then(|f| {
            // SAFETY: the file is only read; a change to it while open is the user's own doing.
            unsafe { Mmap::map(&f) }
        });
        let data = match opened {
            Ok(m) => Arc::new(m),
            Err(e) => {
                let e = e.to_string();
                let _ = weak.upgrade_in_event_loop(move |ui| ui.set_status(Tr::get(&ui).invoke_cannot_open(e.into())));
                return;
            }
        };
        let entries = cache::load_entries(&path).unwrap_or_else(|| {
            let w = weak.clone();
            let entries = mail::index(&data, |i, n| {
                let p = (i * 100 / n.max(1)) as i32;
                let _ = w.upgrade_in_event_loop(move |ui| ui.set_status(Tr::get(&ui).invoke_reading_percent(p)));
            });
            cache::save_entries(&path, &entries);
            entries
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            STATE.with_borrow_mut(|st| {
                st.path = path.clone();
                st.data = Some(data);
                st.entries = Arc::new(entries);
                st.bodies = Arc::default();
            });
            ui.set_loaded(true);
            ui.set_status("".into());
            refresh(&ui);
            save_setting("last", &path.to_string_lossy());
            index_bodies(&ui);
        });
    });
}

/// When searching the text is on, decodes every message's text in the background, all cores.
fn index_bodies(ui: &App) {
    if !ui.get_search_body() {
        return;
    }
    let (data, entries) = STATE.with_borrow(|st| (st.data.clone(), st.entries.clone()));
    let Some(data) = data else { return };
    let path = STATE.with_borrow(|st| st.path.clone());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let bodies = cache::load_texts(&path, entries.len()).unwrap_or_else(|| {
            let w = weak.clone();
            let bodies = mail::par_map(
                &entries,
                |e| mail::search_text(&data, e),
                |i, n| {
                    let p = (i * 100 / n) as i32;
                    let _ = w.upgrade_in_event_loop(move |ui| ui.set_status(Tr::get(&ui).invoke_indexing_percent(p)));
                },
            );
            cache::save_texts(&path, &bodies);
            bodies
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            // Kept only if the same file is still open and the option still on.
            let current = STATE.with_borrow_mut(|st| {
                let same = Arc::ptr_eq(&st.entries, &entries) && ui.get_search_body();
                if same {
                    st.bodies = Arc::new(bodies);
                }
                same
            });
            if current {
                ui.set_status("".into());
                refresh(&ui);
            }
        });
    });
}

fn open_message(ui: &App, idx: usize) {
    let body = STATE.with_borrow(|st| {
        let (Some(data), Some(e)) = (st.data.as_ref(), st.entries.get(idx)) else { return None };
        Some((e.clone(), mail::read(data, e, &mail::fold(&st.query))))
    });
    let Some((e, body)) = body else { return };
    ui.set_subject(e.subject.as_str().into());
    let (hl, md) = marked(&e.subject, &STATE.with_borrow(|st| mail::fold(&st.query)), true);
    ui.set_subject_hl(hl);
    ui.set_subject_md(md);
    ui.set_from(e.from.as_str().into());
    let initial = e.from.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string());
    ui.set_initial(initial.unwrap_or_default().into());
    ui.set_to(e.to.as_str().into());
    ui.set_date(e.date.as_str().into());
    let styled = match &body.markdown {
        Some(md) => StyledText::from_markdown(md).unwrap_or_else(|_| match body.is_html {
            true => StyledText::from_plain_text(&html2text::from_read(body.text.as_bytes(), 1000).unwrap_or_default()),
            false => StyledText::from_plain_text(&body.text.replace('\r', "")),
        }),
        None => StyledText::from_plain_text(&body.text.replace('\r', "")),
    };
    ui.set_body(styled);
    let names: Vec<SharedString> =
        body.attachments.iter().map(|(n, d)| format!("{n} ({})", size(d.len())).into()).collect();
    ui.set_attachments(ModelRc::new(VecModel::from(names)));
    ui.set_has_html(body.is_html);
    STATE.with_borrow_mut(|st| {
        st.message = e.start;
        st.attachments = body.attachments;
        st.html = if body.is_html { body.text } else { String::new() };
    });
}

/// Types the system would run rather than show: these are only saved, never opened from a mail.
const EXECUTABLE: [&str; 27] = [
    "exe", "com", "scr", "pif", "bat", "cmd", "msi", "msp", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh",
    "hta", "lnk", "reg", "cpl", "jar", "app", "sh", "command", "url", "appref-ms", "msix", "appx",
];

/// The attachment as a file to open: %TEMP%/rmail/<message>/<name>, marked as from the internet.
/// `None` for an executable, which is not opened.
fn attachment_file(message: usize, name: &str, bytes: &[u8]) -> std::io::Result<Option<PathBuf>> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    if EXECUTABLE.contains(&ext.as_str()) {
        return Ok(None);
    }
    // The name comes from the mail: no folders, nothing Windows refuses in a file name.
    let safe: String = name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) || c.is_control() { '_' } else { c }).collect();
    let dir = std::env::temp_dir().join("rmail").join(message.to_string());
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(safe.trim_start_matches('.'));
    // Already written and maybe open in its program (then locked): the same message gives the same bytes.
    if std::fs::read(&file).ok().as_deref() != Some(bytes) {
        std::fs::write(&file, bytes)?;
    }
    // Mark of the Web: Office opens it in Protected View, SmartScreen checks it.
    #[cfg(windows)]
    let _ = std::fs::write(format!("{}:Zone.Identifier", file.display()), "[ZoneTransfer]\r\nZoneId=3\r\n");
    Ok(Some(file))
}

#[test]
fn attachment_files() {
    assert!(attachment_file(usize::MAX, "Τιμολόγιο.PDF.exe", b"x").unwrap().is_none());
    let f = attachment_file(usize::MAX, r#"..\a:b*c, 1.pdf"#, b"pdf").unwrap().unwrap();
    assert_eq!(f.file_name().unwrap(), "_a_b_c, 1.pdf");
    assert_eq!(std::fs::read(&f).unwrap(), b"pdf");
    #[cfg(windows)]
    assert!(std::fs::read_to_string(format!("{}:Zone.Identifier", f.display())).unwrap().contains("ZoneId=3"));
    let _ = std::fs::remove_dir_all(f.parent().unwrap());
}

/// Opens a file in its default program.
#[cfg(windows)]
fn open_with_system(file: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
    let (verb, path) = (wide("open".as_ref()), wide(file.as_os_str()));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let r = unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), path.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL)
    };
    // A value up to 32 is an error code; 31 means no program is set for this type.
    match r as isize {
        31 => Err(std::io::ErrorKind::Unsupported.into()),
        n if n <= 32 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

#[cfg(not(windows))]
fn open_with_system(file: &std::path::Path) -> std::io::Result<()> {
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    std::process::Command::new(program).arg(file).spawn().map(|_| ())
}

/// "Ann <ann@x.gr>, Bob <b@y.gr>" → "Ann, Bob" for the list.
fn name_only(list: &str) -> String {
    list.split(">, ")
        .map(|a| a.split(" <").next().unwrap_or(a).trim_end_matches('>'))
        .collect::<Vec<_>>()
        .join(", ")
}

fn size(n: usize) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / (1 << 20) as f64),
        n if n >= 1 << 10 => format!("{} KB", n >> 10),
        n => format!("{n} B"),
    }
}

/// Window attributes so the corners follow the system: Windows 11 rounds them itself (Windows 10 keeps
/// them square, as all its windows are); macOS keeps its native frame under a transparent title bar.
fn native_window_look() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|attrs| {
            #[cfg(target_os = "windows")]
            let attrs = {
                use slint::winit_030::winit::platform::windows::{CornerPreference, WindowAttributesExtWindows};
                attrs.with_undecorated_shadow(true).with_corner_preference(CornerPreference::Round)
            };
            #[cfg(target_os = "macos")]
            let attrs = {
                use slint::winit_030::winit::platform::macos::WindowAttributesExtMacOS;
                attrs.with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true)
            };
            attrs
        })
        .select()
}

// ---------- theme ----------

fn config_file(name: &str) -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.map(|b| b.join("rmail").join(name))
}

fn saved_theme() -> i32 {
    setting("theme")
        .and_then(|s| s.trim().parse().ok())
        .filter(|t| (0..3).contains(t))
        .unwrap_or(0)
}

fn setting(name: &str) -> Option<String> {
    config_file(name).and_then(|f| std::fs::read_to_string(f).ok())
}

fn save_setting(name: &str, value: &str) {
    if let Some(f) = config_file(name) {
        let _ = f.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(f, value); // a lost preference is not worth an error dialog
    }
}

/// The about page's facts and the saved font sizes.
fn settings(ui: &App) {
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    ui.set_app_authors(env!("CARGO_PKG_AUTHORS").replace(':', ", ").into());
    let font = |name| setting(name).and_then(|s| s.trim().parse().ok()).filter(|n| (9..=32).contains(n));
    if let Some(n) = font("font-body") {
        ui.set_body_font(n);
    }
    if let Some(n) = font("font-list") {
        ui.set_list_font(n);
    }
    ui.set_search_body(setting("search-body").is_some_and(|s| s.trim() == "1"));
    let language = setting("language").and_then(|s| s.trim().parse().ok()).filter(|l| (0..3).contains(l));
    if let Some(l) = language {
        ui.set_language(l);
        apply_language(l);
    }
}

/// 0 follows the system, 1 Greek, 2 English (the texts as written in ui/app.slint).
fn apply_language(language: i32) {
    let system_greek = || sys_locale::get_locale().is_some_and(|l| l.starts_with("el"));
    let greek = language == 1 || (language == 0 && system_greek());
    let _ = slint::select_bundled_translation(if greek { "el" } else { "" });
}

/// 0 follows the system, 1 light, 2 dark.
fn apply_theme(ui: &App, theme: i32) {
    use slint::language::ColorScheme;
    use slint::winit_030::{WinitWindowAccessor, winit::window::Theme};
    let scheme = match theme {
        1 => ColorScheme::Light,
        2 => ColorScheme::Dark,
        _ => match ui.window().with_winit_window(|w| w.theme()).flatten() {
            Some(Theme::Dark) => ColorScheme::Dark,
            Some(Theme::Light) => ColorScheme::Light,
            None => return, // window not created yet: Slint already follows the system
        },
    };
    Palette::get(ui).set_color_scheme(scheme);
}

fn main() -> Result<(), slint::PlatformError> {
    native_window_look()?;
    let ui = App::new()?;
    let weak = Rc::new(ui.as_weak());

    ui.set_native_controls(cfg!(target_os = "macos"));
    ui.set_outline(!cfg!(any(target_os = "windows", target_os = "macos"))); // the system draws one there
    let theme = saved_theme();
    ui.set_theme(theme);
    if theme != 0 {
        apply_theme(&ui, theme);
    }
    let w = weak.clone();
    ui.on_set_theme(move |t| {
        apply_theme(&w.unwrap(), t);
        save_setting("theme", &t.to_string());
    });

    settings(&ui);
    ui.on_set_fonts(|body, list| {
        save_setting("font-body", &body.to_string());
        save_setting("font-list", &list.to_string());
    });

    ui.on_get_cache_size(|| size(cache::size() as usize).into());
    ui.on_clear_cache(cache::clear);
    ui.on_get_cache_files(|| {
        let mut lines = Vec::new();
        for (mbox, files) in cache::list() {
            let mbox = mbox.unwrap_or_default();
            let text = if mbox.is_empty() { "?".into() } else { mbox.clone() };
            lines.push(CacheLine { text: text.into(), path: mbox.into(), indent: false });
            for (f, n) in files {
                let text = format!("{}  ({})", f.display(), size(n as usize));
                lines.push(CacheLine { text: text.into(), path: f.to_string_lossy().as_ref().into(), indent: true });
            }
        }
        ModelRc::new(VecModel::from(lines))
    });
    ui.on_open_folder(|path| {
        if let Some(dir) = std::path::Path::new(path.as_str()).parent().filter(|d| d.is_dir()) {
            let _ = open_with_system(dir);
        }
    });

    let w = weak.clone();
    ui.on_set_search_body(move |on| {
        let ui = w.unwrap();
        save_setting("search-body", if on { "1" } else { "0" });
        if on {
            index_bodies(&ui);
        } else {
            STATE.with_borrow_mut(|st| st.bodies = Arc::default());
            refresh(&ui);
        }
    });

    ui.on_set_language(|l| {
        apply_language(l);
        save_setting("language", &l.to_string());
    });

    let w = weak.clone();
    ui.on_open_file(move || {
        let ui = w.unwrap();
        if let Some(p) = rfd::FileDialog::new()
            .add_filter("mbox", &["mbox", "mbx"])
            .add_filter(Tr::get(&ui).invoke_all_files().as_str(), &["*"])
            .pick_file()
        {
            load(&ui, p);
        }
    });

    let w = weak.clone();
    ui.on_set_view(move |_| {
        let ui = w.unwrap();
        ui.set_selected(-1);
        refresh(&ui);
    });

    let w = weak.clone();
    ui.on_search(move |q| {
        STATE.with_borrow_mut(|st| st.query = q.to_string());
        let ui = w.unwrap();
        refresh(&ui);
        if ui.get_selected() >= 0 {
            open_message(&ui, ui.get_selected() as usize); // the open message's highlights follow the query
        }
    });

    let w = weak.clone();
    ui.on_open_message(move |i| open_message(&w.unwrap(), i as usize));

    // Up/down: the previous or next row of the list as shown; returns its position, or -1.
    let w = weak.clone();
    ui.on_step(move |d| {
        let ui = w.unwrap();
        let rows = ui.get_rows();
        let n = rows.row_count() as i32;
        let cur = rows.iter().position(|r| r.idx == ui.get_selected()).map_or(-1, |p| p as i32);
        let p = if cur < 0 { if d > 0 { 0 } else { n - 1 } } else { (cur + d).clamp(0, n - 1) };
        let Some(row) = rows.row_data(p as usize) else { return -1 };
        if p != cur {
            ui.set_selected(row.idx);
            open_message(&ui, row.idx as usize);
        }
        p
    });

    let w = weak.clone();
    ui.on_open_attachment(move |i| {
        let ui = w.unwrap();
        let tr = Tr::get(&ui);
        let file = STATE.with_borrow(|st| {
            let (name, bytes) = st.attachments.get(i as usize)?;
            Some((name.clone(), attachment_file(st.message, name, bytes)))
        });
        let Some((name, file)) = file else { return };
        let message = match file.and_then(|f| f.map(|f| open_with_system(&f)).transpose()) {
            Ok(Some(())) => return,
            Ok(None) => tr.invoke_executable(name.into()),
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => tr.invoke_cannot_open(tr.invoke_no_program()),
            Err(e) => tr.invoke_cannot_open(e.to_string().into()),
        };
        rfd::MessageDialog::new().set_description(message.as_str()).show();
    });

    let w = weak.clone();
    ui.on_save_attachment(move |i| {
        let ui = w.unwrap();
        STATE.with_borrow(|st| {
            let Some((name, bytes)) = st.attachments.get(i as usize) else { return };
            if let Some(dest) = rfd::FileDialog::new().set_file_name(name).save_file() {
                if let Err(e) = std::fs::write(&dest, bytes) {
                    let message = Tr::get(&ui).invoke_not_saved(e.to_string().into());
                    rfd::MessageDialog::new().set_description(message.as_str()).show();
                }
            }
        });
    });

    let w = weak.clone();
    ui.on_open_html(move || {
        // The message as the sender wrote it, in the user's browser. The policy lets in only what the
        // message carries itself: no scripts, and no remote images or tracking pixels.
        const HEAD: &str = "<meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" \
            content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:\">\n";
        let file = std::env::temp_dir().join("rmail-message.html");
        let written = STATE.with_borrow(|st| std::fs::write(&file, format!("{HEAD}{}", st.html)));
        if let Err(e) = written.and_then(|_| webbrowser::open(&file.to_string_lossy())) {
            let message = Tr::get(&w.unwrap()).invoke_cannot_open(e.to_string().into());
            rfd::MessageDialog::new().set_description(message.as_str()).show();
        }
    });

    ui.on_link(|url| {
        // A click by the user, opened in their own browser; rmail itself never fetches anything.
        if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") {
            let _ = webbrowser::open(&url);
        }
    });

    window_controls(&ui);

    // A file given on the command line, else the last one opened if it is still there.
    let last = setting("last").map(PathBuf::from).filter(|p| p.is_file());
    if let Some(p) = std::env::args_os().nth(1).map(PathBuf::from).or(last) {
        load(&ui, p);
    }
    ui.run()
}

/// The frameless window's own title bar: move, resize, minimize, maximize, close.
fn window_controls(ui: &App) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
    use winit::window::ResizeDirection as D;

    let w = ui.as_weak();
    ui.on_drag_window(move || {
        w.unwrap().window().with_winit_window(|win| win.drag_window().ok());
    });
    let w = ui.as_weak();
    ui.on_resize_window(move |d| {
        let dir = [D::North, D::South, D::East, D::West, D::NorthEast, D::NorthWest, D::SouthEast, D::SouthWest];
        if let Some(&dir) = dir.get(d as usize) {
            w.unwrap().window().with_winit_window(|win| win.drag_resize_window(dir).ok());
        }
    });
    let w = ui.as_weak();
    ui.on_minimize(move || w.unwrap().window().set_minimized(true));
    let w = ui.as_weak();
    ui.on_toggle_maximize(move || {
        let ui = w.unwrap();
        ui.window().set_maximized(!ui.window().is_maximized());
    });
    let w = ui.as_weak();
    ui.on_close_window(move || {
        let _ = w.unwrap().hide();
    });
    // Keep the maximize/restore icon right however the state changed (button, double click, Win+↑, snap),
    // and follow the system's light/dark switch while the theme is "system".
    let w = ui.as_weak();
    ui.window().on_winit_window_event(move |window, event| {
        if let Some(ui) = w.upgrade() {
            match event {
                winit::event::WindowEvent::Resized(_) => ui.set_is_maximized(window.is_maximized()),
                winit::event::WindowEvent::ThemeChanged(_) if ui.get_theme() == 0 => apply_theme(&ui, 0),
                _ => {}
            }
        }
        EventResult::Propagate
    });
}

/// Renders the window off screen with the same CPU renderer, to look at the design without a display:
/// `RMAIL_MBOX=path RMAIL_PICK=n RMAIL_VIEW=0|1|2 RMAIL_DARK=1 RMAIL_SETTINGS=0|1 RMAIL_LANG=1|2 cargo test --release screenshot::screenshot -- --ignored --exact`
#[cfg(test)]
mod screenshot {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    struct Headless(Rc<MinimalSoftwareWindow>);
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    /// Writes ui/icon.png (window), ui/icon.ico (Windows .exe) and ui/icon.icns (macOS .app) from the top bar's logo:
    /// `cargo test icon -- --ignored`, then rebuild.
    #[test]
    #[ignore]
    fn icon() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = AppIcon::new().unwrap();
        ui.show().unwrap();
        let mut entries = Vec::new();
        for s in [16u32, 24, 32, 48, 64, 128, 256, 512, 1024] {
            ui.set_size(s as f32);
            window.set_size(slint::PhysicalSize::new(s, s));
            let mut buf = vec![PremultipliedRgbaColor::default(); (s * s) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buf, s as usize);
            });
            let rgba: Vec<u8> = buf
                .iter()
                .flat_map(|p| {
                    let un = |c: u8| if p.alpha == 0 { 0 } else { (c as u32 * 255 / p.alpha as u32) as u8 };
                    [un(p.red), un(p.green), un(p.blue), p.alpha]
                })
                .collect();
            let mut png_bytes = Vec::new();
            let mut enc = png::Encoder::new(&mut png_bytes, s, s);
            enc.set_color(png::ColorType::Rgba);
            enc.write_header().unwrap().write_image_data(&rgba).unwrap();
            if s == 256 {
                std::fs::write("ui/icon.png", &png_bytes).unwrap();
            }
            entries.push((s, png_bytes));
        }
        let ico_entries: Vec<_> = entries.iter().filter(|(s, _)| [16, 24, 32, 48, 64, 256].contains(s)).collect();
        let mut ico = Vec::new();
        // ICO: header, one directory entry per size, then the PNGs themselves (Vista+ reads PNG entries).
        ico.extend([0, 0, 1, 0, ico_entries.len() as u8, 0]);
        let mut offset = 6 + 16 * ico_entries.len() as u32;
        for (s, png) in &ico_entries {
            let dim = if *s >= 256 { 0 } else { *s as u8 };
            ico.extend([dim, dim, 0, 0, 1, 0, 32, 0]);
            ico.extend((png.len() as u32).to_le_bytes());
            ico.extend(offset.to_le_bytes());
            offset += png.len() as u32;
        }
        ico_entries.iter().for_each(|(_, png)| ico.extend(png));
        std::fs::write("ui/icon.ico", ico).unwrap();

        // ICNS: "icns" + total length, then type + length + PNG per size (big-endian lengths).
        let kinds = [(16, b"icp4"), (32, b"icp5"), (64, b"icp6"), (128, b"ic07"), (256, b"ic08"), (512, b"ic09"), (1024, b"ic10")];
        let mut body = Vec::new();
        for (s, png) in &entries {
            if let Some((_, kind)) = kinds.iter().find(|(k, _)| k == s) {
                body.extend(*kind);
                body.extend((png.len() as u32 + 8).to_be_bytes());
                body.extend(png);
            }
        }
        let mut icns = b"icns".to_vec();
        icns.extend((body.len() as u32 + 8).to_be_bytes());
        icns.extend(body);
        std::fs::write("ui/icon.icns", icns).unwrap();
    }

    #[test]
    #[ignore]
    fn screenshot() {
        let env = |k: &str| std::env::var(k).ok();
        let (w, h) = (1320u32, 820u32);
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = App::new().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(w, h));
        ui.set_theme(env("RMAIL_THEME").and_then(|t| t.parse().ok()).unwrap_or(0));
        settings(&ui);
        if let Some(l) = env("RMAIL_LANG").and_then(|t| t.parse().ok()) {
            ui.set_language(l);
            apply_language(l);
        }
        if let Some(tab) = env("RMAIL_SETTINGS").and_then(|t| t.parse().ok()) {
            ui.set_show_settings(true);
            ui.set_cache_size(size(cache::size() as usize).into());
            ui.set_settings_tab(tab);
        }
        if env("RMAIL_DARK").is_some() {
            Palette::get(&ui).set_color_scheme(slint::language::ColorScheme::Dark);
        }
        ui.show().unwrap();

        if let Some(path) = env("RMAIL_MBOX") {
            let data = Arc::new(unsafe { Mmap::map(&std::fs::File::open(&path).unwrap()) }.unwrap());
            let entries = mail::index(&data, |_, _| {});
            STATE.with_borrow_mut(|st| {
                st.data = Some(data);
                st.entries = Arc::new(entries);
                st.query = env("RMAIL_QUERY").unwrap_or_default();
            });
            ui.set_file_name("old_ted.mbox".into());
            ui.set_loaded(true);
            ui.set_view(env("RMAIL_VIEW").and_then(|v| v.parse().ok()).unwrap_or(0));
            refresh(&ui);
            if let Some(row) = env("RMAIL_PICK").and_then(|v| v.parse().ok()).and_then(|n| ui.get_rows().row_data(n)) {
                ui.set_selected(row.idx);
                open_message(&ui, row.idx as usize);
            }
        }

        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut buf, w as usize);
        });
        let out = std::fs::File::create(env("RMAIL_SHOT").unwrap_or("screenshot.png".into())).unwrap();
        let mut enc = png::Encoder::new(out, w, h);
        enc.set_color(png::ColorType::Rgb);
        let bytes: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue]).collect();
        enc.write_header().unwrap().write_image_data(&bytes).unwrap();
    }
}
