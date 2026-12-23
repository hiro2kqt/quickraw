//! File Manager: duplicate finder + local web UI, in one executable.
//!
//!   file-manager.exe                 start the UI and open it in the browser
//!   file-manager.exe scan FOLDER     scan FOLDER into files.db
//!   file-manager.exe serve [--no-open]
//!
//! files.db and the thumbs/ cache live next to the executable
//! (override with the FM_HOME environment variable).

mod db;
mod delete;
mod folders;
mod junk;
mod preview;
mod pick;
mod reveal;
mod scan;
mod server;
mod wincache;

use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 8765;

/// Port to listen on (override with FM_PORT).
pub fn port() -> u16 {
    std::env::var("FM_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT)
}

pub fn home_dir() -> PathBuf {
    if let Ok(h) = std::env::var("FM_HOME") {
        return PathBuf::from(h);
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let home = home_dir();
    let res = match args.first().map(|s| s.as_str()) {
        Some("scan") => {
            match args.get(1) {
                Some(root) => scan::run(&home, root),
                None => Err("give the folder to scan, e.g. file-manager.exe scan \"D:\\Photos\"".into()),
            }
        }
        Some("serve") => server::run(&home, !args.iter().any(|a| a == "--no-open")),
        // double-click: open the UI; with no database yet it asks which folder to scan
        None => server::run(&home, true),
        Some("-h") | Some("--help") | Some(_) => {
            println!("Usage:\n  file-manager.exe                 start the UI\n  file-manager.exe scan FOLDER     scan FOLDER into files.db\n  file-manager.exe serve [--no-open]");
            Ok(())
        }
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        // started by double-click: keep the window open so the message can be read
        if args.is_empty() {
            eprintln!("\nPress Enter to close.");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
        std::process::exit(1);
    }
}
