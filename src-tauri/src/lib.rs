use std::fs;
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
// Windows 下 spawn 控制台程序（node.exe）默认会弹黑窗，需 CREATE_NO_WINDOW 抑制。
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{Manager, RunEvent};
use tauri_plugin_dialog::DialogExt;

/// 后端子进程句柄，退出时取出 kill。
struct ServerProcess {
    child: Option<Child>,
    command: Command,
}

struct ServerChild(Mutex<ServerProcess>);

/// 后端实际监听端口（setup 时探测确定；4123 被换时前端经 backend_port 命令获取）。
struct BackendPort(u16);

fn stop_backend(app: &tauri::AppHandle) -> Result<(), String> {
    if let Some(state) = app.try_state::<ServerChild>() {
        let mut process = state.0.lock().map_err(|e| e.to_string())?;
        if let Some(child) = process.child.as_mut() {
            if child.try_wait().map_err(|e| e.to_string())?.is_none() {
                child.kill().map_err(|e| e.to_string())?;
            }
            child.wait().map_err(|e| e.to_string())?;
        }
        process.child = None;
    }
    Ok(())
}

#[tauri::command]
fn updater_enabled(app: tauri::AppHandle) -> bool {
    !cfg!(debug_assertions)
        && app
            .config()
            .plugins
            .0
            .get("updater")
            .and_then(|config| config.get("pubkey"))
            .and_then(|key| key.as_str())
            .is_some_and(|key| !key.trim().is_empty())
}

// Windows 安装器会直接退出进程，必须在安装前释放随包 Node/SQLite 文件和端口。
#[tauri::command]
async fn prepare_app_update(app: tauri::AppHandle) -> Result<(), String> {
    stop_backend(&app)
}

// 安装调用返回错误后恢复后端，让当前版本仍能继续使用。
#[tauri::command]
async fn recover_app_update(app: tauri::AppHandle) -> Result<(), String> {
    let state = app.state::<ServerChild>();
    {
        let mut process = state.0.lock().map_err(|e| e.to_string())?;
        if process.child.is_none() {
            process.child = Some(process.command.spawn().map_err(|e| e.to_string())?);
        }
    }
    let port = app.state::<BackendPort>().0;
    if wait_for_backend(port, Duration::from_secs(20)) {
        Ok(())
    } else {
        Err("Backend did not recover within 20 seconds".into())
    }
}

#[tauri::command]
async fn restart_app(app: tauri::AppHandle) -> Result<(), String> {
    stop_backend(&app)?;
    app.restart();
}

/// The destination is selected natively; the frontend cannot supply a write path.
#[tauri::command]
async fn save_download(
    window: tauri::WebviewWindow,
    filename: String,
    data: Vec<u8>,
) -> Result<Option<String>, String> {
    let (label, extension) = match filename.as_str() {
        "generate-testcase.zip" | "tt-plugin-template.zip" | "tt-plugin-from-source.zip" => {
            ("ZIP", "zip")
        }
        "test-friendly-code.md" => ("Markdown", "md"),
        _ => return Err("Unsupported download".into()),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let selected = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_file_name(&filename)
            .add_filter(label, &[extension])
            .blocking_save_file();
        let Some(selected) = selected else {
            return Ok(None);
        };
        let path = selected.into_path().map_err(|e| e.to_string())?;
        fs::write(&path, data).map_err(|e| e.to_string())?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|e| e.to_string())?
}

const BACKEND_PORT: u16 = 4123;
/// 从 4123 起连续探测的最大端口数。Windows 上 Hyper-V/WSL2/Docker 会保留随机
/// TCP 端口段，落在段内的端口 listen 直接 EACCES（与端口被占用不同，bind 即失败），
/// 必须启动前主动探测并顺延换端口。
const PORT_PROBE_RANGE: u16 = 100;

/// 供前端获取后端实际端口（4123 可用时恒为 4123，保持不变更）。
#[tauri::command]
fn backend_port(port: tauri::State<BackendPort>) -> u16 {
    port.0
}

/// 探测第一个可绑定的 127.0.0.1 端口；探测失败（如整段被保留）回落默认端口，
/// 由后端 listen 报错并走启动失败提示。
fn pick_backend_port() -> u16 {
    for port in BACKEND_PORT..BACKEND_PORT + PORT_PROBE_RANGE {
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    BACKEND_PORT
}

/// 只打开固定的帮助地址，不接受前端传入的 URL 或命令。
#[tauri::command]
async fn open_help_docs() -> Result<(), String> {
    let url = "https://softwing.top/testdog-doc/";
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command.creation_flags(0x08000000);
        command
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = Command::new("xdg-open");

    let status = command
        .arg(url)
        .status()
        .map_err(|error| error.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Could not open help documentation: {status}"))
    }
}

/// 轮询后端端口直到可连接（或超时）。
fn wait_for_backend(port: u16, timeout: Duration) -> bool {
    let addr = format!("127.0.0.1:{}", port);
    let start = Instant::now();
    while start.elapsed() < timeout {
        if TcpStream::connect(&addr).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    false
}

#[cfg(unix)]
fn ensure_executable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            open_help_docs,
            save_download,
            updater_enabled,
            prepare_app_update,
            recover_app_update,
            restart_app,
            backend_port
        ])
        .setup(|app| {
            #[cfg(debug_assertions)]
            {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            }

            let resource_dir = app.path().resource_dir()?;
            // Windows 下 Tauri 返回 `\\?\D:\...` verbatim 路径；node 无法以 verbatim 路径
            // 作为入口脚本（realpathSync 报 EISDIR: lstat 'D:'），需去掉前缀转成普通 DOS 路径。
            let resource_dir = dunce::simplified(&resource_dir).to_path_buf();
            // Tauri 保留 bundle.resources 的相对路径前缀，资源落在 <resource_dir>/resources/
            let resources_base = resource_dir.join("resources");
            let data_dir = app.path().app_data_dir()?;
            fs::create_dir_all(&data_dir)?;

            let node_bin = resources_base.join(if cfg!(windows) { "node.exe" } else { "node" });
            let server_js = resources_base.join("server").join("index.js");
            let server_cwd = resources_base.join("server");
            let db_template = resources_base.join("app.db.template");
            let db_path = data_dir.join("app.db");
            let config_path = data_dir.join("config.json");
            let log_path = data_dir.join("server.log");

            if !node_bin.exists() {
                log::error!("找不到随包 node 二进制：{}", node_bin.display());
            }

            // 首次运行：从模板创建空库（带表结构、无数据）
            if !db_path.exists() && db_template.exists() {
                fs::copy(&db_template, &db_path)?;
            }

            // 保险：确保 node 二进制可执行（资源拷贝有时丢权限）
            #[cfg(unix)]
            ensure_executable(&node_bin);

            // 后端 stdout/stderr 落 app_data_dir/server.log 便于排查
            let mut log_file = fs::File::create(&log_path)?;
            // 写一行启动诊断到日志头部，便于排查后端启动失败
            {
                use std::io::Write;
                let _ = writeln!(
                    log_file,
                    "[tauri] node={} server_js={} cwd={}",
                    node_bin.display(),
                    server_js.display(),
                    server_cwd.display()
                );
                let _ = writeln!(log_file, "[tauri] DATABASE_URL=file:{}", db_path.display());
                let _ = log_file.flush();
            }
            let stderr = log_file.try_clone()?;

            let mut cmd = Command::new(&node_bin);
            cmd.arg(&server_js)
                .current_dir(&server_cwd)
                .env("NODE_ENV", "production")
                .env("BROWSER_MODE", "system")
                .env("DATABASE_URL", format!("file:{}", db_path.display()))
                .env("CONFIG_PATH", &config_path)
                .stdout(Stdio::from(log_file))
                .stderr(Stdio::from(stderr));
            // CREATE_NO_WINDOW (0x08000000)：不在前台弹出 node 命令行控制台窗口。
            #[cfg(windows)]
            cmd.creation_flags(0x08000000);
            let backend_port = pick_backend_port();
            cmd.env("PORT", backend_port.to_string());
            let child = cmd.spawn()?;

            app.manage(BackendPort(backend_port));
            app.manage(ServerChild(Mutex::new(ServerProcess {
                child: Some(child),
                command: cmd,
            })));

            // 阻塞到后端端口就绪再继续；窗口随后创建，避免首屏 fetch 失败
            if !wait_for_backend(backend_port, Duration::from_secs(20)) {
                log::error!("后端未在 20s 内就绪，请查看日志：{}", log_path.display());
                // 静默放行只会让用户在界面里看到一句 "Failed to fetch"；直接给出可读原因与日志位置。
                app.handle()
                    .dialog()
                    .message(format!(
                        "后端服务未能启动，项目列表暂时无法加载。\n\n请将该日志文件内容反馈给开发团队：\n{}",
                        log_path.display()
                    ))
                    .title("TestDog 启动失败")
                    .blocking_show();
            } else {
                log::info!("后端已就绪 :{}", backend_port);
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            // 应用退出时终止后端子进程
            if let RunEvent::Exit = event {
                let _ = stop_backend(app_handle);
            }
        });
}
