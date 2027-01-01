mod addonlist;
mod appupdate;
mod category;
mod cli;
mod config;
mod conflict;
mod ipselect;
mod kv;
mod library;
mod textdiff;
mod meta;
mod model;
mod steam;
mod ui;
mod update;
mod util;
mod vpk;
mod workshop;

use std::process::ExitCode;

fn hide_console() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleWindow};
        use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
        unsafe {
            let hwnd = GetConsoleWindow();
            if hwnd != 0 {
                ShowWindow(hwnd, SW_HIDE);
            }
            FreeConsole();
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = cli::try_run(&args) {
        return ExitCode::from(code);
    }
    hide_console();
    match ui::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // GUI mode has no console; show the error in a message box as a last resort.
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("powershell")
                    .args([
                        "-NoProfile",
                        "-Command",
                        &format!(
                            "Add-Type -AssemblyName PresentationFramework; [System.Windows.MessageBox]::Show('{}')",
                            e.replace('\'', "''")
                        ),
                    ])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            eprintln!("启动失败: {}", e);
            ExitCode::FAILURE
        }
    }
}
