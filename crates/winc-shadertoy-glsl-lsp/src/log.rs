//! Optional file log, enabled by the `GLSL_LSP_LOG` environment variable (a path).

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::OnceLock;

fn log_path() -> Option<&'static PathBuf> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| std::env::var_os("GLSL_LSP_LOG").map(PathBuf::from))
        .as_ref()
}

pub fn log(line: &str) {
    let Some(path) = log_path() else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}
