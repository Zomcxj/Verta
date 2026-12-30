pub mod modules;

#[cfg(target_os = "macos")]
use modules::app_menu;
use modules::{
    agent_sessions, agent_versions, app_update, control, csv, docx, drag, fonts, fs, git, github,
    history, lsp, paste, pptx, projects, pty, screenshot, shell, vibrancy, workspace, xlsx,
};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::WindowEvent;
use tauri::{Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_window_state::StateFlags;

/// Drained on first read so HMR / re-mounts can't replay the launch dir.
#[derive(Default)]
struct LaunchDir(Mutex<Option<String>>);

/// Drained on first read so HMR / re-mounts can't replay the launch files.
#[derive(Default)]
struct LaunchFiles(Mutex<Vec<String>>);

#[tauri::command]
fn get_launch_dir(state: State<'_, LaunchDir>) -> Option<String> {
    state.0.lock().expect("LaunchDir mutex poisoned").take()
}

#[tauri::command]
fn get_launch_files(state: State<'_, LaunchFiles>) -> Vec<String> {
    std::mem::take(&mut *state.0.lock().expect("LaunchFiles mutex poisoned"))
}

enum LaunchEntry {
    Dir(PathBuf),
    File(PathBuf),
}

#[derive(Default, Debug, PartialEq)]
struct LaunchTarget {
    dir: Option<String>,
    files: Vec<String>,
}

/// First dir arg (else the first file's parent) becomes the workspace; every
/// file arg is opened. Kept free of fs/env access so it stays unit-testable.
fn resolve_launch_target(entries: Vec<LaunchEntry>) -> LaunchTarget {
    let mut dir = None;
    let mut files = Vec::new();
    for entry in entries {
        match entry {
            LaunchEntry::Dir(path) => {
                if dir.is_none() {
                    dir = Some(fs::to_canon(&path));
                }
            }
            LaunchEntry::File(path) => {
                if dir.is_none() {
                    dir = path.parent().map(fs::to_canon);
                }
                files.push(fs::to_canon(&path));
            }
        }
    }
    LaunchTarget { dir, files }
}

fn parse_launch_target() -> LaunchTarget {
    let entries = std::env::args()
        .skip(1)
        .filter(|arg| !arg.starts_with('-'))
        .filter_map(|arg| std::fs::canonicalize(arg).ok())
        .filter_map(|path| {
            let meta = std::fs::metadata(&path).ok()?;
            Some(if meta.is_dir() {
                LaunchEntry::Dir(path)
            } else {
                LaunchEntry::File(path)
            })
        })
        .collect();
    resolve_launch_target(entries)
}

/// The window label of the settings window.
///
/// One definition inside this crate, because it is used in several places (the window lookup, the
/// window-state restore skip, the teardown loop) and a typo in one of them would silently stop the
/// other from working, with no error anywhere. It is spelled out again in the capability files
/// (`capabilities/default.json`, `capabilities/desktop.json`), which give this window its
/// permissions: renaming this constant without those would compile and strip them.
const SETTINGS_WINDOW: &str = "settings";
/// The usage window. Spelled out once here and once in the capability file, for the same reason as
/// `SETTINGS_WINDOW`: a rename that misses one of them compiles and silently strips permissions.
const USAGE_WINDOW: &str = "usage";
/// Told to the main window when that one goes up (`true`) or away (`false`), so the main window can
/// dim what is behind it. Another webview's visibility cannot be asked from JavaScript.
const USAGE_WINDOW_EVENT: &str = "verta:usage-window";

const fn settings_always_on_top(is_macos: bool) -> bool {
    !is_macos
}

/// Puts the settings window in the middle of the main window rather than the middle of the screen.
///
/// The settings window is a child of the main window (see the parent relationship above), so the
/// thing a person means by "centred" while it is open is "over the window I am working in". A screen
/// centre drifts away from the main window as soon as that window is moved or is not maximised -
/// on a wide display the settings then opens over empty desktop.
///
/// The result is clamped to the screen so a main window pushed against an edge cannot place the
/// settings partly off it. Falls back to the screen centre when there is no main window to centre
/// on, which is the honest answer rather than a guess.
/// Puts a child window in the middle of the main window's frame, or of the screen when the main
/// window has no frame on it.
///
/// The second case is the one this exists for: the tray menu opens the usage window while the app is
/// minimized, and Windows answers a minimized window's position with the off-screen spot it parks it
/// in, so centring on that frame would put the new window somewhere the reader has to go looking
/// for. "Middle of the screen" is the primary monitor's work area - the same thing
/// `window.center()` does, without the off-screen frame telling it otherwise.
fn centre_on_main(app: &tauri::AppHandle, window: &tauri::WebviewWindow) {
    let Ok(own) = window.outer_size() else {
        let _ = window.center();
        return;
    };
    let frame = app.get_webview_window("main").and_then(|main| {
        // A minimized window still answers with a position and a size; they describe the parked
        // frame, not a place a window can be seen.
        if main.is_minimized().unwrap_or(false) {
            return None;
        }
        let origin = main.outer_position().ok()?;
        let size = main.outer_size().ok()?;
        Some((origin, size, main.current_monitor().ok().flatten()))
    });
    let (x, y) = match frame {
        Some((origin, main_size, monitor)) => {
            // Only left/top are set: the size is the one the builder asked for, and setting it here
            // as well would overwrite a size the user had just resized to.
            let wanted = (
                origin.x + (main_size.width as i32 - own.width as i32) / 2,
                origin.y + (main_size.height as i32 - own.height as i32) / 2,
            );
            match monitor {
                Some(monitor) => clamp_into(monitor.work_area(), own, wanted),
                None => wanted,
            }
        }
        None => match app.primary_monitor().ok().flatten() {
            Some(monitor) => middle_of(monitor.work_area(), own),
            None => {
                let _ = window.center();
                return;
            }
        },
    };
    let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
}

/// The corner that centres a window of `own` in `area`, kept inside it.
fn middle_of(area: &tauri::PhysicalRect<i32, u32>, own: tauri::PhysicalSize<u32>) -> (i32, i32) {
    clamp_into(
        area,
        own,
        (
            area.position.x + (area.size.width as i32 - own.width as i32) / 2,
            area.position.y + (area.size.height as i32 - own.height as i32) / 2,
        ),
    )
}

/// Keeps a window of `own` fully inside `area`, given the corner it would like.
fn clamp_into(
    area: &tauri::PhysicalRect<i32, u32>,
    own: tauri::PhysicalSize<u32>,
    wanted: (i32, i32),
) -> (i32, i32) {
    let max_x = area.position.x + area.size.width as i32 - own.width as i32;
    let max_y = area.position.y + area.size.height as i32 - own.height as i32;
    (
        wanted.0.clamp(area.position.x, max_x.max(area.position.x)),
        wanted.1.clamp(area.position.y, max_y.max(area.position.y)),
    )
}

#[tauri::command]
async fn open_settings_window(app: tauri::AppHandle, tab: Option<String>) -> Result<(), String> {
    let url_path = match tab.as_deref() {
        Some(t) if !t.is_empty() => format!("settings.html?tab={}", t),
        _ => "settings.html".to_string(),
    };

    if let Some(window) = app.get_webview_window(SETTINGS_WINDOW) {
        #[cfg(not(target_os = "macos"))]
        let _ = window.set_always_on_top(true);
        // Centre on every open, not only when the window is built: the window-state plugin saves
        // and restores each window's position, so a window that was centred the first time came
        // back wherever it had been dragged since. Centred on the main window rather than the
        // screen, so it lands over the window it is for.
        centre_on_main(&app, &window);
        let _ = window.show();
        let _ = window.set_focus();
        if let Some(t) = tab.as_deref().filter(|s| !s.is_empty()) {
            // emit() serializes via JSON: no string-escape footgun, unlike
            // eval() with format!(). Frontend listens via Tauri event API.
            let _ = window.emit("verta:settings-tab", t);
        }
        return Ok(());
    }

    let builder =
        WebviewWindowBuilder::new(&app, SETTINGS_WINDOW, WebviewUrl::App(url_path.into()))
            .title("Settings")
            // 1.3x the 700 this used to ask for: the settings pages have grown since (editor, themes,
            // shortcuts) and 700 showed roughly one page and a half, so most opens began with a scroll.
            .inner_size(900.0, 910.0)
            .min_inner_size(820.0, 620.0)
            .resizable(true)
            .visible(false)
            .always_on_top(settings_always_on_top(cfg!(target_os = "macos")));

    // No shadow, like the main window (`shadow: false` in tauri.windows.conf.json) and the
    // screenshot overlay (its own `.shadow(false)`). tao adds the hidden frame offset back onto the
    // size it is asked to set for an undecorated window that keeps its shadow (its window.rs:
    // `undecorated_with_shadows`), so with a shadow the window-state plugin's restore, which saves
    // and sets a client size, comes back a shadow-offset taller than what it saved and then records
    // the taller number. Settings was the only window that asked for the default, and the only one
    // that grew every time it opened.
    #[cfg(target_os = "windows")]
    let builder = builder.shadow(false);

    // A normal-level child stays above Verta but recedes with the app on macOS.
    // Never combine the macOS parent with always_on_top; that breaks WebView
    // compositing and can hide Settings behind the main window (#33, #957).
    let builder = if let Some(main) = app.get_webview_window("main") {
        builder.parent(&main).map_err(|e| e.to_string())?
    } else {
        builder
    };

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);

    // On Linux/Windows we render our own titlebar, so drop native chrome
    // and make the window transparent.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let builder = builder.decorations(false).transparent(true);

    #[cfg_attr(windows, allow(unused_variables))]
    let window = builder.build().map_err(|e| e.to_string())?;

    // Closing the settings window only hides it; the webview is not destroyed.
    //
    // The default "close = destroy" was used before: the next `open_settings_window` had to
    // rebuild the whole webview (fetch JS, boot React, connect IPC), so clicking "Settings"
    // meant waiting several seconds for content, which was reported as a bug. Hidden, the
    // second open is near-instant; the cost is an idle settings window lingering (its
    // WebContent process stays), so real teardown happens when the main window is hidden
    // or exits (see the window events in run()).
    let hide_instead_of_close = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            // Only the "user clicked close" path is intercepted; an explicit destroy from
            // code goes through Destroyed and is unaffected.
            api.prevent_close();
            let _ = hide_instead_of_close.hide();
        }
    });

    // Some Linux compositors (GNOME/Mutter with CSD-by-default) ignore the
    // builder-time decorations flag; re-assert it after realize.
    #[cfg(target_os = "linux")]
    {
        let _ = window.set_decorations(false);
    }

    // Centred on the main window, not on the screen, and on every platform: see
    // `centre_on_main`. macOS keeps the parent relationship above, which is about stacking.
    centre_on_main(&app, &window);

    Ok(())
}

/// Opens the usage window, or brings the one already open forward.
///
/// The window is kept alive when closed (hidden) for the same reason the settings window is: it
/// reads every store on this machine, and rebuilding the webview on each open would add several
/// seconds of blank window on top of a read that is already the slow part.
#[tauri::command]
async fn open_usage_window(app: tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = app.get_webview_window(USAGE_WINDOW) {
        centre_on_main(&app, &window);
        let _ = window.show();
        let _ = window.set_focus();
        // The main window dims itself while this one is up; it cannot see another webview's
        // visibility, so it is told.
        let _ = app.emit_to("main", USAGE_WINDOW_EVENT, true);
        return Ok(());
    }

    let builder =
        WebviewWindowBuilder::new(&app, USAGE_WINDOW, WebviewUrl::App("usage.html".into()))
            .title("Usage")
            .inner_size(880.0, 720.0)
            .min_inner_size(560.0, 420.0)
            .resizable(true)
            .visible(false);

    // No shadow, for the reason spelled out in `open_settings_window`: tao adds the hidden frame
    // offset onto the size it is asked to set, and the window-state plugin then saves the inflated
    // number.
    #[cfg(target_os = "windows")]
    let builder = builder.shadow(false);

    let builder = if let Some(main) = app.get_webview_window("main") {
        builder.parent(&main).map_err(|e| e.to_string())?
    } else {
        builder
    };

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    let builder = builder.decorations(false).transparent(true);

    let window = builder.build().map_err(|e| e.to_string())?;

    let hide_instead_of_close = window.clone();
    let main_for_scrim = app.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = hide_instead_of_close.hide();
            // Closed means hidden here; either way the window is no longer in front, so the main
            // window drops its scrim.
            let _ = main_for_scrim.emit_to("main", USAGE_WINDOW_EVENT, false);
        }
    });

    #[cfg(target_os = "linux")]
    {
        let _ = window.set_decorations(false);
    }

    centre_on_main(&app, &window);
    // No scrim event here: this window is still blank, and the page raises the scrim itself once it
    // has painted (`src/usage/main.tsx`). A mask over an empty frame is what the reader noticed.

    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some("__verta_notify") {
            use std::io::Write;
            let mut out = std::io::stdout();
            let _ = out.write_all(b"{}");
            let _ = out.flush();
            std::process::exit(0);
        }
    }

    modules::runtime::install();

    // One Verta per machine: a second launch (the shortcut, "Open in Verta" on a folder, clicking the
    // icon while the app sits in the tray) hands its launch target to the running instance and stops
    // here, before a second window, tray or control server exists.
    let launched_at = std::time::SystemTime::now();
    let mut context = tauri::generate_context!();
    if let Some(root) = std::env::var_os("VERTA_TEST_APP_DIR") {
        context.config_mut().app.app_directories_override = Some(
            tauri::utils::config::AppDirectoriesOverride::Root(root.into()),
        );
    }
    let identifier = context.config().identifier.clone();
    if !modules::single_instance::acquire(&identifier) {
        let launch = parse_launch_target();
        modules::single_instance::hand_off(&modules::single_instance::Handoff {
            dir: launch.dir,
            files: launch.files,
        });
        return;
    }
    // This launch holds the mutex, so no other instance is running: a handoff older than this start
    // was written for a process that exited before reading it, and must not be opened now.
    modules::single_instance::clear_stale_handoffs(launched_at);

    let launch = parse_launch_target();
    let cli_dir = launch.dir.clone();
    workspace::init_launch_cwd(cli_dir.as_deref());
    let control_state = control::ControlState::default();
    let control_for_setup = control_state.clone();

    let builder = tauri::Builder::default();
    let builder = if std::env::var_os("VERTA_FULL_RUN_HARNESS_EXIT_MS").is_some() {
        builder.any_thread()
    } else {
        builder
    };
    let builder = builder.plugin(tauri_plugin_clipboard_manager::init());
    #[cfg(target_os = "macos")]
    let builder = builder
        .menu(app_menu::build)
        .on_menu_event(app_menu::handle_event);
    builder
        // Skip restoring VISIBLE: frontend calls window.show() after first
        // paint so the user never sees a transparent window-shadow flash on
        // Windows/Linux.
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(StateFlags::all() & !StateFlags::VISIBLE)
                // The settings window's geometry is decided by the code that opens it (always
                // centred, at the size it asks for) rather than by the file from the last run.
                // Restoring the size is what made it come back taller than it is designed to be,
                // with the too-tall number written once by an old bug and inherited ever since.
                // Saving is untouched: the file goes on describing the window as it actually is.
                .skip_initial_state(SETTINGS_WINDOW)
                // The usage window is opened on request and nothing else opens it, so a run that
                // restored its geometry could only bring back a window nobody asked for - which is
                // what "每次启动 dev 不要打开用量" was. Its plumbing is centred by `centre_on_main`
                // anyway, so the saved position was only ever used for the size.
                .skip_initial_state(USAGE_WINDOW)
                .build(),
        )
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_os::init())
        .plugin({
            let log = tauri_plugin_log::Builder::new()
                .level(tauri_plugin_log::log::LevelFilter::Info);
            let log = if std::env::var_os("VERTA_FULL_RUN_HARNESS_EXIT_MS").is_some() {
                log.clear_targets().target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::Stdout,
                ))
            } else {
                log
            };
            log.build()
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        // One async scheme multiplexes every terminal's output; see pty/hub.rs.
        .register_asynchronous_uri_scheme_protocol("verta-pty", pty::stream_protocol)
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                if let Some(state) = webview.try_state::<pty::PtyState>() {
                    state.reset_webview(webview.label());
                }
            }
        })
        .setup(move |_app| {
            if let Some(milliseconds) = std::env::var_os("VERTA_FULL_RUN_HARNESS_EXIT_MS")
                .and_then(|value| value.to_string_lossy().parse::<u64>().ok())
            {
                let handle = _app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(milliseconds));
                    handle.exit(0);
                });
            }
            #[cfg(feature = "bench")]
            modules::bench::guard(_app.handle())?;
            #[cfg(target_os = "macos")]
            modules::window_presentation::macos::install(_app.handle());
            match control::start(_app.handle().clone(), control_for_setup.clone()) {
                Ok(()) => {
                    log::info!("full-run harness control server started");
                }
                Err(error) => log::warn!("could not start Verta control server: {error}"),
            }
            // A later launch leaves what it was asked to open in the cache directory; this is what
            // picks it up and brings the window back. Kept alive by app state: dropping it stops
            // watching.
            match modules::single_instance::start_handoff_watcher(_app.handle().clone()) {
                Ok(watcher) => {
                    _app.manage(watcher);
                }
                Err(error) => log::warn!("launch handoff watcher not started: {error}"),
            }
            // Kept alive by app state; dropping it stops watching. A failure is
            // not fatal: Refresh still works, so warn and keep going.
            match agent_sessions::watch::start(_app.handle().clone()) {
                Ok(watcher) => {
                    _app.manage(watcher);
                }
                Err(error) => log::warn!("agent session watch not started: {error}"),
            }
            // The usage read costs 45 s of parsing on a full store, so it is kept warm off the UI
            // thread: the first read fills the cache in the background and every later one only adds
            // what was appended since (see `usage_refresh`).
            agent_sessions::usage_refresh::start(_app.handle().clone());
            if let Some(main) = _app.get_webview_window("main") {
                let handle = _app.handle().clone();
                main.on_window_event(move |event| match event {
                    // Closing hides the window instead of ending the process while the
                    // preference says so: the tray keeps it reachable, and the terminals
                    // behind the hidden window keep running. When the preference is off
                    // the close goes through and the frontend guard has already asked
                    // about unsaved work by the time it does.
                    WindowEvent::CloseRequested { api, .. } => {
                        if modules::tray::should_close_to_tray() {
                            api.prevent_close();
                            if let Some(window) = handle.get_webview_window("main") {
                                let _ = window.hide();
                                // Windows delivers no focus or occlusion change for this, so
                                // the page is told directly; it is the difference between a
                                // window in the tray and one the user is looking at.
                                modules::window_presentation::set_window_hidden(&handle, true);
                            }
                        }
                    }
                    WindowEvent::Destroyed => {
                        // Both of these are hidden rather than destroyed. On their own they
                        // would leave the process running with no window on screen, which is
                        // what "I quit it hours ago and verta.exe is still there" was.
                        for label in [SETTINGS_WINDOW, USAGE_WINDOW, "screenshot"] {
                            if let Some(window) = handle.get_webview_window(label) {
                                let _ = window.destroy();
                            }
                        }
                        // macOS keeps an app alive with no window open, by convention.
                        // Windows and Linux exit when the main window goes.
                        #[cfg(not(target_os = "macos"))]
                        handle.exit(0);
                    }
                    _ => {}
                });
            }
            Ok(())
        })
        .manage(pty::PtyState::default())
        .manage(modules::window_presentation::WindowPresentationState::default())
        .manage(control_state)
        .manage(fs::watch::FsWatchState::default())
        .manage(history::HistoryState::default())
        .manage(lsp::LspState::default())
        .manage(fs::supersede::Supersede::default())
        .manage(fs::index::FileIndexState::default())
        .manage(github::commands::DownloadState::default())
        .manage(github::commands::AuthLoginState::default())
        .manage(screenshot::ScreenshotState::default())
        .manage({
            let registry = workspace::WorkspaceRegistry::default();
            workspace::bootstrap_registry(&registry);
            if let Some(ref launch_dir) = cli_dir {
                let _ = registry.authorize(launch_dir);
            }
            registry
        })
        .manage(LaunchDir(Mutex::new(cli_dir)))
        .manage(LaunchFiles(Mutex::new(launch.files)))
        .invoke_handler(tauri::generate_handler![
            pty::pty_open,
            pty::pty_write,
            pty::pty_stream_open,
            pty::pty_set_presentation,
            pty::pty_diagnostics,
            pty::pty_resize,
            pty::pty_close,
            pty::pty_codex_handoff,
            pty::pty_close_all,
            pty::pty_has_foreground_process,
            pty::pty_has_foreground_job,
            pty::pty_shell_name,
            pty::pty_list_shells,
            fs::tree::list_subdirs,
            fs::translate::translate_path,
            fs::tree::fs_read_dir,
            csv::fs_read_csv,
            csv::fs_write_csv_cell,
            docx::fs_read_docx,
            docx::fs_write_docx,
            docx::fs_undo_docx,
            docx::fs_delete_docx_image,
            docx::fs_move_docx_image,
            xlsx::fs_read_xlsx,
            xlsx::fs_read_xlsx_sheet,
            pptx::fs_read_pptx,
            fs::file::fs_read_file,
            fs::file::fs_write_file,
            fs::file::fs_stat,
            fs::file::fs_canonicalize,
            fs::mutate::fs_create_file,
            fs::mutate::fs_create_dir,
            git::contained::git_contained_repos,
            fs::mutate::fs_rename,
            fs::mutate::fs_move,
            drag::fs_start_drag,
            fs::mutate::fs_delete,
            fs::mutate::fs_delete_batch,
            fs::copy::fs_copy,
            fs::copy::fs_copy_replacing,
            fs::copy::fs_copy_conflicts,
            fs::clipboard::fs_clipboard_paths,
            fs::watch::fs_watch_add,
            fs::watch::fs_watch_remove,
            lsp::lsp_detect,
            lsp::lsp_host_pid,
            lsp::lsp_resolve_root,
            lsp::lsp_spawn,
            lsp::lsp_send,
            lsp::lsp_kill,
            fs::search::fs_search,
            fs::search::fs_warm_index,
            fs::search::fs_list_files,
            fs::grep::fs_grep,
            fs::grep::fs_grep_interactive,
            fs::grep::fs_glob,
            git::commands::git_resolve_repo,
            projects::commands::projects_scan,
            projects::commands::projects_status,
            projects::commands::projects_pull,
            projects::commands::projects_replace_from_remote,
            github::commands::github_repos,
            github::commands::github_repo_ci,
            github::commands::github_repo_activity,
            github::commands::github_repo_permission,
            github::commands::github_repo_settings,
            github::commands::github_repo_set_description,
            github::commands::github_repo_set_visibility,
            github::commands::github_repo_delete,
            github::commands::github_auth_status,
            github::commands::github_auth_login_token,
            github::commands::github_auth_login_web,
            github::commands::github_auth_login_web_cancel,
            github::commands::github_auth_logout,
            fonts::fonts_list,
            github::commands::github_repo_runs,
            github::commands::github_run_rerun,
            github::commands::github_run_cancel,
            github::commands::github_run_delete,
            github::commands::github_run_jobs,
            github::commands::github_run_log,
            github::commands::github_releases,
            github::commands::github_release_edit,
            github::commands::github_repo_create,
            github::commands::github_repo_rename,
            github::commands::github_release_download,
            github::commands::github_release_download_cancel,
            github::commands::github_issues,
            github::commands::github_issue_detail,
            github::commands::github_issue_comment,
            github::commands::github_issue_set_state,
            github::commands::github_issue_create,
            github::commands::github_issue_delete,
            github::commands::github_pr_merge,
            github::commands::github_pr_review,
            git::commands::git_panel_snapshot,
            git::commands::git_status,
            git::commands::git_diff,
            git::commands::git_diff_content,
            git::commands::git_stage,
            git::commands::git_unstage,
            git::commands::git_discard,
            git::commands::git_commit,
            git::commands::git_fetch,
            git::commands::git_pull_ff_only,
            git::commands::git_push,
            git::commands::git_log,
            git::commands::git_show_commit,
            git::commands::git_commit_files,
            git::commands::git_commit_file_diff,
            git::commands::git_remote_url,
            git::commands::git_list_branches,
            git::commands::git_stash_list,
            git::commands::git_stash_push,
            git::commands::git_stash_apply,
            git::commands::git_stash_pop,
            git::commands::git_stash_drop,
            git::commands::git_checkout_branch,
            git::commands::git_create_branch,
            git::commands::git_delete_branch,
            git::commands::git_rename_branch,
            git::commands::git_worktree_add,
            git::commands::git_worktree_remove,
            git::commands::git_cherry_pick,
            git::commands::git_revert_commit,
            git::commands::git_reset_soft,
            git::commands::git_abort_operation,
            git::commands::git_clone_repo,
            shell::shell_run_command,
            workspace::wsl_list_distros,
            workspace::wsl_default_distro,
            workspace::wsl_shutdown,
            workspace::ipc::wsl_home,
            workspace::workspace_authorize,
            workspace::workspace_current_dir,
            workspace::notes_dir,
            workspace::themes_dir,
            control::control_frontend_ready,
            control::control_respond,
            get_launch_dir,
            get_launch_files,
            modules::single_instance::take_launch_handoff,
            open_settings_window,
            open_usage_window,
            agent_sessions::agent_sessions_running,
            agent_sessions::agent_sessions_list,
            agent_sessions::conversation::agent_conversation,
            agent_sessions::conversation::chat_recall,
            agent_sessions::conversation::chat_turn_tokens,
            agent_sessions::conversation::chat_turns,
            agent_sessions::conversation::chat_job_view,
            agent_sessions::conversation::conversation_image,
            agent_sessions::pi_chat::pi_state,
            agent_sessions::dsh_chat::dsh_state,
            agent_sessions::dsh_chat::dsh_open,
            agent_sessions::dsh_chat::dsh_new,
            agent_sessions::dsh_chat::dsh_models,
            agent_sessions::dsh_chat::dsh_set_route,
            agent_sessions::dsh_chat::dsh_send,
            agent_sessions::dsh_chat::dsh_stop,
            agent_sessions::dsh_chat::dsh_close,
            agent_sessions::dsh_chat::dsh_answer_question,
            agent_sessions::dsh_chat::dsh_cancel_question,
            agent_sessions::dsh_chat::dsh_permission_reply,
            agent_sessions::dsh_chat::dsh_set_permission,
            agent_sessions::zcode_chat::zcode_state,
            agent_sessions::zcode_chat::zcode_new,
            agent_sessions::zcode_chat::zcode_open,
            agent_sessions::zcode_chat::zcode_send,
            agent_sessions::zcode_chat::zcode_stop,
            agent_sessions::zcode_chat::zcode_close,
            agent_sessions::zcode_chat::zcode_resolve_interaction,
            agent_sessions::codex_chat::codex_state,
            agent_sessions::codex_chat::codex_send,
            agent_sessions::codex_chat::codex_interrupt,
            agent_sessions::codex_chat::codex_close,
            agent_sessions::codex_chat::codex_set_options,
            agent_sessions::codex_chat::codex_permission_reply,
            agent_sessions::pi_chat::pi_send,
            agent_sessions::pi_chat::pi_abort,
            agent_sessions::pi_chat::pi_kill_process,
            agent_sessions::pi_chat::pi_set_model,
            agent_sessions::pi_chat::pi_set_thinking,
            agent_sessions::pi_chat::pi_extension_reply,
            agent_sessions::pi_chat::pi_answer_ask,
            agent_sessions::pi_chat::pi_close,
            agent_sessions::panel::agent_panel,
            agent_sessions::chat_service::chat_send,
            agent_sessions::chat_service::chat_interrupt,
            agent_sessions::chat_service::chat_agents,
            agent_sessions::chat_service::chat_set_agent,
            agent_sessions::chat_service::chat_cancel_job,
            agent_sessions::chat_service::chat_model,
            agent_sessions::chat_service::chat_models,
            agent_sessions::chat_service::chat_directory,
            agent_sessions::chat_service::chat_context,
            agent_sessions::chat_service::chat_set_model,
            agent_sessions::chat_service::chat_forms,
            agent_sessions::chat_service::chat_form_reply,
            agent_sessions::chat_service::chat_permissions,
            agent_sessions::chat_service::chat_permission_reply,
            agent_sessions::chat_service::chat_watch,
            agent_sessions::chat_service::chat_unwatch,
            agent_sessions::claude_chat::claude_send,
            agent_sessions::claude_chat::claude_stop,
            agent_sessions::claude_chat::claude_permission_reply,
            agent_sessions::claude_chat::claude_close,
            agent_sessions::claude_chat::claude_state,
            agent_sessions::claude_chat::claude_set_model,
            agent_sessions::claude_chat::claude_set_permission,
            agent_sessions::claude_chat::claude_set_effort,
            agent_sessions::claude_chat::claude_stop_task,
            agent_sessions::claude_chat::claude_options,
            agent_sessions::claude_chat::claude_settings,
            agent_sessions::attachment::chat_attach,
            agent_sessions::agent_sessions_delete,
            agent_sessions::agent_usage_events,
            agent_versions::agent_versions_check,
            agent_versions::agent_versions_upgrade,
            agent_versions::agent_versions_upgrade_many,
            app_update::app_update_check,
            app_update::app_update_download,
            app_update::app_update_install,
            history::history_suggest,
            history::history_commands,
            history::history_record,
            history::history_list,
            vibrancy::window_backdrop_kind,
            vibrancy::window_active_backdrop,
            vibrancy::window_set_backdrop,
            modules::taskbar::window_flash_taskbar,
            modules::tray::app_quit,
            modules::tray::tray_focus_main,
            modules::tray::tray_set_dot,
            modules::tray::tray_set_close_to_tray,
            modules::tray::tray_set_labels,
            modules::window_presentation::window_presentation_state,
            modules::window_presentation::window_set_hidden,
            screenshot::screenshot_begin,
            screenshot::screenshot_set_global_hotkey,
            screenshot::screenshot_finish,
            screenshot::screenshot_cancel,
            paste::clipboard_image_path,
            screenshot::screenshot_failed,
            #[cfg(feature = "bench")]
            modules::bench::bench_config,
            #[cfg(feature = "bench")]
            modules::bench::bench_window,
            #[cfg(feature = "bench")]
            modules::bench::bench_exit,
        ])
        .build(context)
        .expect("error while building tauri application")
        .run(|app, event| {
            match event {
                tauri::RunEvent::WindowEvent {
                    label,
                    event: tauri::WindowEvent::Destroyed,
                    ..
                } => {
                    if let Some(state) = app.try_state::<pty::PtyState>() {
                        state.destroy_webview(&label);
                    }
                }
                // Servers exit on stdin EOF, but destructors are not guaranteed
                // on process exit; kill explicitly.
                tauri::RunEvent::Exit => {
                    #[cfg(target_os = "macos")]
                    modules::window_presentation::macos::uninstall();
                    if let Some(state) = app.try_state::<lsp::LspState>() {
                        state.kill_all();
                    }
                    if let Some(state) = app.try_state::<control::ControlState>() {
                        state.shutdown();
                    }
                    // A claude process left behind would keep spending the reader's quota.
                    agent_sessions::claude_chat::kill_all();
                    agent_sessions::pi_chat::kill_all();
                    agent_sessions::codex_chat::kill_all();
                    agent_sessions::dsh_chat::kill_all();
                    agent_sessions::zcode_chat::kill_all();
                }
                // macOS delivers "Open With" files here, not as argv (cold and
                // warm start, several at once). Seed the drain-once state and
                // emit; canonicalize so the /tmp -> /private/tmp symlink can't
                // defeat openFileTab's path dedupe against a CLI launch.
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Opened { urls } => {
                    let entries = urls
                        .iter()
                        .filter_map(|u| u.to_file_path().ok())
                        .filter_map(|p| std::fs::canonicalize(p).ok())
                        .filter(|p| p.is_file())
                        .map(LaunchEntry::File)
                        .collect();
                    let target = resolve_launch_target(entries);
                    if target.files.is_empty() {
                        return;
                    }
                    if let Some(dir) = &target.dir {
                        if let Some(registry) = app.try_state::<workspace::WorkspaceRegistry>() {
                            let _ = registry.authorize(dir);
                        }
                        if let Some(state) = app.try_state::<LaunchDir>() {
                            *state.0.lock().expect("LaunchDir mutex poisoned") = Some(dir.clone());
                        }
                    }
                    if let Some(state) = app.try_state::<LaunchFiles>() {
                        *state.0.lock().expect("LaunchFiles mutex poisoned") = target.files.clone();
                    }
                    let _ = app.emit("verta:open-file", target.files);
                }
                _ => {}
            }
        });
}

// Tauri links its Common Controls v6 manifest into binaries, but Cargo's lib test
// harness needs it too: otherwise Windows cannot resolve TaskDialogIndirect at startup.
#[cfg(all(test, windows, target_env = "msvc"))]
#[link(name = "resource")]
extern "C" {}

#[cfg(test)]
mod native_question_harness;

#[cfg(test)]
mod full_run_harness_tests {
    #[test]
    #[ignore = "launches the production Tauri run with an isolated temporary environment"]
    fn isolated_full_run_harness_starts_and_exits() {
        let workspace = tempfile::tempdir().expect("full-run temporary workspace");
        let control = workspace.path().join("control");
        let home = workspace.path().join("home");
        let cache = workspace.path().join("cache");
        let app_dir = workspace.path().join("app");
        for directory in [&home, &cache, &app_dir] {
            std::fs::create_dir_all(directory).expect("create full-run isolation directory");
        }
        for directory in [
            home.join(".local/share/opencode"),
            home.join(".pi/agent/sessions"),
            home.join(".claude/projects"),
        ] {
            std::fs::create_dir_all(directory).expect("create isolated watcher target");
        }
        std::fs::create_dir_all(&control).expect("create full-run control directory");
        std::env::set_var("VERTA_TEST_HOME", &home);
        std::env::set_var("VERTA_TEST_CACHE_DIR", &cache);
        std::env::set_var("VERTA_TEST_CONTROL_DIR", &control);
        std::env::set_var("VERTA_TEST_APP_DIR", &app_dir);
        std::env::set_var("VERTA_FULL_RUN_HARNESS_EXIT_MS", "3000");
        super::run();
    }
}

#[cfg(test)]
mod launch_target_tests {
    use super::modules;
    use super::{SETTINGS_WINDOW, USAGE_WINDOW};
    use tauri_plugin_window_state::StateFlags;
    use tauri::Manager;
    use std::sync::Mutex as StdMutex;
    fn application_harness_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::OnceLock<StdMutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| StdMutex::new(())).lock().unwrap()
    }
    #[test]
    fn agent_reply_commands_are_registered_in_the_shipping_handler() {
        let source = include_str!("lib.rs").split("#[cfg(test)]").next().unwrap();
        let handler = source.split(".invoke_handler(tauri::generate_handler![").nth(1).expect("shipping handler");
        let handler = handler.split("])").next().unwrap();
        for command in [
            "agent_sessions::codex_chat::codex_permission_reply",
            "agent_sessions::claude_chat::claude_permission_reply",
            "agent_sessions::pi_chat::pi_extension_reply",
            "agent_sessions::pi_chat::pi_answer_ask",
            "agent_sessions::chat_service::chat_form_reply",
        ] {
            assert_eq!(handler.matches(command).count(), 1, "registered exactly once: {command}");
        }
    }

    #[test]
    fn isolated_application_harness_initializes_plugins_and_reply_command_surface() {
        let _guard = application_harness_lock();
        // This deliberately uses the same plugin initializers as `run` and the same reply command
        // symbols. It stops before native WebView creation and never enters the desktop event loop.
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_clipboard_manager::init())
            .plugin(
                tauri_plugin_window_state::Builder::new()
                    .with_state_flags(StateFlags::all() & !StateFlags::VISIBLE)
                    .skip_initial_state(SETTINGS_WINDOW)
                    .skip_initial_state(USAGE_WINDOW)
                    .build(),
            )
            .plugin(tauri_plugin_store::Builder::new().build())
            .plugin(tauri_plugin_os::init())
            .plugin(tauri_plugin_opener::init())
            .plugin(tauri_plugin_dialog::init())
            .plugin(tauri_plugin_notification::init())
            .invoke_handler(tauri::generate_handler![
                modules::agent_sessions::codex_chat::codex_permission_reply,
                modules::agent_sessions::claude_chat::claude_permission_reply,
                modules::agent_sessions::pi_chat::pi_extension_reply,
                modules::agent_sessions::pi_chat::pi_answer_ask,
                modules::agent_sessions::chat_service::chat_form_reply,
            ])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("isolated application command harness must initialize");
        assert!(app.get_webview_window("main").is_none());
    }

    #[test]
    fn isolated_application_harness_enters_and_exits_the_tauri_event_loop() {
        let _guard = application_harness_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_clipboard_manager::init())
            .plugin(tauri_plugin_window_state::Builder::new().build())
            .plugin(tauri_plugin_store::Builder::new().build())
            .plugin(tauri_plugin_os::init())
            .plugin(tauri_plugin_opener::init())
            .plugin(tauri_plugin_dialog::init())
            .plugin(tauri_plugin_notification::init())
            .invoke_handler(tauri::generate_handler![
                modules::agent_sessions::codex_chat::codex_permission_reply,
                modules::agent_sessions::claude_chat::claude_permission_reply,
                modules::agent_sessions::pi_chat::pi_extension_reply,
                modules::agent_sessions::pi_chat::pi_answer_ask,
                modules::agent_sessions::chat_service::chat_form_reply,
            ])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("isolated application event-loop harness must initialize");
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("MockRuntime window");
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(25));
            window.close().expect("close MockRuntime window");
        });
        app.run(|_, _| {});
    }
    use super::{
        clamp_into, middle_of, resolve_launch_target, settings_always_on_top, LaunchEntry,
        LaunchTarget,
    };
    use std::path::PathBuf;

    #[test]
    fn no_entries_resolves_to_empty() {
        assert_eq!(resolve_launch_target(vec![]), LaunchTarget::default());
    }

    #[test]
    fn dir_arg_sets_workspace_and_opens_nothing() {
        let out = resolve_launch_target(vec![LaunchEntry::Dir(PathBuf::from("/home/u/proj"))]);
        assert_eq!(out.dir.as_deref(), Some("/home/u/proj"));
        assert!(out.files.is_empty());
    }

    #[test]
    fn file_arg_opens_file_and_uses_parent_as_workspace() {
        let out = resolve_launch_target(vec![LaunchEntry::File(PathBuf::from(
            "/home/u/proj/main.rs",
        ))]);
        assert_eq!(out.dir.as_deref(), Some("/home/u/proj"));
        assert_eq!(out.files, vec!["/home/u/proj/main.rs".to_string()]);
    }

    #[test]
    fn multiple_files_all_open_and_first_parent_wins() {
        let out = resolve_launch_target(vec![
            LaunchEntry::File(PathBuf::from("/a/one.txt")),
            LaunchEntry::File(PathBuf::from("/b/two.txt")),
        ]);
        assert_eq!(out.dir.as_deref(), Some("/a"));
        assert_eq!(
            out.files,
            vec!["/a/one.txt".to_string(), "/b/two.txt".to_string()]
        );
    }

    #[test]
    fn explicit_dir_takes_precedence_over_file_parent() {
        let out = resolve_launch_target(vec![
            LaunchEntry::Dir(PathBuf::from("/workspace")),
            LaunchEntry::File(PathBuf::from("/other/x.rs")),
        ]);
        assert_eq!(out.dir.as_deref(), Some("/workspace"));
        assert_eq!(out.files, vec!["/other/x.rs".to_string()]);
    }

    #[test]
    fn settings_float_only_outside_macos() {
        assert!(!settings_always_on_top(true));
        assert!(settings_always_on_top(false));
    }

    /// Every read of a path the app has never been pointed at is refused.
    ///
    /// `SECURITY.md` puts it in one line: a command that skips the `WorkspaceRegistry` allow-list is a
    /// bug of the first order. The file commands had the check; the *listing* commands did not, so a
    /// directory nobody opened could be listed, its files stat'ed, and its contents grepped - through
    /// a webview that merely had to be shown a local HTML page (see the preview's frame). This pins
    /// the calls, because a missing guard is invisible in every behavioural test: the app's own
    /// callers always pass a path it already authorized.
    /// The CSP is the other wall, and until now nothing checked it.
    ///
    /// `connect-src` carried a bare `https:`, which means *any host*: with script in the webview -
    /// the HTML preview used to hand that out, and a markdown image or a remote README would do -
    /// one `fetch` was enough to send what was read off this machine. Tauri's model is that the
    /// webview talks to Rust and nothing else, and this is where that is written down.
    #[test]
    fn the_csp_keeps_the_webview_off_the_network() {
        let config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tauri.conf.json"),
            )
            .expect("tauri.conf.json is unreadable"),
        )
        .expect("tauri.conf.json is not JSON");
        let csp = config["app"]["security"]["csp"]
            .as_str()
            .expect("no CSP in tauri.conf.json");
        let directive = |name: &str| {
            csp.split(';')
                .map(str::trim)
                .find(|part| part.starts_with(name))
                .unwrap_or_else(|| panic!("no {name} in the CSP"))
                .split_whitespace()
                .skip(1)
                .map(str::to_string)
                .collect::<Vec<_>>()
        };

        // A bare scheme is every host on it: this is the exfiltration channel.
        for name in ["connect-src", "script-src"] {
            let tokens = directive(name);
            for bare in ["https:", "http:", "wss:", "ftp:"] {
                assert!(
                    !tokens.iter().any(|t| t == bare),
                    "{name} allows the bare scheme {bare}, which is every host on it"
                );
            }
        }
        // Script from disk only: an inline script is what the preview page always was.
        let script = directive("script-src");
        assert!(!script.iter().any(|t| t == "'unsafe-inline'"));
        assert!(script.iter().any(|t| t == "'self'"));
        // Nothing may be embedded as a plugin, and no `<base>` may redirect relative URLs.
        assert_eq!(directive("object-src"), ["'none'"]);
        assert_eq!(directive("base-uri"), ["'self'"]);
        // The pty stream has its own gate; it is the only IPC origin allowed besides `ipc:`.
        let connect = directive("connect-src");
        assert!(connect.iter().any(|t| t == "ipc:"));
        assert!(connect.iter().any(|t| t == "verta-pty:"));
    }

    #[test]
    fn every_listing_and_search_command_asks_the_allow_list() {
        // Only the part that ships: `include_str!` reads this test's own text too, and a search over
        // the whole file would find the very call it is looking for and pass whatever the code did.
        let source = include_str!("lib.rs");
        let shipping = source.split("#[cfg(test)]").next().unwrap_or("");
        assert!(!shipping.is_empty());
        for (file, command) in [
            ("modules/fs/tree.rs", "read_dir_entries"),
            ("modules/fs/file.rs", "stat_path"),
            ("modules/fs/file.rs", "std::fs::canonicalize(&p)"),
            ("modules/fs/grep.rs", "run_grep("),
            ("modules/fs/grep.rs", "run_grep_interactive("),
            ("modules/fs/grep.rs", "run_glob("),
            ("modules/fs/search.rs", "run_list_files("),
            (
                "modules/fs/copy.rs",
                "std::fs::symlink_metadata(dest.join(name))",
            ),
            (
                "modules/projects/commands.rs",
                "discover_git_repos(&path, depth)",
            ),
        ] {
            let text = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("src")
                    .join(file),
            )
            .unwrap_or_else(|error| panic!("{file} is unreadable: {error}"));
            let shipping_part = text.split("#[cfg(test)]").next().unwrap_or("");
            let call = shipping_part.find(command).unwrap_or_else(|| {
                panic!("{file} no longer calls {command}, so this test is checking nothing")
            });
            // The guard is the nearest `authorize_` above the call, and it has to be in the same
            // function: a guard in a different command does not cover this one.
            let before = &shipping_part[..call];
            let function_start = before
                .rfind(
                    "
pub async fn ",
                )
                .or_else(|| {
                    before.rfind(
                        "
fn ",
                    )
                })
                .or_else(|| {
                    before.rfind(
                        "
pub fn ",
                    )
                })
                .unwrap_or(0);
            let body = &before[function_start..];
            assert!(
                body.contains("authorize_read(")
                    || body.contains("authorize_parent(")
                    || body.contains("authorize_stat("),
                "{command} in {file} does not ask the allow-list"
            );
        }
    }

    /// The settings window's geometry is never taken from the previous run's state file.
    ///
    /// Its position is decided by `open_settings_window` (always centred), and the size it asks for
    /// is the designed one. Letting the plugin restore either caused exactly the kind of bug this
    /// file keeps meeting: a window that grew every open wrote a taller-than-designed size into the
    /// state file, and every later open inherited it. `skip_initial_state` stops the restore and
    /// leaves the saving alone, so the file goes on describing the window as it actually is.
    #[test]
    fn settings_does_not_inherit_geometry_from_the_last_run() {
        // Only the part that ships. `include_str!` reads this test's own text as well, so a search
        // over the whole file would find the very string the assertion is looking for and pass
        // whatever the code did - the first version of this test did exactly that.
        let source = include_str!("lib.rs");
        let shipping = source.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            shipping.contains("skip_initial_state(SETTINGS_WINDOW)"),
            "the settings window is still restored from the state file"
        );
        // The label is spelled out exactly once, in its own definition. A second spelling would
        // mean one of the two places silently stopped matching.
        assert_eq!(
            shipping.matches("\"settings\"").count(),
            1,
            "the settings window label is written out somewhere besides its definition"
        );
        assert_eq!(
            shipping
                .matches("const SETTINGS_WINDOW: &str = \"settings\";")
                .count(),
            1
        );
    }

    /// The settings window is centred every time it is opened, not only the first time.
    ///
    /// The window-state plugin saves and restores every window's position, so a window that was
    /// centred when it was built came back wherever it was last dragged. Centring is therefore a
    /// property of "open", not of "create", and both halves of that function have to do it.
    ///
    /// "Centred" now means the middle of the main window, not of the screen: the settings window is
    /// a child of the main window, and a screen centre drifts away from it the moment the main
    /// window is moved or is not maximised.
    #[test]
    fn settings_is_centred_on_the_main_window_every_time_it_opens() {
        let source = include_str!("lib.rs");
        let start = source
            .find("async fn open_settings_window")
            .expect("open_settings_window is gone");
        let end = start
            + source[start..]
                .find("\n#[cfg_attr(mobile, tauri::mobile_entry_point)]")
                .expect("the function's end marker is gone");
        let body = &source[start..end];

        // The already-open branch shows and focuses; it has to centre too.
        // By constant, not by the label literal: the label lives in one place now, and a test that
        // spells it out would break the moment that place is renamed.
        let existing = body
            .find("get_webview_window(SETTINGS_WINDOW)")
            .expect("the already-open branch is gone");
        let branch_end = body[existing..]
            .find("return Ok(());")
            .expect("the already-open branch's return is gone");
        assert!(
            body[existing..existing + branch_end].contains("centre_on_main("),
            "reopening settings does not centre it on the main window"
        );

        // A fresh open centres too, on every platform rather than only macOS.
        let built = body
            .find("builder.build()")
            .expect("the builder's build call is gone");
        assert!(
            body[built..].contains("centre_on_main("),
            "a freshly built settings window does not centre"
        );
        assert!(
            !body.contains("#[cfg(target_os = \"macos\")]\n    if let Some(main)"),
            "centring is still macOS-only: every platform has to land in the middle"
        );

        // The helper itself has to measure against the main window; a `window.center()` in there
        // would be the screen again under a new name.
        let helper = source
            .find("fn centre_on_main(")
            .expect("centre_on_main is gone");
        let helper_end = helper + source[helper..].find("\n}\n").expect("its end is gone");
        let helper_body = &source[helper..helper_end];
        assert!(
            helper_body.contains("get_webview_window(\"main\")"),
            "centre_on_main does not look at the main window"
        );
        assert!(
            helper_body.contains("outer_position()"),
            "centre_on_main does not read the main window's position"
        );
        // A minimized window's frame is parked off screen, so centring on it would put the child
        // window where nobody can see it: the tray opens the usage window that way.
        assert!(
            helper_body.contains("is_minimized()"),
            "centre_on_main centres on a minimized main window's parked frame"
        );
        assert!(
            helper_body.contains("primary_monitor()"),
            "centre_on_main has no screen to fall back on when the main window is minimized"
        );
    }

    /// Centring maths, without a window server: a work area's middle, and the clamp that keeps a
    /// window from hanging off it.
    #[test]
    fn a_child_window_lands_in_the_middle_of_the_area_and_stays_inside_it() {
        // A second monitor to the left of the primary one, so a sign error in the position shows up.
        let area = tauri::PhysicalRect {
            position: tauri::PhysicalPosition::new(-1920, 0),
            size: tauri::PhysicalSize::new(1920, 1080),
        };
        let own = tauri::PhysicalSize::new(880, 720);
        // (1920 - 880) / 2 = 520 to the right of the area's left edge; (1080 - 720) / 2 = 180 down.
        assert_eq!(middle_of(&area, own), (-1400, 180));
        // A frame that would hang off the top left is pulled in; one past the bottom right is too.
        assert_eq!(clamp_into(&area, own, (-3000, -50)), (-1920, 0));
        assert_eq!(clamp_into(&area, own, (-100, 2000)), (-880, 360));
        // A window wider than the area keeps the area's corner rather than a negative offset.
        let wider = tauri::PhysicalSize::new(2600, 720);
        assert_eq!(middle_of(&area, wider), (-1920, 180));
    }

    /// The settings window asks for 1.3x the height it used to, so a page fits without scrolling.
    ///
    /// The size is a designed number rather than whatever was last dragged, which is why the state
    /// file is not allowed to restore it (see the test above). Pinned here because it is a number
    /// nothing else reads: shrinking it back would only show up as "settings scrolls again".
    #[test]
    fn settings_asks_for_the_taller_size() {
        let source = include_str!("lib.rs");
        let shipping = source.split("#[cfg(test)]").next().unwrap_or("");
        assert!(
            shipping.contains(".inner_size(900.0, 910.0)"),
            "the settings window no longer asks for the 1.3x height"
        );
    }
}
