// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
  if std::env::args().any(|a| a == "--daemon") {
    if let Err(e) = app_lib::run_daemon() {
      eprintln!("启动后台守护进程失败: {e}");
      std::process::exit(1);
    }
    return;
  }
  app_lib::run();
}
