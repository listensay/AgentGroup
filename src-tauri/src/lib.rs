mod attachments;
mod cli;
mod codex_rollout;
mod collaboration;
mod database;
mod environment;
mod git_changes;
mod group_naming;
mod legacy;
mod project_files;
mod replies;
mod reply_control;
mod roles;
mod terminal;
mod terminal_storage;
mod workbench;
mod workspace_search;
mod worktrees;
mod updates;

use tauri::Manager;

pub fn run() {
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("--project-files") => {
            if let Err(error) = project_files::serve(args) { eprintln!("{error}"); std::process::exit(1); }
            return;
        }
        Some(mode @ ("--reply-control" | "--reply-hook")) => {
            let directory = args.next().or_else(|| std::env::var_os("AGENTGROUP_REPLY_CONTROL"));
            let directory = directory.as_deref().map(std::path::Path::new);
            let result = if mode == "--reply-hook" {
                match directory {
                    Some(directory) => reply_control::hook(directory),
                    None => { println!("{{}}"); Ok(()) },
                }
            } else {
                reply_control::serve(directory)
            };
            if let Err(error) = result { eprintln!("{error}"); std::process::exit(1); }
            return;
        }
        _ => (),
    }
    let context = tauri::generate_context!();
    #[cfg(dev)]
    let context = {
        let mut context = context;
        context.config_mut().identifier.push_str(".dev");
        context.config_mut().product_name = Some("AgentGroup Dev".into());
        context.package_info_mut().name = "AgentGroup Dev".into();
        for window in &mut context.config_mut().app.windows {
            window.title.push_str(" Dev");
        }
        context
    };
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                window.state::<terminal::Terminals>().stop_all();
            }
        })
        .setup(|app| {
            let db = database::Database::open(&app.path().app_data_dir()?)
                .map_err(|e| e as Box<dyn std::error::Error>)?;
            app.manage(db);
            app.manage(replies::ReplyQueue::new());
            app.manage(git_changes::GitChangeTracker::default());
            app.manage(terminal::Terminals::default());
            app.manage(updates::Updates::default());
            tauri::async_runtime::spawn(replies::run(app.handle().clone()));
            tauri::async_runtime::spawn(replies::run_context_summaries(app.handle().clone()));
            tauri::async_runtime::spawn(group_naming::run(app.handle().clone()));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            updates::check_app_update,
            updates::get_app_releases,
            updates::install_app_update,
            environment::detect_cli_environment,
            environment::get_cli_models,
            workbench::get_member_workbench,
            workbench::save_member_mcp,
            workbench::open_member_skills,
            terminal::attach_reply_terminal,
            terminal::detach_reply_terminal,
            terminal::write_reply_terminal,
            terminal::resize_reply_terminal,
            terminal::stop_reply_terminal,
            attachments::save_image_attachment,
            attachments::remove_staged_attachment,
            attachments::read_message_attachment,
            workspace_search::search_project_files,
            workspace_search::search_messages,
            git_changes::get_project_git_changes,
            git_changes::get_project_git_diff,
            worktrees::list_project_worktrees,
            database::get_workspace,
            database::change_workspace,
            database::save_draft,
            legacy::import_workspace
        ])
        .run(context)
        .expect("error while running tauri application");
}
